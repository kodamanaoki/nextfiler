use crate::presentation::components::menu;
use crate::presentation::windows::main_window_actions::MainWindowActions;
use crate::presentation::windows::main_window_layout::MainWindowLayout;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::SystemServices::{
    APPCOMMAND_BROWSER_BACKWARD, APPCOMMAND_BROWSER_FORWARD,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FAPPCOMMAND_MASK, WM_APPCOMMAND, WM_CONTEXTMENU, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_MOUSEMOVE,
};

/// `WM_APPCOMMAND` の `lparam` から履歴移動コマンドの id を取り出す（#900）。該当しない
/// アプリケーションコマンド（音量・メディア等）は `None` を返して `DefWindowProc` へ通す。
///
/// `GET_APPCOMMAND_LPARAM` は C マクロで `windows` クレートには無いため、同じ計算
/// （`HIWORD` から発生源ビット [`FAPPCOMMAND_MASK`] を落とす）をここで行う。発生源
/// （マウス / キーボード / OEM）は区別しない。マウスのサイドボタンだけでなく、キーボードの
/// ブラウザーキーからも同じコマンドが届くため。
fn history_command_from_appcommand(lparam: LPARAM) -> Option<usize> {
    let cmd = ((lparam.0 >> 16) as u32) & 0xFFFF & !FAPPCOMMAND_MASK;
    if cmd == APPCOMMAND_BROWSER_BACKWARD.0 {
        Some(menu::IDM_NAV_BACK)
    } else if cmd == APPCOMMAND_BROWSER_FORWARD.0 {
        Some(menu::IDM_NAV_FORWARD)
    } else {
        None
    }
}

/// # Safety
///
/// This function is unsafe because it handles Win32 input messages and raw pointer operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    if state_ptr.is_null() {
        return None;
    }

    // 借用は**アームごとに**作る（#1725）。ここで 1 つ作ってから分配すると、ポップアップの
    // モーダルループを回すアーム（`WM_CONTEXTMENU`）でも借用が生きたままになり、再入した
    // `wnd_proc` が同じポインタから作る `&mut WindowState` と重なる。`app_messages.rs` の
    // `TreeExpandComplete` と同じ形にしてある。
    match msg {
        WM_LBUTTONDOWN => {
            let state = unsafe { &mut *state_ptr };
            let x = (lparam.0 & 0xFFFF) as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
            if unsafe { MainWindowLayout::handle_lbutton_down(hwnd, state, x, y) } {
                if let Some(lv) = &state.ui.pane_manager.panes
                    [state.ui.pane_manager.active_pane_index()]
                .active_tab()
                .list_view
                {
                    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                    let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                }
                Some(LRESULT(0))
            } else {
                None
            }
        }
        WM_LBUTTONUP => {
            unsafe { MainWindowLayout::handle_lbutton_up(hwnd, &mut *state_ptr) };
            None
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
            unsafe { MainWindowLayout::handle_mouse_move(hwnd, &mut *state_ptr, x, y) };
            None
        }
        WM_MBUTTONUP => {
            Some(unsafe { MainWindowActions::handle_wm_mbutton_up(&mut *state_ptr, hwnd, lparam) })
        }
        // ポップアップのモーダルループを回すので `state` を作らない（#1725）。ハンドラーが
        // `GWLP_USERDATA` から取り直して、借用を「開く前 / メニュー中 / 閉じた後」へ割る。
        WM_CONTEXTMENU => {
            Some(unsafe { MainWindowActions::handle_wm_context_menu(hwnd, wparam, lparam) })
        }
        // マウスの戻る / 進むボタン（XBUTTON1 / XBUTTON2）で履歴移動（#900）。
        //
        // `WM_XBUTTONUP` は受けない。押下時にフォーカスがある子（リスト / ツリー / Omnibar）が
        // 先に受け取るためで、代わりに子の `DefWindowProc` が生成する `WM_APPCOMMAND` を待つ。
        // `WM_APPCOMMAND` は `DefWindowProc` が親へ送り上げるので、フォーカスがどこにあっても
        // ここへ届く。両方を処理すると、メインウィンドウ上で押したときだけ二重に動く。
        //
        // 2 ペイン時の対象は**カーソル下のペインではなくアクティブペイン**。`wparam` には発生元の
        // ウィンドウが入るので逆ペインを狙うこともできるが、同じコマンドをパレット（#42）や
        // キーボード（#1037）から実行したときは対象がアクティブペインしかなく、入口ごとに
        // 対象が変わる方が分かりにくい。パンくずとタブの強調もアクティブペインを指している。
        WM_APPCOMMAND => history_command_from_appcommand(lparam).map(|id| {
            unsafe {
                crate::presentation::command_handler::CommandHandler::handle(
                    hwnd,
                    &mut *state_ptr,
                    WPARAM(id),
                    LPARAM(0),
                )
            };
            // 処理したので TRUE を返す（`DefWindowProc` へ渡してシェルへ再送させない）。
            LRESULT(1)
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `WM_APPCOMMAND` の `lparam` を組み立てる。上位ワードに発生源ビットとコマンドが入る。
    fn appcommand_lparam(cmd: u32, device: u32) -> LPARAM {
        LPARAM((((cmd | device) as isize) << 16) | 0x1234)
    }

    #[test]
    fn mouse_side_buttons_map_to_history_commands() {
        use windows::Win32::UI::WindowsAndMessaging::FAPPCOMMAND_MOUSE;
        assert_eq!(
            history_command_from_appcommand(appcommand_lparam(
                APPCOMMAND_BROWSER_BACKWARD.0,
                FAPPCOMMAND_MOUSE
            )),
            Some(menu::IDM_NAV_BACK)
        );
        assert_eq!(
            history_command_from_appcommand(appcommand_lparam(
                APPCOMMAND_BROWSER_FORWARD.0,
                FAPPCOMMAND_MOUSE
            )),
            Some(menu::IDM_NAV_FORWARD)
        );
    }

    /// 発生源は区別しない。キーボードのブラウザーキー（`FAPPCOMMAND_KEY`）でも同じ id になる。
    #[test]
    fn keyboard_browser_keys_map_to_the_same_commands() {
        use windows::Win32::UI::WindowsAndMessaging::FAPPCOMMAND_KEY;
        assert_eq!(
            history_command_from_appcommand(appcommand_lparam(
                APPCOMMAND_BROWSER_BACKWARD.0,
                FAPPCOMMAND_KEY
            )),
            Some(menu::IDM_NAV_BACK)
        );
    }

    /// 音量・メディア等の無関係なアプリケーションコマンドは飲み込まない（`DefWindowProc` へ通す）。
    #[test]
    fn unrelated_appcommands_are_not_consumed() {
        use windows::Win32::System::SystemServices::{
            APPCOMMAND_BROWSER_REFRESH, APPCOMMAND_VOLUME_UP,
        };
        use windows::Win32::UI::WindowsAndMessaging::FAPPCOMMAND_KEY;
        for cmd in [APPCOMMAND_VOLUME_UP.0, APPCOMMAND_BROWSER_REFRESH.0] {
            assert_eq!(
                history_command_from_appcommand(appcommand_lparam(cmd, FAPPCOMMAND_KEY)),
                None
            );
        }
    }

    /// 下位ワード（キー状態 / 座標）は判定に混ざらない。
    #[test]
    fn low_word_is_ignored() {
        use windows::Win32::UI::WindowsAndMessaging::FAPPCOMMAND_MOUSE;
        let with_low_bits =
            LPARAM((((APPCOMMAND_BROWSER_BACKWARD.0 | FAPPCOMMAND_MOUSE) as isize) << 16) | 0xFFFF);
        assert_eq!(
            history_command_from_appcommand(with_low_bits),
            Some(menu::IDM_NAV_BACK)
        );
    }
}
