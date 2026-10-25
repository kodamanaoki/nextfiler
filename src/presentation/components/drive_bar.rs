//! DriveBar（#832）。利用可能なドライブ（`C:\` 等）を選択する自前描画コントロール。
//!
//! 以前は素の `WC_COMBOBOX`（`CBS_DROPDOWNLIST`）だったが、ヘッダー帯へ Mica を広げた
//! （#822）結果、システム COMBOBOX の描画がグラス面でアルファ 0 を残して**退色**した
//! （ライトは文字が薄れ、ダークは白箱で悪目立ち）。親（`WS_CLIPCHILDREN`）とツールバー
//! （`WS_CLIPSIBLINGS`）が子矩形をクリップするため背後へ不透明バックプレートを敷けない。
//!
//! そこでコマンドバー（#677）／パンくず（#676）と同じ流儀の**自前描画ウィンドウ**にし、
//! 島（角丸フィールド）を [`AaCanvas`](crate::presentation::gdiplus::AaCanvas) で不透明に
//! 塗って「Mica 帯上の不透明の島」として見せる。ドロップダウンは自前ポップアップ
//! （`popup_menu`、#853）で、`popup_host` を通して開く。
//!
//! トレイト [`DriveBarOperation`](crate::presentation::components::specs::DriveBarOperation) の
//! 契約（`add_drive` / `get_selected_drive` / `select_drive_from_path` 等）と、選択時に親へ
//! 送る `WM_COMMAND(id, CBN_SELCHANGE)` は #832 の置換時点では従来どおりで、呼び出し側
//! （`pane_controller` / `control.rs` / 初期化）とナビゲーション経路は無変更だった。ただし
//! 通知の**条件**だけはその後システム COMBOBOX から意図的に外している（#972。同一項目の
//! 再選択でも通知する。[`event_handler`] 参照）。

use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::theme::DriveBarColors;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{HBRUSH, HFONT, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HMENU, HWND_TOP, IDC_ARROW, LoadCursorW, RegisterClassExW, SWP_NOACTIVATE,
    SetWindowLongPtrW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CONTEXTMENU, WM_ERASEBKGND,
    WM_GETDLGCODE, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT,
    WM_SETFOCUS, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_VISIBLE,
};
use windows::core::w;

mod accessible;
mod capacity;
mod event_handler;
mod layout;
mod renderer;
mod state;

use state::DriveBarState;

/// ウィンドウクラス名。登録・生成・[`accessible`] のクラス照合の単一の定義元。
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerDriveBar");

/// hover のフェード（#682）を進める `SetTimer` の ID。この島が張る唯一のタイマー。
const HOVER_FADE_TIMER_ID: usize = 1;

/// `path` のドライブレター（`X:`）に一致する `drives` 内のインデックスを返す。
///
/// ディスク配下でないパス（ホーム/セクション/クラウド）や一致なしでは `None`。
///
/// 比較は大文字小文字を無視し、**項目側の末尾区切り（`\` / `/`）を落としてから**行う。
/// 項目の供給元 `FileSystem::list_drives()` はローカルで `"C:\"` 形式を返す一方、パスから
/// 作れるのは `"C:"` なので、素の完全一致では永久に噛み合わない（#972）。自前描画化（#832）
/// 以前は `CB_FINDSTRING` の**前方一致**が `"C:"` を `"C:\"` に噛み合わせており、完全一致へ
/// 置き換えた時点でこの正規化が必要になっていた。
///
/// テストモック `MockDriveBar`（#976）もこの関数をそのまま使う。モック側で規則を書き直すと
/// 本番と乖離し、乖離そのものを検出できないテストになるため。
pub(crate) fn drive_index_for_path(drives: &[String], path: &str) -> Option<usize> {
    let path = std::path::Path::new(path);
    let std::path::Component::Prefix(prefix) = path.components().next()? else {
        return None;
    };
    let std::path::Prefix::Disk(disk_byte) = prefix.kind() else {
        return None;
    };
    let drive_str = format!("{}:", (disk_byte as char).to_ascii_uppercase());
    drives.iter().position(|d| {
        d.trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(&drive_str)
    })
}

pub struct DriveBar {
    handle: HWND,
    state: Box<DriveBarState>,
}

impl DriveBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        let handle = unsafe { Self::create_window(parent, id)? };

        let mut state = Box::new(DriveBarState::new());
        unsafe {
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut DriveBarState as isize,
            );
        }
        // 空き容量ツールチップ（#881）。文字列と矩形は選択・リサイズ・hover 開始で張り替える。
        *state.tooltip.borrow_mut() = capacity::create_tooltip(parent, handle);

        Self::apply_accessible_name_to(handle);

        Ok(Self { handle, state })
    }

    /// 支援技術向けの名前（#802）を帯へ載せる。ドライブ項目は自前描画・ドロップダウンは
    /// ポップアップメニューのため、項目単位の公開は後続 Issue。
    ///
    /// **生成時とロケール切替（#1667）の両方がここを通る。**
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(
            handle,
            &crate::fl!("acc-name-drive-bar"),
        );
    }

    unsafe fn create_window(parent: HWND, id: i32) -> Result<HWND, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                // 全面を WM_PAINT で塗るため背景ブラシは持たない。
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // 既登録エラーは無視

            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                // WS_CLIPSIBLINGS: コマンドバーと帯を共有する兄弟のため、互いの描画が
                // 重ならないようクリップする。
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPSIBLINGS.0),
                0,
                0,
                60,
                30,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )
        }
    }

    /// ウィンドウプロシージャ本体。
    ///
    /// メッセージ処理そのものは [`Self::dispatch`] が行い、ここでは処理後に支援技術への
    /// WinEvent を出す（#1222）。選択はナビゲーションに追随して外から動くため、変化させた側に
    /// 通知を覚えさせず、毎メッセージ後に現在値を導出して前回と比べる。
    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let result = unsafe { Self::dispatch(window, message, wparam, lparam) };
        accessible::notify_changes(window);
        result
    }

    unsafe fn dispatch(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            // 支援技術からの問い合わせ（#1222）。ドライブ項目を公開するのは `OBJID_CLIENT`
            // だけで、ウィンドウ枠は既定の標準オブジェクトに任せる。
            if message == WM_GETOBJECT
                && crate::presentation::accessibility::bar::is_client_object(lparam)
            {
                return accessible::on_get_object(window, wparam);
            }

            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *const DriveBarState;
            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }
            let state = &*state_ptr;

            match message {
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => renderer::paint(window, state),
                WM_MOUSEMOVE => {
                    event_handler::handle_mouse_move(state, window, message, wparam, lparam)
                }
                WM_MOUSELEAVE => event_handler::handle_mouse_leave(state, window),
                WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                    event_handler::on_hover_fade_tick(state, window)
                }
                WM_LBUTTONDOWN => event_handler::handle_lbutton_down(state, window),
                // 取り外し（#1495）。右クリックと Shift+F10 / アプリケーションキーの両方。
                WM_CONTEXTMENU => event_handler::handle_context_menu(state, window, lparam),
                WM_GETDLGCODE => event_handler::handle_getdlgcode(),
                WM_KEYDOWN => {
                    event_handler::handle_key_down(state, window, message, wparam, lparam)
                }
                WM_SETFOCUS => event_handler::handle_set_focus(state, window),
                WM_KILLFOCUS => event_handler::handle_kill_focus(state, window),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    fn invalidate_self(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, false);
        }
    }

    /// 配色・DPI・フォントを反映する（`Toolbar` のテーマ適用・DPI 変更から呼ばれる）。
    ///
    /// `menu_style` はドロップダウンを自前ポップアップ（#853）で描くためのテーマ。開くたびに
    /// 読むので、ここで最新へ差し替えておけばテーマ切替は次に開いた時点で反映される。
    pub fn apply_theme(
        &self,
        colors: DriveBarColors,
        menu_style: MenuPopupStyle,
        dpi: u32,
        font: HFONT,
    ) {
        self.state.colors.set(colors);
        self.state.menu_style.set(Some(menu_style));
        self.state.dpi.set(dpi);
        self.state.font.set(font);
        self.invalidate_self();
    }

    /// ヘッダー帯の Mica 延長可否（#822）を反映する。true のとき島の外周を塗らずグラスを残す。
    pub fn set_mica_active(&self, active: bool) {
        if self.state.mica_active.get() != active {
            self.state.mica_active.set(active);
            self.invalidate_self();
        }
    }
}

impl crate::presentation::components::specs::DriveBarOperation for DriveBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
    }

    fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.handle));
        }
    }

    fn invalidate(&self) {
        self.invalidate_self();
    }

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            // HWND_TOP で兄弟の最前面へ置く。コマンドバー（#677）は WS_CLIPSIBLINGS で
            // **上位の兄弟**を避けて描くため、DriveBar が上位でないとコマンドバーの塗りに
            // 島が覆われて消える（共有サーフェス上の子ウィンドウのため）。
            let _ = SetWindowPos(
                self.handle,
                Some(HWND_TOP),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE,
            );
        }
        // ツールチップのツール矩形は島のクライアント全体。サイズが変わったら追随させる（#881）。
        // リサイズはドラッグ中に連続で飛ぶため、ここで容量を問い合わせてはいけない（キャッシュのみ）。
        capacity::refresh_tooltip(&self.state, self.handle, false);
    }

    fn add_drive(&self, drive: &str) {
        self.state.drives.borrow_mut().push(drive.to_string());
    }

    fn clear_drives(&self) {
        self.state.drives.borrow_mut().clear();
        self.state.selected.set(None);
        // ドライブ構成の作り直し（ホットプラグ #661）。同じドライブ文字が別デバイスへ再割り当て
        // されうるので、持ち越すと別デバイスの容量を出す（#881）。
        capacity::clear_cache(&self.state.capacities);
    }

    fn get_selected_drive(&self) -> Option<String> {
        self.state.selected_drive()
    }

    fn select_drive_from_path(&self, path: &str) {
        // パスから "X:" を取り出し、一致する項目を選ぶ。ディスク配下でないパス
        // （ホーム/セクション/クラウド）では選択を変えない（従来の CB_FINDSTRING と同じ）。
        let index = drive_index_for_path(&self.state.drives.borrow(), path);
        if let Some(i) = index
            && self.state.selected.get() != Some(i)
        {
            self.state.selected.set(Some(i));
            self.invalidate_self();
            // 表示中ドライブが変わったのでツールチップも張り替え、次回 hover に備えて容量を
            // 先読みしておく（#881）。ここは選択が**実際に変わったとき**にしか通らず、待ちも
            // 発生しない（投げっぱなし）ので、ナビゲーションを遅らせることはない。
            capacity::refresh_tooltip(&self.state, self.handle, true);
        }
    }

    fn set_cur_sel(&self, index: usize) {
        if index < self.state.drives.borrow().len() {
            self.state.selected.set(Some(index));
            self.invalidate_self();
            capacity::refresh_tooltip(&self.state, self.handle, true);
        }
    }

    fn set_item_height(&self, _index: i32, _height: i32) {
        // 自前描画のため不要（フィールド高はウィンドウ高で決まる）。
    }

    fn apply_font(&self, font: HFONT) {
        self.state.font.set(font);
        self.invalidate_self();
    }
}

impl Drop for DriveBar {
    fn drop(&mut self) {
        // 進行中の hover フェード（#682）のタイマーを落とす。
        self.state.stop_hover(self.handle);
        unsafe {
            // 破棄後に wnd_proc が dangling な state を触らないよう先に切り離す。
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::drive_index_for_path;

    /// 項目は実際の供給元 `FileSystem::list_drives()` と同じ **末尾 `\` 付き**の形式。
    /// 以前のフィクスチャは `"C:"` 形式で実データと乖離しており、#972（末尾 `\` の不一致で
    /// 一切選択されない）を緑のまま通していた。
    fn drives() -> Vec<String> {
        vec!["C:\\".to_string(), "D:\\".to_string(), "Z:\\".to_string()]
    }

    #[test]
    fn matches_drive_letter_from_native_path() {
        assert_eq!(drive_index_for_path(&drives(), r"D:\work\proj"), Some(1));
    }

    #[test]
    fn matches_drive_root_path() {
        // ドライブ直下（起動引数 / IPC で開く典型）でも一致する。
        assert_eq!(drive_index_for_path(&drives(), r"Z:\"), Some(2));
    }

    #[test]
    fn match_is_case_insensitive() {
        // list_drives の "C:\" に対しパスが小文字ドライブでも一致する。
        assert_eq!(drive_index_for_path(&drives(), r"c:\users"), Some(0));
    }

    #[test]
    fn matches_regardless_of_item_trailing_separator() {
        // 項目側の末尾区切りは正規化する。"C:\" / "C:/" / "C:" のいずれの供給形式でも一致する
        // （#972: `list_drives` は "C:\" を返すが、素の完全一致は "C:" としか噛み合わなかった）。
        let variants = ["C:\\".to_string(), "C:/".to_string(), "C:".to_string()];
        for d in variants {
            assert_eq!(
                drive_index_for_path(std::slice::from_ref(&d), r"C:\Windows"),
                Some(0),
                "item {d:?} should match"
            );
        }
    }

    #[test]
    fn non_disk_path_selects_nothing() {
        // ホーム/セクション/クラウド（ディスク接頭辞なし）は選択を変えない。
        assert_eq!(drive_index_for_path(&drives(), "search://name?q=x"), None);
        assert_eq!(drive_index_for_path(&drives(), r"\\server\share"), None);
    }

    #[test]
    fn unknown_drive_selects_nothing() {
        // 一覧に無いドライブ（取り外し等）では None。呼び出し側が既定へフォールバックする。
        assert_eq!(drive_index_for_path(&drives(), r"E:\"), None);
    }
}
