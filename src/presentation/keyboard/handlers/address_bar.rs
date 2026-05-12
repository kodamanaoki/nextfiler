use super::{KeyHandler, KeyboardStateProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::AddressBarOperation;
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::WindowState;
use std::sync::Mutex;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::MSG;

enum AddressBarMode {
    Normal,
    History { cursor: usize, saved_text: String },
    RegisteredFolder { cursor: usize, saved_text: String },
}

struct ModeState {
    mode: AddressBarMode,
}

pub struct AddressBarKeyHandler {
    main_hwnd: HWND,
    mode_state: Mutex<ModeState>,
}

impl AddressBarKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self {
            main_hwnd,
            mode_state: Mutex::new(ModeState {
                mode: AddressBarMode::Normal,
            }),
        }
    }
}

impl KeyHandler for AddressBarKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // ↑/↓（Ctrl なし）: カスタムモードナビゲーション
        if !ctrl_pressed && (vkey == VK_UP.0 || vkey == VK_DOWN.0) {
            return self.handle_arrow_key(vkey, state);
        }

        // Enter / Tab / Ctrl+Backspace: モードリセット後に通常処理
        if vkey == VK_RETURN.0 || vkey == VK_TAB.0 || (ctrl_pressed && vkey == VK_BACK.0) {
            // Enter キーのとき、履歴/登録フォルダー循環中なら nav_path をアドレスバーにセット
            if vkey == VK_RETURN.0 {
                self.restore_nav_path_for_enter(state);
            }
            self.reset_mode();
            provider.send_message(
                self.main_hwnd,
                WM_APP_KEY_EVENT,
                message.wParam,
                message.lParam,
            );
            return true;
        }

        // Escape: モード中であれば元テキストを復元してからメインウィンドウへ送る
        if vkey == VK_ESCAPE.0 {
            self.restore_and_reset(state);
            provider.send_message(
                self.main_hwnd,
                WM_APP_KEY_EVENT,
                message.wParam,
                message.lParam,
            );
            return true;
        }

        // その他のキー（印字可能文字など）でモードをリセット
        if !ctrl_pressed {
            self.reset_mode();
        }

        // COMBOBOX の標準動作に委ねる
        false
    }
}

impl AddressBarKeyHandler {
    fn reset_mode(&self) {
        if let Ok(mut ms) = self.mode_state.lock() {
            ms.mode = AddressBarMode::Normal;
        }
    }

    /// 履歴/登録フォルダー循環中に Enter が押された場合、表示テキストを nav_path に置き換える。
    /// これにより main_window の handle_return_key が from_string() でパース可能な文字列を受け取る。
    fn restore_nav_path_for_enter(&self, state: &WindowState) {
        let Ok(ms) = self.mode_state.lock() else {
            return;
        };
        let nav = match &ms.mode {
            AddressBarMode::History { cursor, .. } => state
                .services
                .history_manager
                .get_history()
                .unwrap_or_default()
                .get(*cursor)
                .cloned(),
            AddressBarMode::RegisteredFolder { cursor, .. } => state
                .services
                .registered_folder_manager
                .get()
                .get(*cursor)
                .map(|f| f.path.clone()),
            AddressBarMode::Normal => None,
        };
        drop(ms);
        if let Some(nav) = nav {
            if let Some(ab) = &state.ui.ui_components.address_bar {
                ab.set_path(&nav);
            }
        }
    }

    fn restore_and_reset(&self, state: &WindowState) {
        if let Ok(mut ms) = self.mode_state.lock() {
            let saved = match &ms.mode {
                AddressBarMode::History { saved_text, .. } => Some(saved_text.clone()),
                AddressBarMode::RegisteredFolder { saved_text, .. } => Some(saved_text.clone()),
                AddressBarMode::Normal => None,
            };
            ms.mode = AddressBarMode::Normal;
            drop(ms); // ロック解放してから address_bar へアクセス

            if let Some(text) = saved
                && let Some(ab) = &state.ui.ui_components.address_bar
            {
                ab.set_path(&text);
            }
        }
    }

    fn handle_arrow_key(&self, vkey: u16, state: &WindowState) -> bool {
        let Ok(mut ms) = self.mode_state.lock() else {
            return false;
        };

        match &ms.mode {
            AddressBarMode::Normal => {
                if vkey == VK_UP.0 {
                    // 履歴モードへ遷移（履歴 0 件なら何もしない）
                    let history = state
                        .services
                        .history_manager
                        .get_history()
                        .unwrap_or_default();
                    if history.is_empty() {
                        return true;
                    }
                    let saved_text = get_address_bar_text(state);
                    let first = history[0].clone();
                    let first_display = VirtualPath::from_string(&first).address_bar_path();
                    ms.mode = AddressBarMode::History {
                        cursor: 0,
                        saved_text,
                    };
                    drop(ms);
                    set_address_bar_text(state, &first_display);
                } else {
                    // 登録フォルダーモードへ遷移（0 件なら何もしない）
                    let folders = state.services.registered_folder_manager.get();
                    if folders.is_empty() {
                        return true;
                    }
                    let saved_text = get_address_bar_text(state);
                    let first = folders[0].path.clone();
                    let first_display = VirtualPath::from_string(&first).address_bar_path();
                    ms.mode = AddressBarMode::RegisteredFolder {
                        cursor: 0,
                        saved_text,
                    };
                    drop(ms);
                    set_address_bar_text(state, &first_display);
                }
                true
            }

            AddressBarMode::History { cursor, saved_text } => {
                let history = state
                    .services
                    .history_manager
                    .get_history()
                    .unwrap_or_default();
                let cursor = *cursor;
                let saved_text = saved_text.clone();

                if vkey == VK_UP.0 {
                    // 古い履歴へ（末尾で停止、循環なし）
                    if cursor + 1 < history.len() {
                        let new_cursor = cursor + 1;
                        let path = history[new_cursor].clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::History {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                    // 末尾なら何もしない
                } else {
                    // ↓: 新しい履歴へ、または通常モードへ
                    if cursor == 0 {
                        ms.mode = AddressBarMode::Normal;
                        drop(ms);
                        set_address_bar_text(state, &saved_text);
                    } else {
                        let new_cursor = cursor - 1;
                        let path = history[new_cursor].clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::History {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                }
                true
            }

            AddressBarMode::RegisteredFolder { cursor, saved_text } => {
                let folders = state.services.registered_folder_manager.get();
                let cursor = *cursor;
                let saved_text = saved_text.clone();

                if vkey == VK_DOWN.0 {
                    // 次の登録フォルダーへ（末尾で停止、循環なし）
                    if cursor + 1 < folders.len() {
                        let new_cursor = cursor + 1;
                        let path = folders[new_cursor].path.clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::RegisteredFolder {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                    // 末尾なら何もしない
                } else {
                    // ↑: 前の登録フォルダーへ、または通常モードへ
                    if cursor == 0 {
                        ms.mode = AddressBarMode::Normal;
                        drop(ms);
                        set_address_bar_text(state, &saved_text);
                    } else {
                        let new_cursor = cursor - 1;
                        let path = folders[new_cursor].path.clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::RegisteredFolder {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                }
                true
            }
        }
    }
}

fn get_address_bar_text(state: &WindowState) -> String {
    state
        .ui
        .ui_components
        .address_bar
        .as_ref()
        .map(|ab| ab.get_path())
        .unwrap_or_default()
}

fn set_address_bar_text(state: &WindowState, path: &str) {
    if let Some(ab) = &state.ui.ui_components.address_bar {
        ab.set_path(path);
    }
}
