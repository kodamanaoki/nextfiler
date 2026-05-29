use super::WindowState;
use crate::application::job_manager::TreeExpansionProducer;
use crate::domain::FileSystem;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::onedrive_filesystem::{OneDriveFileSystem, OneDriveType};
use crate::presentation::components::specs::TreeViewOperation;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

pub const SHAREPOINT_ROOT_PATH: &str = "sharepoint-root://";
pub const SHAREPOINT_SITE_PREFIX: &str = "sharepoint-site://";
pub const ONEDRIVE_ROOT_PATH: &str = "onedrive-root://";
pub const ONEDRIVE_PERSONAL_PATH: &str = "onedrive-personal://";
pub const ONEDRIVE_BUSINESS_PATH: &str = "onedrive-business://";

fn site_display_name(site_url: &str) -> &str {
    site_url.rsplit('/').next().unwrap_or(site_url)
}

pub struct TreeController;

impl TreeController {
    pub fn find_tree_item_by_virtual_path(
        state: &WindowState,
        vpath: &VirtualPath,
    ) -> Option<isize> {
        for (h_item, p) in &state.ui.tree_view_state.item_map {
            if p == vpath {
                return Some(*h_item);
            }
        }
        None
    }

    /// 後方互換: PathBuf を VirtualPath に変換して検索する
    pub fn find_tree_item_by_path(state: &WindowState, path: &Path) -> Option<isize> {
        let vpath = VirtualPath::from_string(&path.to_string_lossy());
        Self::find_tree_item_by_virtual_path(state, &vpath)
    }

    pub fn sync_tree_with_current_path(state: &mut WindowState, hwnd: HWND) {
        let current_vpath = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        // 前回の非同期待ち状態をリセットしてから再開始する
        state.ui.tree_view_state.pending_selection_path = None;

        if state.ui.tree_view_state.view.is_some() {
            state.ui.tree_view_state.ignore_selection_change = true;

            // 展開すべき VirtualPath のリストを作成する
            let mut paths_to_expand: Vec<VirtualPath> = Vec::new();
            let mut temp_path = current_vpath.clone();

            paths_to_expand.push(temp_path.clone());

            // 親を辿る
            while let Some(parent) = temp_path.parent() {
                paths_to_expand.push(parent.clone());
                temp_path = parent;
            }

            // ドライブ（物理パスのルート）の場合、「このPC」を親として追加する
            if let VirtualPath::Physical(p) = &temp_path
                && p.parent().is_none()
            {
                let pc_vpath =
                    VirtualPath::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
                paths_to_expand.push(pc_vpath);
            }

            // SharePoint パスの場合は sharepoint-root:// と（通常サイトなら）サイトノードを親として追加する
            if matches!(current_vpath, VirtualPath::SharePoint { .. }) {
                let url = current_vpath.to_canonical_url();
                if let Some((site_url, _, _)) = VirtualPath::parse_sharepoint_url_parts(&url)
                    && site_url.contains('/')
                {
                    paths_to_expand.push(VirtualPath::Physical(PathBuf::from(format!(
                        "{}{}",
                        SHAREPOINT_SITE_PREFIX, site_url
                    ))));
                }
                paths_to_expand.push(VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH)));
            }

            if matches!(current_vpath, VirtualPath::OneDrive { .. }) {
                paths_to_expand.push(VirtualPath::Physical(PathBuf::from(ONEDRIVE_ROOT_PATH)));
            }

            if matches!(current_vpath, VirtualPath::GoogleDrive { .. }) {
                paths_to_expand.push(VirtualPath::GoogleDrive {
                    segments: vec![("root".into(), "Google Drive".into())],
                });
            }

            if matches!(current_vpath, VirtualPath::Dropbox { .. }) {
                paths_to_expand.push(VirtualPath::Dropbox {
                    url: "https://www.dropbox.com/home".to_string(),
                });
            }

            paths_to_expand.reverse();

            // 非同期読み込みを起動したかどうか（起動した場合は完了後にリトライが必要）
            let mut async_load_triggered = false;

            for path in &paths_to_expand {
                let h_item = if let Some(h) = Self::find_tree_item_by_virtual_path(state, path) {
                    h
                } else {
                    // 親ノードを展開して子を追加（非同期）
                    if let Some(parent_path) = path.parent()
                        && let Some(h_parent) =
                            Self::find_tree_item_by_virtual_path(state, &parent_path)
                    {
                        Self::populate_tree_children(
                            state,
                            hwnd,
                            h_parent,
                            &parent_path.to_path_buf(),
                        );
                        async_load_triggered = true;
                    }

                    // SharePoint URL が item_map にない場合: 上位ノードを同期展開する
                    if matches!(path, VirtualPath::SharePoint { .. }) {
                        let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
                        if let Some(h_sp) = Self::find_tree_item_by_virtual_path(state, &sp_root) {
                            Self::populate_sharepoint_root_children(state, hwnd, h_sp);
                        }
                        // 通常サイトの場合はサイトノードも同期展開する
                        if let VirtualPath::SharePoint { url } = path
                            && let Some((site_url, _, _)) =
                                VirtualPath::parse_sharepoint_url_parts(url)
                            && site_url.contains('/')
                        {
                            let site_vpath = VirtualPath::Physical(PathBuf::from(format!(
                                "{}{}",
                                SHAREPOINT_SITE_PREFIX, site_url
                            )));
                            if let Some(h_site) =
                                Self::find_tree_item_by_virtual_path(state, &site_vpath)
                            {
                                Self::populate_sharepoint_site_children(state, h_site, &site_url);
                            }
                        }
                    }

                    // 特別に「このPC」の子供としてドライブ（C:\等）を探すケースを考慮
                    let pc_vpath =
                        VirtualPath::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
                    if let Some(h_pc) = Self::find_tree_item_by_virtual_path(state, &pc_vpath) {
                        Self::populate_tree_children(state, hwnd, h_pc, &pc_vpath.to_path_buf());
                        async_load_triggered = true;
                    }

                    // 非同期読み込み中のため、子はまだ挿入されていない。
                    // 読み込み完了後に handle_tree_children_loaded 経由でリトライされる。
                    match Self::find_tree_item_by_virtual_path(state, path) {
                        Some(h) => h,
                        None => continue,
                    }
                };
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.expand(h_item);
                }
                // OneDrive/GD/Dropbox ルート/ドライブの展開は非同期のためリトライを設定する
                if matches!(path, VirtualPath::Physical(p) if p.to_string_lossy() == ONEDRIVE_ROOT_PATH)
                    || matches!(path, VirtualPath::OneDrive { .. })
                    || matches!(path, VirtualPath::GoogleDrive { .. })
                    || matches!(path, VirtualPath::Dropbox { .. })
                {
                    async_load_triggered = true;
                }
            }

            // 最後に選択
            if let Some(h_item) = Self::find_tree_item_by_virtual_path(state, &current_vpath)
                && let Some(tv) = &state.ui.tree_view_state.view
            {
                tv.select_item(h_item);
            }

            state.ui.tree_view_state.ignore_selection_change = false;

            // 非同期読み込みが起動された場合は、完了後にこの関数が再呼び出しされるよう記録する
            if async_load_triggered {
                state.ui.tree_view_state.pending_selection_path = Some(current_vpath);
            }
        }
    }

    /// 指定された `(fs, path)` で `h_item` の子要素展開ジョブを Concurrent レーンに投入する。
    /// 5 種類のクラウド/ローカル展開パスから共通呼び出しできるよう、has_dummy 確認、
    /// 旧 in-flight ジョブのキャンセル、新ジョブ投入を集約する。
    fn spawn_tree_expansion_job(
        state: &mut WindowState,
        h_item: isize,
        fs: Arc<dyn FileSystem>,
        path: PathBuf,
    ) {
        // ダミー子の有無を確認（既に実データが入っているなら何もしない）
        let has_dummy = if let Some(tv) = &state.ui.tree_view_state.view {
            let h_child = tv.get_child(h_item);
            if h_child == 0 {
                return;
            }
            tv.get_item_text(h_child).is_empty()
        } else {
            return;
        };
        if !has_dummy {
            return;
        }
        Self::submit_tree_expansion(state, h_item, |jm, h_item| {
            jm.request_tree_expansion(fs, path, h_item)
        });
    }

    /// `spawn_tree_expansion_job` / `populate_onedrive_root_children` から呼ぶ低レイヤ。
    /// has_dummy チェックは呼び出し側で済んでいる前提で、旧 in-flight ジョブのキャンセルと
    /// 新ジョブ投入を行う。
    ///
    /// 同一 `h_item` で先行ジョブが残っていた場合は `request_cancel` で止めてから
    /// `in_flight_expansions` を新ジョブの JobId で上書きする。これにより
    /// 受信側 (`handle_tree_expansion_complete`) は古い completion を JobId 照合で
    /// 識別・破棄できる。
    fn submit_tree_expansion<F>(state: &mut WindowState, h_item: isize, submit: F)
    where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
            isize,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        // 折りたたみ→再展開などで来た古いジョブをキャンセルしてから新ジョブを投入する。
        // 旧 JobId の completion は後段で破棄されるため、ここでは `in_flight_expansions`
        // から即時に取り除く必要はないが、submit が失敗した (None) ケースで stale な
        // JobId が残らないように一旦削除する。
        let old_id = state
            .ui
            .tree_view_state
            .in_flight_expansions
            .remove(&h_item);
        if let (Some(old_id), Some(jm)) = (old_id, state.services.job_manager.as_ref()) {
            jm.request_cancel(old_id);
        }
        if let Some(jm) = state.services.job_manager.as_ref()
            && let Some(job_id) = submit(jm, h_item)
        {
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .insert(h_item, job_id);
        }
    }

    /// 指定されたツリー項目の子要素を Concurrent レーンのジョブとして非同期に読み込む。
    /// 完了後、`WM_APP_TREE_EXPAND_COMPLETE` メッセージで UI スレッドに通知する。
    pub fn populate_tree_children(state: &mut WindowState, hwnd: HWND, h_item: isize, path: &Path) {
        // SharePoint 親ノードは登録済みサイトを同期的に展開する
        let path_str = path.to_string_lossy();
        if path_str == SHAREPOINT_ROOT_PATH {
            Self::populate_sharepoint_root_children(state, hwnd, h_item);
            return;
        }
        if let Some(site_url) = path_str.strip_prefix(SHAREPOINT_SITE_PREFIX) {
            let site_url = site_url.to_string();
            Self::populate_sharepoint_site_children(state, h_item, &site_url);
            return;
        }
        if path_str == ONEDRIVE_ROOT_PATH {
            Self::populate_onedrive_root_children(state, hwnd, h_item);
            return;
        }
        // OneDrive Personal プレースホルダー: 未ログインならログイン確認、ログイン済みなら実 URL へ委譲
        if path_str == ONEDRIVE_PERSONAL_PATH {
            let is_authed = state
                .services
                .onedrive_personal_auth_service
                .as_ref()
                .and_then(|a| a.is_authenticated().ok())
                .unwrap_or(false);
            if !is_authed {
                let confirmed =
                    crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                        hwnd,
                        "OneDrive Personal",
                    );
                if confirmed
                    && let Some(auth) = state.services.onedrive_personal_auth_service.clone()
                {
                    state.ui.tree_view_state.pending_onedrive_nav = Some(crate::presentation::windows::window_state::tree_view_state::OneDrivePending::Personal);
                    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                    use crate::presentation::constants::msg::*;
                    use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                    AuthenticationOrchestrator::run_login(
                        hwnd.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "OneDrive Personal",
                        WM_APP + WM_APP_OFFSET_ODP_LOGIN_SUCCESS,
                        WM_APP + WM_APP_OFFSET_ODP_LOGIN_ERROR,
                    );
                }
            }
            // ダミーをそのまま残す（ログイン後に再展開できるよう）
            return;
        }
        // OneDrive Business プレースホルダー: 未ログインならログイン確認
        if path_str == ONEDRIVE_BUSINESS_PATH {
            let is_authed = state
                .services
                .onedrive_business_auth_service
                .as_ref()
                .and_then(|a| a.is_authenticated().ok())
                .unwrap_or(false);
            if !is_authed {
                let confirmed =
                    crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                        hwnd,
                        "OneDrive Business",
                    );
                if confirmed && let Some(auth) = state.services.auth_service.clone() {
                    state.ui.tree_view_state.pending_onedrive_nav = Some(crate::presentation::windows::window_state::tree_view_state::OneDrivePending::Business);
                    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                    use crate::presentation::constants::msg::*;
                    use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                    AuthenticationOrchestrator::run_login(
                        hwnd.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "SharePoint/OneDrive Business",
                        WM_APP + WM_APP_OFFSET_SP_LOGIN_SUCCESS,
                        WM_APP + WM_APP_OFFSET_SP_LOGIN_ERROR,
                    );
                }
            }
            return;
        }
        // OneDrive Personal/Business ドライブルート URL の展開
        if matches!(
            VirtualPath::from_string(&path_str),
            VirtualPath::OneDrive { .. }
        ) {
            let fs = if path_str.contains("onedrive.live.com") {
                state.services.cloud_fs.onedrive_personal()
            } else {
                state.services.cloud_fs.onedrive_business()
            };
            if let Some(fs) = fs {
                Self::spawn_tree_expansion_job(state, h_item, fs, path.to_path_buf());
            }
            return;
        }
        // SharePoint URL (ライブラリルート/サブフォルダ) の展開
        if matches!(
            VirtualPath::from_string(&path_str),
            VirtualPath::SharePoint { .. }
        ) {
            if let Some(fs) = state.services.cloud_fs.sharepoint() {
                Self::spawn_tree_expansion_job(state, h_item, fs, path.to_path_buf());
            }
            return;
        }
        // Google Drive: path は to_path_buf() で file_id のみになり from_string() が Physical と誤判定するため item_map から取得する
        let gdrive_fs_path = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .and_then(|vp| {
                if matches!(vp, VirtualPath::GoogleDrive { .. }) {
                    Some(vp.to_fs_path())
                } else {
                    None
                }
            });
        if let Some(fs_path) = gdrive_fs_path {
            // Google Drive が未ログインの場合はログイン確認を表示する
            if state.services.cloud_fs.google_drive().is_none() {
                let confirmed =
                    crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                        hwnd,
                        "Google Drive",
                    );
                if confirmed && let Some(auth) = state.services.google_drive_auth_service.clone() {
                    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                    use crate::presentation::constants::msg::*;
                    use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                    AuthenticationOrchestrator::run_login(
                        hwnd.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "Google Drive",
                        WM_APP + WM_APP_OFFSET_GD_LOGIN_SUCCESS,
                        WM_APP + WM_APP_OFFSET_GD_LOGIN_ERROR,
                    );
                }
                // ダミーをそのまま残す
                return;
            }
            if let Some(fs) = state.services.cloud_fs.google_drive() {
                Self::spawn_tree_expansion_job(state, h_item, fs, fs_path);
            }
            return;
        }
        // Dropbox: item_map から VirtualPath::Dropbox を取得してリスト
        let dropbox_fs_path = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .and_then(|vp| {
                if matches!(vp, VirtualPath::Dropbox { .. }) {
                    Some(vp.to_fs_path())
                } else {
                    None
                }
            });
        if let Some(fs_path) = dropbox_fs_path {
            if state.services.cloud_fs.dropbox().is_none() {
                let confirmed =
                    crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                        hwnd, "Dropbox",
                    );
                if confirmed && let Some(auth) = state.services.dropbox_auth_service.clone() {
                    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                    use crate::presentation::constants::msg::*;
                    use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                    AuthenticationOrchestrator::run_login(
                        hwnd.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "Dropbox",
                        WM_APP + WM_APP_OFFSET_DROPBOX_LOGIN_SUCCESS,
                        WM_APP + WM_APP_OFFSET_DROPBOX_LOGIN_ERROR,
                    );
                }
                return;
            }
            if let Some(fs) = state.services.cloud_fs.dropbox() {
                Self::spawn_tree_expansion_job(state, h_item, fs, fs_path);
            }
            return;
        }
        // ローカル / Shell パスのフォールバック
        let fs = if VirtualPath::is_shell_parsing_name(&path.to_string_lossy()) {
            state.services.shell_fs.clone()
        } else {
            state.services.file_system.clone()
        };
        Self::spawn_tree_expansion_job(state, h_item, fs, path.to_path_buf());
    }

    /// `TreeExpansionJob` から届いた子要素リストをツリーに挿入する。
    /// `WM_APP_TREE_EXPAND_COMPLETE` ハンドラから呼ばれる。
    ///
    /// 挿入後、sync_tree_with_current_path が中断中であればリトライして
    /// 深い階層のノードまで展開・選択を完了させる。
    ///
    /// # Safety
    /// `payload_ptr` は `Box::into_raw(Box<TreeExpansionCompletion>)` で生成された有効なポインタ
    /// でなければならない。
    pub unsafe fn handle_tree_expansion_complete(
        state: &mut WindowState,
        hwnd: HWND,
        payload_ptr: isize,
    ) {
        if payload_ptr == 0 {
            return;
        }
        // ポインタから所有権を回収（notifier 側で PostMessageW に渡したものを解放）
        let completion = unsafe {
            *Box::from_raw(
                payload_ptr as *mut crate::application::job_manager::TreeExpansionCompletion,
            )
        };
        let h_item = completion.h_item;

        // 現在 in-flight として登録されている JobId と一致する場合のみ反映する。
        // 不一致 (= キャンセル済み / 上書き済み / 既に消費済み) の場合は payload を破棄して終了。
        // `TreeExpansionJob` は同期 I/O 中は止められず、キャンセル後も `OperationCancelled` の
        // completion を送る。古い completion をそのまま反映すると、空 Vec で `delete_children`
        // が走り、再展開済みノードやリフレッシュ済みクラウドルートの子要素を消してしまう。
        let is_current =
            state.ui.tree_view_state.in_flight_expansions.get(&h_item) == Some(&completion.job_id);
        if !is_current {
            return;
        }
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .remove(&h_item);

        // 結果が Err（キャンセル/IO 失敗）の場合は空 Vec として扱い、ダミー削除のみ実行する
        // （旧 std::thread::spawn 実装の `Err(_) => Vec::new()` と同じ挙動）。
        let dirs = completion.result.unwrap_or_default();

        // アイテムが削除されていたら無視
        if !state.ui.tree_view_state.item_map.contains_key(&h_item) {
            return;
        }

        // Google Drive の場合は親 VirtualPath を直接取得する（name 情報が保持される）
        let parent_gdrive_vpath: Option<VirtualPath> = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .and_then(|vp| {
                if matches!(vp, VirtualPath::GoogleDrive { .. }) {
                    Some(vp.clone())
                } else {
                    None
                }
            });

        // ダミー以外に bookkeeping 残骸があれば事前にクリーンアップする (#477 レビュー指摘 5)。
        Self::clear_tree_subtree_state(state, h_item);
        if let Some(tv) = &state.ui.tree_view_state.view {
            // ダミープレースホルダーを削除
            tv.delete_children(h_item);

            for dir in dirs {
                if dir.name == "." || dir.name == ".." {
                    continue;
                }
                // 仮アイコンで先に挿入し、可視範囲ロール解決ジョブ (#477) が後で
                // 実アイコンに差し替える。クラウド/シェルパスは PIDL 解決等で IO 発生し得るため
                // UI スレッドでブロックを避ける。
                let icon_index =
                    crate::presentation::icon_helper::placeholder_icon_index(&dir.file_type);

                // Google Drive の場合: 親の segments に file_id と表示名を追加した VirtualPath を登録する
                let child_vpath = if let Some(ref parent_vpath) = parent_gdrive_vpath {
                    let file_id_cow = dir.path.to_string_lossy();
                    let file_id = file_id_cow
                        .strip_prefix("gdrive://")
                        .unwrap_or(&file_id_cow)
                        .to_string();
                    parent_vpath
                        .google_drive_child(&file_id, &dir.name)
                        .unwrap_or_else(|| VirtualPath::from_string(&dir.path.to_string_lossy()))
                } else {
                    VirtualPath::from_string(&dir.path.to_string_lossy())
                };

                let h_new = tv.insert_item(&dir.name, Some(h_item), 0, icon_index);
                state.ui.tree_view_state.item_map.insert(h_new, child_vpath);
                // 子アイテムにダミーを追加（展開ボタン表示用）
                tv.insert_item("", Some(h_new), 0, -1);
            }
        }

        // 新規挿入された子ノード群のアイコンを Concurrent レーンで非同期解決する。
        // 解決結果は `WM_APP_ROLE_RESOLVED` 経由で `apply_resolved_icon_to_tree` に届き、
        // HTREEITEM 経由でアイコンを差し替える（#477）。
        Self::submit_role_resolves_for_children(state, h_item);

        // sync_tree_with_current_path が非同期読み込み待ちで中断していた場合、
        // 子の挿入が完了したのでリトライする。take() でフラグをクリアしてから呼ぶ。
        if state
            .ui
            .tree_view_state
            .pending_selection_path
            .take()
            .is_some()
        {
            Self::sync_tree_with_current_path(state, hwnd);
        }
    }

    /// 指定した親 `h_parent` の直下にある全ノードのアイコンを `RoleResolveJob` で
    /// 非同期に解決する。`tv.insert_item` した直後（仮アイコンで描画済み）に呼ぶ。
    fn submit_role_resolves_for_children(state: &mut WindowState, h_parent: isize) {
        // 親直下の子のうち「現在可視」のものだけを対象として `submit_role_resolves_for`
        // に流す。スクロール後に新たに可視になった子は `submit_role_resolves_for_visible_tree_nodes`
        // で追加投入される (#477 PR レビュー指摘 1/3)。
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        let tv_handle = tv.get_handle();
        let visible: std::collections::HashSet<isize> =
            crate::presentation::components::treeview::viewport::get_visible_handles(tv_handle)
                .into_iter()
                .collect();

        // 直下の子 HTREEITEM 群を順次たどり、可視のものだけ収集する。
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Controls::{TVGN_CHILD, TVGN_NEXT, TVM_GETNEXTITEM};
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        let mut targets = Vec::new();
        let mut h_child = unsafe {
            SendMessageW(
                tv_handle,
                TVM_GETNEXTITEM,
                Some(WPARAM(TVGN_CHILD as usize)),
                Some(LPARAM(h_parent)),
            )
            .0 as isize
        };
        while h_child != 0 {
            if visible.contains(&h_child) {
                targets.push(h_child);
            }
            h_child = unsafe {
                SendMessageW(
                    tv_handle,
                    TVM_GETNEXTITEM,
                    Some(WPARAM(TVGN_NEXT as usize)),
                    Some(LPARAM(h_child)),
                )
                .0 as isize
            };
        }
        Self::submit_role_resolves_for(state, &targets);
    }

    /// `handles` の各 HTREEITEM について、未解決/未投入のものだけロール解決ジョブを投入する。
    /// 既に解決済み・投入済みのものは bookkeeping を見てスキップする。
    fn submit_role_resolves_for(state: &mut WindowState, handles: &[isize]) {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        let resolver = state.services.role_resolver.clone();
        for &h in handles {
            if state.ui.tree_view_state.resolved_role_handles.contains(&h)
                || state
                    .ui
                    .tree_view_state
                    .in_flight_role_jobs
                    .contains_key(&h)
            {
                continue;
            }
            let Some(vpath) = state.ui.tree_view_state.item_map.get(&h).cloned() else {
                continue;
            };
            // VirtualPath の variant に応じて (resolver に渡す path, is_virtual) を決める。
            // `to_path_buf` を介すと Physical でも canonical URL ("file:///C:/...") になり
            // SHGetFileInfoW が PIDL 解決できないため、Physical/Shell は実 OS パス文字列を直接使う。
            let (path, is_virtual) = match &vpath {
                VirtualPath::Physical(p) => (p.clone(), false),
                VirtualPath::Shell(s) => (std::path::PathBuf::from(s), false),
                _ => (vpath.to_path_buf(), true),
            };
            let item = crate::application::roles_updater::RoleItem {
                index: h as usize,
                path,
                file_type: FileType::Directory,
                name: tv.get_item_text(h),
                is_virtual,
            };
            let job_id = jm.request_role_resolve(
                crate::application::roles_updater::TREE_VIEW_ID,
                item,
                crate::application::roles_updater::RoleKind::Icon,
                resolver.clone(),
            );
            state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .insert(h, job_id);
        }
    }

    /// `WM_APP_TV_VIEWPORT_CHANGED`（TreeView のスクロール/ホイール）受信時に呼ばれる。
    /// 現在の可視 HTREEITEM 集合に対して、未解決ノードのロール解決ジョブを追加投入し、
    /// 範囲外の in-flight をキャンセルする。
    pub fn submit_role_resolves_for_visible_tree_nodes(state: &mut WindowState) {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        let tv_handle = tv.get_handle();
        let visible: Vec<isize> =
            crate::presentation::components::treeview::viewport::get_visible_handles(tv_handle);
        let visible_set: std::collections::HashSet<isize> = visible.iter().copied().collect();

        // 範囲外になった in-flight をキャンセル。
        if let Some(jm) = state.services.job_manager.as_ref() {
            let to_cancel: Vec<(isize, crate::application::job_manager::JobId)> = state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .iter()
                .filter(|(h, _)| !visible_set.contains(h))
                .map(|(h, id)| (*h, *id))
                .collect();
            for (h, id) in to_cancel {
                jm.request_cancel(id);
                state.ui.tree_view_state.in_flight_role_jobs.remove(&h);
            }
        }

        Self::submit_role_resolves_for(state, &visible);
    }

    /// `h_parent` の子孫の HTREEITEM 集合を TV から再帰的に列挙する（h_parent 自身は含めない）。
    fn collect_descendant_tree_handles(tv_handle: HWND, h_parent: isize) -> Vec<isize> {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Controls::{TVGN_CHILD, TVGN_NEXT, TVM_GETNEXTITEM};
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        let mut result = Vec::new();
        let mut stack = vec![h_parent];
        while let Some(parent) = stack.pop() {
            let mut h_child = unsafe {
                SendMessageW(
                    tv_handle,
                    TVM_GETNEXTITEM,
                    Some(WPARAM(TVGN_CHILD as usize)),
                    Some(LPARAM(parent)),
                )
                .0 as isize
            };
            while h_child != 0 {
                result.push(h_child);
                stack.push(h_child);
                h_child = unsafe {
                    SendMessageW(
                        tv_handle,
                        TVM_GETNEXTITEM,
                        Some(WPARAM(TVGN_NEXT as usize)),
                        Some(LPARAM(h_child)),
                    )
                    .0 as isize
                };
            }
        }
        result
    }

    /// `tv.delete_children(h_parent)` を呼ぶ前に必ず呼ぶ。`h_parent` の子孫として TV に
    /// 登録されている HTREEITEM を `item_map` / `resolved_role_handles` / `in_flight_role_jobs`
    /// から漏れなく除去し、in-flight ジョブはキャンセルする。Win32 が HTREEITEM 値を再利用
    /// しても古い「解決済み」フラグが新規ノードへ持ち越されないようにする (#477 PR レビュー指摘 5)。
    pub fn clear_tree_subtree_state(state: &mut WindowState, h_parent: isize) {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        let descendants = Self::collect_descendant_tree_handles(tv.get_handle(), h_parent);
        if descendants.is_empty() {
            return;
        }
        let mut to_cancel = Vec::new();
        for h in &descendants {
            state.ui.tree_view_state.item_map.remove(h);
            state.ui.tree_view_state.resolved_role_handles.remove(h);
            if let Some(id) = state.ui.tree_view_state.in_flight_role_jobs.remove(h) {
                to_cancel.push(id);
            }
        }
        if let Some(jm) = state.services.job_manager.as_ref() {
            for id in to_cancel {
                jm.request_cancel(id);
            }
        }
    }

    /// `item_map` から消えた HTREEITEM を bookkeeping からも掃除する。
    /// `refresh_tree_path` 等で `item_map.retain` を呼んだ直後に呼ぶ。
    pub fn gc_tree_role_bookkeeping(state: &mut WindowState) {
        let valid: std::collections::HashSet<isize> =
            state.ui.tree_view_state.item_map.keys().copied().collect();
        state
            .ui
            .tree_view_state
            .resolved_role_handles
            .retain(|h| valid.contains(h));
        if let Some(jm) = state.services.job_manager.as_ref() {
            let to_drop: Vec<(isize, crate::application::job_manager::JobId)> = state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .iter()
                .filter(|(h, _)| !valid.contains(h))
                .map(|(h, id)| (*h, *id))
                .collect();
            for (h, id) in to_drop {
                jm.request_cancel(id);
                state.ui.tree_view_state.in_flight_role_jobs.remove(&h);
            }
        }
    }

    /// `WM_APP_ROLE_RESOLVED` から TreeView 用ペイロードを受け取り、HTREEITEM の
    /// アイコンを差し替える。`index` には HTREEITEM の `isize` を `usize` キャストした値が
    /// 入っているのでそのまま戻して使う。
    pub fn apply_resolved_icon_to_tree(state: &mut WindowState, index: usize, icon: i32) {
        let h_item = index as isize;
        // in-flight から外し、resolved 集合に追加（item_map に既に存在しない場合は無視）。
        state.ui.tree_view_state.in_flight_role_jobs.remove(&h_item);
        if h_item == 0 || !state.ui.tree_view_state.item_map.contains_key(&h_item) {
            return;
        }
        state
            .ui
            .tree_view_state
            .resolved_role_handles
            .insert(h_item);

        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Controls::{
            TVIF_HANDLE, TVIF_IMAGE, TVIF_SELECTEDIMAGE, TVITEMW, TVM_SETITEMW,
        };
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        let mut item = TVITEMW {
            mask: TVIF_HANDLE | TVIF_IMAGE | TVIF_SELECTEDIMAGE,
            hItem: windows::Win32::UI::Controls::HTREEITEM(h_item),
            iImage: icon,
            iSelectedImage: icon,
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                tv.get_handle(),
                TVM_SETITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    pub fn refresh_tree_path(state: &mut WindowState, path: &Path) {
        let vpath = VirtualPath::from_string(&path.to_string_lossy());
        let Some(h_item) = Self::find_tree_item_by_virtual_path(state, &vpath) else {
            return;
        };
        // TV から消す前に bookkeeping を漏れなく除去する (#477 レビュー指摘 5)。
        Self::clear_tree_subtree_state(state, h_item);
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.delete_children(h_item);
            // Clean up map: path の子孫エントリを削除（自身は残す）
            // セパレータ付きプレフィックスで比較してコンポーネント境界を保つ
            let path_str = vpath.to_canonical_url();
            // canonical URL の区切り: Shell は parsing name 由来でバックスラッシュ、他は `/`
            let sep = match &vpath {
                VirtualPath::Shell(_) => '\\',
                _ => '/',
            };
            let path_prefix = format!("{}{}", path_str, sep);
            state.ui.tree_view_state.item_map.retain(|_, vp| {
                let vp_str = vp.to_canonical_url();
                vp_str == path_str || !vp_str.starts_with(&path_prefix)
            });

            // Repopulate
            let fs = if VirtualPath::is_shell_parsing_name(&path.to_string_lossy()) {
                state.services.shell_fs.clone()
            } else {
                state.services.file_system.clone()
            };
            if let Ok(items) = fs.list_directory(path) {
                let mut dirs: Vec<_> = items.into_iter().filter(|i| i.file_type.is_dir()).collect();
                dirs.sort_by(|a, b| a.name.cmp(&b.name));

                for dir in dirs {
                    if dir.name == "." || dir.name == ".." {
                        continue;
                    }
                    // 仮アイコンで先に挿入し、可視範囲ロール解決ジョブ (#477) が後で差し替える。
                    let icon_index =
                        crate::presentation::icon_helper::placeholder_icon_index(&dir.file_type);
                    let h_new = tv.insert_item(&dir.name, Some(h_item), 0, icon_index);
                    state
                        .ui
                        .tree_view_state
                        .item_map
                        .insert(h_new, VirtualPath::from_string(&dir.path.to_string_lossy()));
                    // Add dummy to child
                    tv.insert_item("", Some(h_new), 0, -1);
                }
            }
            // Ensure expanded
            tv.expand(h_item);
        }
        // 新規挿入された子ノードのアイコンを非同期解決する。
        // (古い子孫の bookkeeping は delete_children 前の `clear_tree_subtree_state` で除去済み。)
        if let Some(h_parent) = Self::find_tree_item_by_virtual_path(state, &vpath) {
            Self::submit_role_resolves_for_children(state, h_parent);
        }
    }

    /// SharePoint 親ノードの子要素を同期的に挿入する。
    /// - 登録済みサイトが0件かつ未認証: URL 入力ダイアログを表示してログインを促す
    /// - デフォルトサイト（/sites/ なし）: ライブラリを SP 直下に配置
    /// - 通常サイト: サイトノード（sharepoint-site://）を挿入し、ライブラリはその下に遅延展開
    pub fn populate_sharepoint_root_children(state: &mut WindowState, hwnd: HWND, h_item: isize) {
        let has_dummy = if let Some(tv) = &state.ui.tree_view_state.view {
            let h_child = tv.get_child(h_item);
            if h_child == 0 {
                return;
            }
            tv.get_item_text(h_child).is_empty()
        } else {
            return;
        };
        if !has_dummy {
            return;
        }

        // 未認証なら登録済みサイトの有無に関わらずログインを促す
        let is_authed = state
            .services
            .auth_service
            .as_ref()
            .and_then(|a| a.is_authenticated().ok())
            .unwrap_or(false);
        if !is_authed {
            let confirmed =
                crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                    hwnd,
                    "SharePoint",
                );
            Self::clear_tree_subtree_state(state, h_item);
            if let Some(tv) = &state.ui.tree_view_state.view {
                tv.delete_children(h_item);
                tv.insert_item("", Some(h_item), 0, -1);
            }
            if confirmed && let Some(auth) = state.services.auth_service.clone() {
                state.ui.tree_view_state.pending_sharepoint_root_expand = true;
                use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                use crate::presentation::constants::msg::*;
                use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                AuthenticationOrchestrator::run_login(
                    hwnd.0 as isize,
                    state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                    auth,
                    "SharePoint/OneDrive Business",
                    WM_APP + WM_APP_OFFSET_SP_LOGIN_SUCCESS,
                    WM_APP + WM_APP_OFFSET_SP_LOGIN_ERROR,
                );
            }
            return;
        }

        // 認証済み: 登録済みサイトを収集
        let folders: Vec<_> = state
            .services
            .registered_folder_manager
            .get()
            .into_iter()
            .filter(|f| {
                matches!(
                    VirtualPath::from_string(&f.path),
                    VirtualPath::SharePoint { .. }
                )
            })
            .collect();

        // 登録済みサイトが0件のとき: URL 入力ダイアログを表示
        if folders.is_empty() {
            let h_font = state.ui.theme_state.h_font.unwrap_or_default();
            let result =
                crate::presentation::dialogs::sharepoint_site_dialog::SharepointSiteDialog::show(
                    hwnd, h_font,
                );
            let Some((url, label)) = result else {
                // キャンセル: ダミーを再挿入して展開ボタンを維持する
                Self::clear_tree_subtree_state(state, h_item);
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.delete_children(h_item);
                    tv.insert_item("", Some(h_item), 0, -1);
                }
                return;
            };
            let label_opt = if label.is_empty() || label == url {
                None
            } else {
                Some(label)
            };
            state
                .services
                .registered_folder_manager
                .add_with_label(url, label_opt);
            crate::presentation::windows::window_state::LayoutController::save_config(state, None);
            Self::populate_sharepoint_root_children(state, hwnd, h_item);
            return;
        }

        // 安全弁: sharepoint_fs が未初期化なら展開を中止する
        if state.services.cloud_fs.sharepoint().is_none() {
            Self::clear_tree_subtree_state(state, h_item);
            if let Some(tv) = &state.ui.tree_view_state.view {
                tv.delete_children(h_item);
            }
            return;
        }

        // 挿入するアイテムを事前に収集する: (label, vpath, has_dummy_child)
        // ノードはサイト/ライブラリ単位で重複排除し、パスをライブラリルートに正規化する。
        let mut items: Vec<(String, VirtualPath, bool)> = Vec::new();

        for folder in &folders {
            let Some((site_url, library, _)) =
                VirtualPath::parse_sharepoint_url_parts(&folder.path)
            else {
                continue;
            };
            if site_url.contains('/') {
                // 通常サイト: 1サイト1ノード
                let site_vpath = VirtualPath::Physical(PathBuf::from(format!(
                    "{}{}",
                    SHAREPOINT_SITE_PREFIX, site_url
                )));
                if items.iter().any(|(_, p, _)| p == &site_vpath) {
                    continue;
                }
                let display_name = folder
                    .label
                    .clone()
                    .unwrap_or_else(|| site_display_name(&site_url).to_string());
                items.push((display_name, site_vpath, true));
            } else {
                // デフォルトサイト: ライブラリルートURLで重複排除して SP 直下に配置
                let library_root_url = VirtualPath::build_sharepoint_url(&site_url, &library, "");
                let library_root_vpath = VirtualPath::from_string(&library_root_url);
                if items.iter().any(|(_, p, _)| p == &library_root_vpath) {
                    continue;
                }
                let label = folder.label.clone().unwrap_or_else(|| library.clone());
                items.push((label, library_root_vpath, true));
            }
        }

        let folder_icon =
            crate::presentation::icon_helper::get_file_icon_index_virtual(&FileType::Directory, "");
        Self::clear_tree_subtree_state(state, h_item);
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.delete_children(h_item);
            for (label, vpath, has_dummy_child) in items {
                let h_child = tv.insert_item(&label, Some(h_item), 0, folder_icon);
                if has_dummy_child {
                    tv.insert_item("", Some(h_child), 0, -1);
                }
                state.ui.tree_view_state.item_map.insert(h_child, vpath);
            }
        }
    }

    /// SharePoint サイトノード（sharepoint-site://）の子ライブラリを同期的に挿入する。
    fn populate_sharepoint_site_children(state: &mut WindowState, h_item: isize, site_url: &str) {
        let has_dummy = if let Some(tv) = &state.ui.tree_view_state.view {
            let h_child = tv.get_child(h_item);
            if h_child == 0 {
                return;
            }
            tv.get_item_text(h_child).is_empty()
        } else {
            return;
        };
        if !has_dummy {
            return;
        }

        let folders: Vec<_> = state
            .services
            .registered_folder_manager
            .get()
            .into_iter()
            .filter(|f| {
                matches!(
                    VirtualPath::from_string(&f.path),
                    VirtualPath::SharePoint { .. }
                )
            })
            .filter(|f| {
                VirtualPath::parse_sharepoint_url_parts(&f.path)
                    .map(|(su, _, _)| su == site_url)
                    .unwrap_or(false)
            })
            .collect();

        // ライブラリルートURLで重複排除: (label, vpath) を事前収集
        let mut items: Vec<(String, VirtualPath)> = Vec::new();
        for folder in &folders {
            let Some((_, library, _)) = VirtualPath::parse_sharepoint_url_parts(&folder.path)
            else {
                continue;
            };
            let library_root_url = VirtualPath::build_sharepoint_url(site_url, &library, "");
            let library_root_vpath = VirtualPath::from_string(&library_root_url);
            if items.iter().any(|(_, p)| p == &library_root_vpath) {
                continue;
            }
            let label = folder.label.clone().unwrap_or_else(|| library.clone());
            items.push((label, library_root_vpath));
        }

        let folder_icon =
            crate::presentation::icon_helper::get_file_icon_index_virtual(&FileType::Directory, "");
        Self::clear_tree_subtree_state(state, h_item);
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.delete_children(h_item);
            for (label, vpath) in items {
                let h_child = tv.insert_item(&label, Some(h_item), 0, folder_icon);
                tv.insert_item("", Some(h_child), 0, -1);
                state.ui.tree_view_state.item_map.insert(h_child, vpath);
            }
        }
    }

    /// SharePoint 親ノードが展開済みの場合に新しいサイト/ライブラリノードを追加する。
    /// 未展開の場合は何もしない（次回展開時に populate_sharepoint_root_children が読み込む）。
    pub fn add_sharepoint_site_to_tree(state: &mut WindowState, url: &str) {
        let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
        let Some(h_sp) = Self::find_tree_item_by_virtual_path(state, &sp_root) else {
            return;
        };

        // SP ルートが未展開（ダミー子あり）なら何もしない
        let sp_has_dummy = if let Some(tv) = &state.ui.tree_view_state.view {
            let h_child = tv.get_child(h_sp);
            h_child != 0 && tv.get_item_text(h_child).is_empty()
        } else {
            return;
        };
        if sp_has_dummy {
            return;
        }

        let Some((site_url, library, _)) = VirtualPath::parse_sharepoint_url_parts(url) else {
            return;
        };

        // ライブラリルートURLに正規化（サブフォルダ登録時もライブラリ単位で重複排除）
        let library_root_url = VirtualPath::build_sharepoint_url(&site_url, &library, "");
        let library_root_vpath = VirtualPath::from_string(&library_root_url);

        let folder_icon =
            crate::presentation::icon_helper::get_file_icon_index_virtual(&FileType::Directory, "");
        if !site_url.contains('/') {
            // デフォルトサイト: SP 直下にライブラリルートを追加
            if Self::find_tree_item_by_virtual_path(state, &library_root_vpath).is_some() {
                return;
            }
            if let Some(tv) = &state.ui.tree_view_state.view {
                let h_new = tv.insert_item(&library, Some(h_sp), 0, folder_icon);
                tv.insert_item("", Some(h_new), 0, -1);
                state
                    .ui
                    .tree_view_state
                    .item_map
                    .insert(h_new, library_root_vpath);
            }
        } else {
            // 通常サイト
            let site_vpath = VirtualPath::Physical(PathBuf::from(format!(
                "{}{}",
                SHAREPOINT_SITE_PREFIX, site_url
            )));
            if let Some(h_site) = Self::find_tree_item_by_virtual_path(state, &site_vpath) {
                // サイトノードが存在: 展開済みならライブラリを追加、未展開なら何もしない
                let site_has_dummy = if let Some(tv) = &state.ui.tree_view_state.view {
                    let h_child = tv.get_child(h_site);
                    h_child != 0 && tv.get_item_text(h_child).is_empty()
                } else {
                    return;
                };
                if site_has_dummy {
                    return;
                }
                if Self::find_tree_item_by_virtual_path(state, &library_root_vpath).is_some() {
                    return;
                }
                if let Some(tv) = &state.ui.tree_view_state.view {
                    let h_new = tv.insert_item(&library, Some(h_site), 0, folder_icon);
                    tv.insert_item("", Some(h_new), 0, -1);
                    state
                        .ui
                        .tree_view_state
                        .item_map
                        .insert(h_new, library_root_vpath);
                }
            } else {
                // サイトノードが未存在: SP 直下に新規サイトノードを追加
                let display_name = state
                    .services
                    .registered_folder_manager
                    .get()
                    .into_iter()
                    .find(|f| {
                        VirtualPath::parse_sharepoint_url_parts(&f.path)
                            .map(|(su, _, _)| su == site_url)
                            .unwrap_or(false)
                    })
                    .and_then(|f| f.label.clone())
                    .unwrap_or_else(|| site_display_name(&site_url).to_string());
                if let Some(tv) = &state.ui.tree_view_state.view {
                    let h_site = tv.insert_item(&display_name, Some(h_sp), 0, folder_icon);
                    tv.insert_item("", Some(h_site), 0, -1);
                    state.ui.tree_view_state.item_map.insert(h_site, site_vpath);
                }
            }
        }
    }

    /// OneDrive 親ノードの子要素を挿入する。
    /// Personal / Business ノードを常時表示する。未ログイン時はプレースホルダーパスを使う。
    ///
    /// 認証ラベルや Business の実 URL 取得 (OAuth API) を含むため、`fs.list_directory` ではなく
    /// `request_tree_expansion_custom` 経由でカスタムプロデューサとして実行する。
    pub fn populate_onedrive_root_children(state: &mut WindowState, _hwnd: HWND, h_item: isize) {
        let has_dummy = if let Some(tv) = &state.ui.tree_view_state.view {
            let h_child = tv.get_child(h_item);
            if h_child == 0 {
                return;
            }
            tv.get_item_text(h_child).is_empty()
        } else {
            return;
        };
        if !has_dummy {
            return;
        }

        let personal_auth = state.services.onedrive_personal_auth_service.clone();
        let business_auth = state.services.onedrive_business_auth_service.clone();

        let producer: TreeExpansionProducer = Box::new(move |_token| {
            let mut items: Vec<FileItem> = Vec::new();

            // Personal: 認証済みなら実ユーザー名ラベル + 実 URL、未ログインならプレースホルダー
            let (personal_label, personal_path) = if let Some(auth) = personal_auth
                && auth.is_authenticated().unwrap_or(false)
            {
                let display = auth
                    .get_user_display()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "OneDrive".to_string());
                (
                    format!("{} - Personal", display),
                    "https://onedrive.live.com".to_string(),
                )
            } else {
                (
                    crate::fl!("tree-onedrive-personal"),
                    ONEDRIVE_PERSONAL_PATH.to_string(),
                )
            };
            items.push(FileItem::new(
                personal_label,
                PathBuf::from(personal_path),
                FileType::Directory,
                0,
                None,
                0,
            ));

            // Business: 認証済みなら実 URL を API 取得、未ログインならプレースホルダー
            let (business_label, business_path) = if let Some(auth) = business_auth
                && auth.is_authenticated().unwrap_or(false)
            {
                let od_fs = OneDriveFileSystem::new(auth.clone(), OneDriveType::Business);
                if let Ok(Ok(web_url)) = block_on_async(od_fs.get_drive_root_url()) {
                    let display = auth
                        .get_user_display()
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| "OneDrive".to_string());
                    let suffix = auth
                        .get_organization_display()
                        .unwrap_or_else(|_| "Business".to_string());
                    (format!("{} - {}", display, suffix), web_url)
                } else {
                    (
                        crate::fl!("tree-onedrive-business"),
                        ONEDRIVE_BUSINESS_PATH.to_string(),
                    )
                }
            } else {
                (
                    crate::fl!("tree-onedrive-business"),
                    ONEDRIVE_BUSINESS_PATH.to_string(),
                )
            };
            items.push(FileItem::new(
                business_label,
                PathBuf::from(business_path),
                FileType::Directory,
                0,
                None,
                0,
            ));

            Ok(items)
        });

        Self::submit_tree_expansion(state, h_item, |jm, h_item| {
            jm.request_tree_expansion_custom(h_item, producer)
        });
    }

    /// OneDrive 親ノードの子ノードをリセットしてダミーを再挿入する。
    /// ログイン成功時に呼び出すことで、再展開時に最新の認証状態が反映される。
    /// SharePoint / OneDrive / Google Drive のルートノードを「折りたたみ状態にリセット」する。
    /// 登録フォルダーの変更後に呼び出すことで、次回展開時に最新リストが読み込まれる。
    pub fn refresh_cloud_roots(state: &mut WindowState) {
        // SharePoint root
        let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
        if let Some(h_sp) = Self::find_tree_item_by_virtual_path(state, &sp_root) {
            Self::clear_tree_subtree_state(state, h_sp);
        }
        let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
        if let Some(h_sp) = Self::find_tree_item_by_virtual_path(state, &sp_root)
            && let Some(tv) = &state.ui.tree_view_state.view
        {
            state.ui.tree_view_state.ignore_selection_change = true;
            tv.delete_children(h_sp);
            // 展開済みノードを明示的に折りたたんでからダミー挿入（expanded状態で空行が残るのを防ぐ）
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    tv.get_handle(),
                    windows::Win32::UI::Controls::TVM_EXPAND,
                    Some(windows::Win32::Foundation::WPARAM(
                        windows::Win32::UI::Controls::TVE_COLLAPSE.0 as usize,
                    )),
                    Some(windows::Win32::Foundation::LPARAM(h_sp)),
                );
            }
            tv.insert_item("", Some(h_sp), 0, -1);
            state.ui.tree_view_state.ignore_selection_change = false;
        }
        // OneDrive root (既存メソッドを再利用)
        Self::refresh_onedrive_root_children(state);
        // Google Drive root
        let gd_root = VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        };
        if let Some(h_gd) = Self::find_tree_item_by_virtual_path(state, &gd_root) {
            Self::clear_tree_subtree_state(state, h_gd);
        }
        let gd_root = VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        };
        if let Some(h_gd) = Self::find_tree_item_by_virtual_path(state, &gd_root)
            && let Some(tv) = &state.ui.tree_view_state.view
        {
            state.ui.tree_view_state.ignore_selection_change = true;
            tv.delete_children(h_gd);
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    tv.get_handle(),
                    windows::Win32::UI::Controls::TVM_EXPAND,
                    Some(windows::Win32::Foundation::WPARAM(
                        windows::Win32::UI::Controls::TVE_COLLAPSE.0 as usize,
                    )),
                    Some(windows::Win32::Foundation::LPARAM(h_gd)),
                );
            }
            tv.insert_item("", Some(h_gd), 0, -1);
            state.ui.tree_view_state.ignore_selection_change = false;
        }
    }

    pub fn refresh_onedrive_root_children(state: &mut WindowState) {
        let od_root = VirtualPath::Physical(PathBuf::from(ONEDRIVE_ROOT_PATH));
        let Some(h_od) = Self::find_tree_item_by_virtual_path(state, &od_root) else {
            return;
        };
        Self::clear_tree_subtree_state(state, h_od);
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        // delete_children は1件ずつ削除するため、選択中ノードが削除されると Win32 が
        // 次の兄弟に選択を移して TVN_SELCHANGEDW を発火する。ログインダイアログが
        // 連鎖しないよう、削除中は選択変更を無視する。
        state.ui.tree_view_state.ignore_selection_change = true;
        tv.delete_children(h_od);
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                tv.get_handle(),
                windows::Win32::UI::Controls::TVM_EXPAND,
                Some(windows::Win32::Foundation::WPARAM(
                    windows::Win32::UI::Controls::TVE_COLLAPSE.0 as usize,
                )),
                Some(windows::Win32::Foundation::LPARAM(h_od)),
            );
        }
        tv.insert_item("", Some(h_od), 0, -1);
        state.ui.tree_view_state.ignore_selection_change = false;
    }

    /// ツリービューで選択されているアイテムのパスを取得する
    pub fn get_tree_selected_path(state: &WindowState) -> Option<PathBuf> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let h_item = tv.get_selected_item();
        if h_item == 0 {
            return None;
        }
        state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .map(|vp| vp.to_path_buf())
    }

    /// 選択中ツリーノードの (path, 表示名) を返す。表示名はノードに表示中のテキスト
    /// (`get_item_text`) を使うため、`gdrive://{id}` のようにパスと表示名が一致しない
    /// FS でも実名を保持できる。
    pub fn get_tree_selected_path_with_name(state: &WindowState) -> Option<(PathBuf, String)> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let h_item = tv.get_selected_item();
        if h_item == 0 {
            return None;
        }
        let path = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .map(|vp| vp.to_path_buf())?;
        Some((path, tv.get_item_text(h_item)))
    }
}
