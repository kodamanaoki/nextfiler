use super::{WindowState, layout_controller::LayoutController};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::NavigationController;
use windows::Win32::Foundation::HWND;

pub struct FileExecuteController;

impl FileExecuteController {
    pub fn handle_edit_file(state: &WindowState, active_idx: usize, window: HWND) {
        if let Some(item) = NavigationController::get_focused_item(state, active_idx)
            && !item.file_type.is_dir()
            && let Some(shell_fs) = state.services.file_system.as_shell_actionable()
        {
            let _ = shell_fs.edit(&item.path, Some(window.0 as isize));
        }
    }

    pub fn handle_execute_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        let item_data = NavigationController::get_focused_item(state, active_idx).map(|item| {
            (
                item.path.clone(),
                item.name.clone(),
                item.file_type.is_dir(),
            )
        });

        if let Some((path, name, is_dir)) = item_data {
            if is_dir {
                // Google Drive の場合: current_path を先に取得して segments 付き VirtualPath を生成する
                let current_path = state
                    .ui
                    .pane_manager
                    .panes
                    .get(active_idx)
                    .map(|pane| pane.active_tab().navigator.get_current_path().clone());

                if let Some(current_path) = current_path {
                    // ピン留め一覧（pinned://, #657）は項目が各ピンの実体。疑似ルートは
                    // Physical 化できないため、activation と同一の共有経路へ合流する
                    // （サービスルートのピンはログイン確認も経る）。
                    if crate::presentation::utils::is_pinned_root(&current_path) {
                        crate::presentation::windows::listview_notify_handler::open_pinned_listing_item(
                            state,
                            window,
                            &path.to_string_lossy(),
                        );
                        return;
                    }
                    let virtual_path = match &current_path {
                        VirtualPath::GoogleDrive { .. } => {
                            let file_id_cow = path.to_string_lossy();
                            let file_id = file_id_cow
                                .strip_prefix("gdrive://")
                                .unwrap_or(&file_id_cow)
                                .to_string();
                            current_path
                                .google_drive_child(&file_id, &name)
                                .unwrap_or_else(|| {
                                    VirtualPath::from_string(&path.to_string_lossy())
                                })
                        }
                        // Box も ID チェーン方式のため、box://{id} を親 segments に表示名つきで
                        // 連結する（ダブルクリック経路と同じ変換。Physical に落とすと id 喪失）。
                        VirtualPath::Box { .. } => {
                            let file_id_cow = path.to_string_lossy();
                            let file_id = file_id_cow
                                .strip_prefix("box://")
                                .unwrap_or(&file_id_cow)
                                .to_string();
                            current_path.box_child(&file_id, &name).unwrap_or_else(|| {
                                VirtualPath::from_string(&path.to_string_lossy())
                            })
                        }
                        _ => VirtualPath::from_physical(path.clone()),
                    };
                    // 非同期ナビゲーション（旧 set_path + refresh_pane を 1 回で）。
                    NavigationController::navigate_to_path(
                        state,
                        window,
                        active_idx,
                        virtual_path,
                        None,
                    );
                }
            } else {
                if let Some(shell_fs) = state.services.file_system.as_shell_actionable() {
                    let _ = shell_fs.execute(&path, None);
                }
                LayoutController::restore_focus(state);
            }
        }
    }
}
