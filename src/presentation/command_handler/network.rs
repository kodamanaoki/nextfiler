use crate::domain::auth::AuthToken;
use crate::domain::error::AppError;
use crate::presentation::components::menu;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct NetworkHandler;

impl NetworkHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;

        if id_val == menu::IDM_NET_SP_LOGIN {
            Self::handle_sp_login(window, state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_NET_SP_LOGOUT {
            Self::handle_sp_logout(window, state);
            return Some(LRESULT(0));
        }

        None
    }

    fn handle_sp_login(window: HWND, state: &mut WindowState) {
        if let Some(auth) = state.services.auth_service.clone() {
            // バックグラウンドスレッドでログインを実行
            let hwnd_raw = window.0 as isize;
            // フォントを取得 (ダイアログ用)
            let h_font = state.ui.theme_state.h_font.unwrap_or_default();

            let h_font_raw = h_font.0 as isize;

            std::thread::spawn(move || {
                use crate::presentation::dialogs::auth_dialog::AuthWaitDialog;
                use windows::Win32::Graphics::Gdi::HFONT;

                // 非同期でログインを開始
                let auth_clone = auth.clone();
                let thread_auth = std::thread::spawn(move || -> Result<AuthToken, AppError> {
                    auth_clone.start_login(Some(hwnd_raw))
                });

                // ダイアログを表示
                if AuthWaitDialog::show(HWND(hwnd_raw as _), HFONT(h_font_raw as _)) {
                    // ダイアログが正常に閉じられた（または自動で閉じられた）場合
                    match thread_auth.join().unwrap() {
                        Ok(token) => {
                            log::info!("SharePoint login success: {:?}", token.user_email);
                            // TODO: UI スレッドに通知して SharePointFileSystem を有効化
                        }
                        Err(e) => {
                            log::error!("SharePoint login failed: {}", e);
                            // エラー通知
                        }
                    }
                } else {
                    log::info!("SharePoint login cancelled or timed out");
                }
            });
        }
    }

    fn handle_sp_logout(_window: HWND, state: &mut WindowState) {
        if let Some(ref auth) = state.services.auth_service {
            if let Err(e) = auth.logout() {
                log::error!("SharePoint logout failed: {}", e);
            }
            state.services.sharepoint_fs = None;
        }
    }
}
