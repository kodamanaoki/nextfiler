use super::WindowState;
use super::tree_view_state::NodeHandle;
use crate::application::job_manager::TreeExpansionProducer;
use crate::domain::FileSystem;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::directory_watcher::FsEvent;
use crate::infrastructure::onedrive_filesystem::{OneDriveFileSystem, OneDriveType};
use crate::presentation::components::specs::TreeViewOperation;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

// SharePoint / OneDrive の疑似ルート・サイト・プレースホルダーパスは疑似 FS
// （#608/#609）を単一の定義元とし、列挙側（FS）と検出側（presentation）で
// ずれないよう re-export する。
pub use crate::infrastructure::onedrive_root_filesystem::{
    ONEDRIVE_BUSINESS_PATH, ONEDRIVE_PERSONAL_PATH, ONEDRIVE_ROOT_PATH,
};
pub use crate::infrastructure::sharepoint_root_filesystem::{
    SHAREPOINT_ROOT_PATH, SHAREPOINT_SITE_PREFIX,
};

fn site_display_name(site_url: &str) -> &str {
    site_url.rsplit('/').next().unwrap_or(site_url)
}

pub struct TreeController;

impl TreeController {
    pub fn find_tree_item_by_virtual_path(
        state: &WindowState,
        vpath: &VirtualPath,
    ) -> Option<NodeHandle> {
        let matches: Vec<NodeHandle> = state
            .ui
            .tree_view_state
            .item_map
            .iter()
            .filter(|(_, p)| *p == vpath)
            .map(|(node, _)| *node)
            .collect();
        if matches.len() <= 1 {
            return matches.first().copied();
        }
        // 同一フォルダーがピン留めセクションと実階層の両方に登録され得る（#657。既定ピンの
        // デスクトップ等はホーム配下とも重複する）。HashMap の走査順に依存すると選択同期が
        // 実行ごとに別ノードへ飛ぶため、次の順で決定化する:
        // 1) 現在選択中のノードが一致するならそれを維持（ピンをクリックした直後の再同期で
        //    選択がピンから実階層へ飛ばない）
        // 2) ピン留めセクション配下でないノード（実階層側）を優先
        // 3) 同格はハンドル最小
        let tv = state.ui.tree_view_state.view.as_ref();
        if let Some(tv) = tv
            && let Some(selected) = tv.selected_node()
            && matches.contains(&selected)
        {
            return Some(selected);
        }
        let pinned_root_vpath = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
        ));
        let pinned_descendants: std::collections::HashSet<NodeHandle> = state
            .ui
            .tree_view_state
            .item_map
            .iter()
            .find(|(_, p)| **p == pinned_root_vpath)
            .map(|(node, _)| *node)
            .zip(tv)
            .map(|(root, tv)| Self::collect_descendant_tree_handles(tv.as_ref(), root))
            .unwrap_or_default()
            .into_iter()
            .collect();
        matches
            .iter()
            .copied()
            .filter(|h| !pinned_descendants.contains(h))
            .min()
            .or_else(|| matches.into_iter().min())
    }

    /// 後方互換: PathBuf を VirtualPath に変換して検索する
    pub fn find_tree_item_by_path(state: &WindowState, path: &Path) -> Option<NodeHandle> {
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

            // ドライブ（物理パスのルート）の親は parent() が「ドライブ」セクション
            // （drives://, #656）を返すため、上の親辿りで自動的に含まれる。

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

            if matches!(current_vpath, VirtualPath::Box { .. }) {
                paths_to_expand.push(VirtualPath::Box {
                    segments: vec![("0".into(), "Box".into())],
                });
            }

            // クラウド配下は「クラウドドライブ」セクション見出し（cloud://, #656）も
            // 展開対象に含める（reverse 後に先頭＝最上位祖先になる）。
            let is_cloud_path = matches!(
                current_vpath,
                VirtualPath::SharePoint { .. }
                    | VirtualPath::OneDrive { .. }
                    | VirtualPath::GoogleDrive { .. }
                    | VirtualPath::Dropbox { .. }
                    | VirtualPath::Box { .. }
            ) || matches!(&current_vpath, VirtualPath::Physical(p) if {
                let s = p.to_string_lossy();
                s == SHAREPOINT_ROOT_PATH
                    || s.starts_with(SHAREPOINT_SITE_PREFIX)
                    || s == ONEDRIVE_ROOT_PATH
            });
            if is_cloud_path {
                paths_to_expand.push(VirtualPath::Physical(PathBuf::from("cloud://")));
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

                    // 非同期読み込み中のため、子はまだ挿入されていない。
                    // 読み込み完了後に handle_tree_children_loaded 経由でリトライされる。
                    match Self::find_tree_item_by_virtual_path(state, path) {
                        Some(h) => h,
                        None => continue,
                    }
                };
                // 祖先ノードは展開して対象を可視化するが、**対象（カレント）ノード自身は展開しない**。
                // - 矢印カーソルでの移動先フォルダーを勝手に展開しない（実機指摘 #11）。
                // - 起動時カレント C:\ が「▼ 展開済み表示なのに子が無い」不整合にならない（#9）。
                // 対象ノードの子は、ユーザーが ▶ クリック/→ キーで明示展開したときに populate される。
                if path != &current_vpath
                    && let Some(tv) = &state.ui.tree_view_state.view
                {
                    tv.expand_node(h_item);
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
                tv.select_node(h_item);
            }

            state.ui.tree_view_state.ignore_selection_change = false;

            // 非同期読み込みが起動された場合は、完了後にこの関数が再呼び出しされるよう記録する
            if async_load_triggered {
                state.ui.tree_view_state.pending_selection_path = Some(current_vpath);
            }
        }

        // ツリーのローカルディレクトリ監視 (#537) を現在の展開状態へ追従させる。
        Self::reconcile_tree_watchers(state, hwnd);
    }

    /// 「ドライブ」セクション（`drives://`, #656）の子を現在の `list_drives()` へ差分同期する。
    ///
    /// `build_tree_roots` は起動時にドライブを pre-set して当該セクションを loaded 済みにするため、
    /// 以降 `is_node_loaded` ガードで再列挙されず、起動後に接続した USB 等が反映されない（#661）。
    /// デバイス変更通知（`WM_DEVICECHANGE`）を受けてここで差分を取り、取り外されたドライブを除去・
    /// 新規接続ドライブを追加する。展開中の既存ドライブ配下を畳まないよう全置換ではなく差分にする。
    pub fn refresh_drives_section(state: &mut WindowState, hwnd: HWND) {
        let drives_vpath = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
        ));
        let Some(drives_node) = Self::find_tree_item_by_virtual_path(state, &drives_vpath) else {
            return;
        };
        let Ok(drives) = state.services.file_system.list_drives() else {
            return;
        };

        // 現在ツリーに在るドライブ子ノードを (表示名, ハンドル) で収集する。ドライブノードの
        // 表示名は `list_drives()` の返り値そのもの（"C:\\"）なので desired と直接照合できる。
        let existing: Vec<(String, NodeHandle)> = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            tv.node_children(drives_node)
                .into_iter()
                .filter_map(|c| tv.node_text(c).map(|t| (t, c)))
                .collect()
        };
        let desired: std::collections::HashSet<&str> = drives.iter().map(|s| s.as_str()).collect();

        let mut changed = false;

        // 取り外されたドライブを除去する（子孫の bookkeeping / 監視も掃除される）。
        for (name, node) in &existing {
            if !desired.contains(name.as_str()) {
                Self::remove_tree_child(state, drives_node, *node);
                changed = true;
            }
        }

        // 新規接続ドライブを末尾に追加する（既存名はスキップ）。
        let existing_names: std::collections::HashSet<&str> =
            existing.iter().map(|(n, _)| n.as_str()).collect();
        let new_drives: Vec<String> = drives
            .iter()
            .filter(|d| !existing_names.contains(d.as_str()))
            .cloned()
            .collect();
        for d in &new_drives {
            Self::insert_drive_child(state, drives_node, d);
            changed = true;
        }

        // 取り外しで消えた展開サブツリー配下の監視を張り替える。
        if changed {
            Self::reconcile_tree_watchers(state, hwnd);
        }
    }

    /// ドライブ `drive`（"C:\\" 形式）を「ドライブ」セクション直下へ追加する。`build_tree_roots`
    /// のドライブ投入と同じく、ドライブアイコンを同期解決して直接適用する（#661）。
    fn insert_drive_child(state: &mut WindowState, drives_node: NodeHandle, drive: &str) {
        let vpath = VirtualPath::Physical(PathBuf::from(drive));
        let icon =
            crate::presentation::icon_helper::get_file_icon_index(std::path::Path::new(drive));
        let item = FileItem::new(
            drive.to_string(),
            PathBuf::from(drive),
            FileType::Directory,
            0,
            None,
            0,
        );
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        if let Some(node) = tv.append_child(drives_node, item) {
            if icon >= 0 {
                tv.apply_resolved_icon_for_node(node, icon);
            }
            state.ui.tree_view_state.item_map.insert(node, vpath);
        }
    }

    /// 指定された `(fs, path)` で `h_item` の子要素展開ジョブを Concurrent レーンに投入する。
    /// 5 種類のクラウド/ローカル展開パスから共通呼び出しできるよう、has_dummy 確認、
    /// 旧 in-flight ジョブのキャンセル、新ジョブ投入を集約する。
    fn spawn_tree_expansion_job(
        state: &mut WindowState,
        node: NodeHandle,
        fs: Arc<dyn FileSystem>,
        path: PathBuf,
    ) {
        // 既に子をロード済みなら何もしない（ネイティブ TreeView の「ダミー子あり」判定の置換）。
        let needs_load = if let Some(tv) = &state.ui.tree_view_state.view {
            !tv.is_node_loaded(node)
        } else {
            return;
        };
        if !needs_load {
            return;
        }
        Self::submit_tree_expansion(state, node, |jm, node| {
            jm.request_tree_expansion(fs, path, node as isize)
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
    fn submit_tree_expansion<F>(state: &mut WindowState, node: NodeHandle, submit: F)
    where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
            NodeHandle,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        // 折りたたみ→再展開などで来た古いジョブをキャンセルしてから新ジョブを投入する。
        // 旧 JobId の completion は後段で破棄されるため、ここでは `in_flight_expansions`
        // から即時に取り除く必要はないが、submit が失敗した (None) ケースで stale な
        // JobId が残らないように一旦削除する。
        let old_id = state.ui.tree_view_state.in_flight_expansions.remove(&node);
        if let (Some(old_id), Some(jm)) = (old_id, state.services.job_manager.as_ref()) {
            jm.request_cancel(old_id);
        }
        if let Some(jm) = state.services.job_manager.as_ref()
            && let Some(job_id) = submit(jm, node)
        {
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .insert(node, job_id);
        }
    }

    /// 指定されたツリー項目の子要素を Concurrent レーンのジョブとして非同期に読み込む。
    /// 完了後、`WM_APP_TREE_EXPAND_COMPLETE` メッセージで UI スレッドに通知する。
    pub fn populate_tree_children(
        state: &mut WindowState,
        hwnd: HWND,
        h_item: NodeHandle,
        path: &Path,
    ) {
        // SharePoint 親ノードは登録済みサイトを同期的に展開する
        let path_str = path.to_string_lossy();
        // セクション疑似ルート（#656）は対応する疑似 FS で列挙する。ローカル FS へ流すと
        // 列挙エラー → 空 Vec の set_children でプリセット済みの子が全消去される。
        if path_str == crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH {
            let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(
                crate::infrastructure::drives_root_filesystem::DrivesRootFileSystem::new(
                    state.services.file_system.clone(),
                ),
            );
            Self::spawn_tree_expansion_job(state, h_item, fs, path.to_path_buf());
            return;
        }
        if path_str == crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH {
            let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(
                crate::infrastructure::cloud_root_filesystem::CloudRootFileSystem::new(
                    state.services.cloud_fs.config_store(),
                ),
            );
            Self::spawn_tree_expansion_job(state, h_item, fs, path.to_path_buf());
            return;
        }
        if path_str == crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH {
            let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(
                crate::infrastructure::pinned_root_filesystem::PinnedRootFileSystem::new(
                    state.services.cloud_fs.pinned_folder_manager(),
                ),
            );
            Self::spawn_tree_expansion_job(state, h_item, fs, path.to_path_buf());
            return;
        }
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
        // Box: item_map から VirtualPath::Box を取得してリスト
        let box_fs_path = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .and_then(|vp| {
                if matches!(vp, VirtualPath::Box { .. }) {
                    Some(vp.to_fs_path())
                } else {
                    None
                }
            });
        if let Some(fs_path) = box_fs_path {
            if state.services.cloud_fs.box_storage().is_none() {
                let confirmed =
                    crate::presentation::dialogs::dialog_helper::DialogHelper::show_login_confirm(
                        hwnd, "Box",
                    );
                if confirmed && let Some(auth) = state.services.box_auth_service.clone() {
                    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                    use crate::presentation::constants::msg::*;
                    use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                    AuthenticationOrchestrator::run_login(
                        hwnd.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "Box",
                        WM_APP + WM_APP_OFFSET_BOX_LOGIN_SUCCESS,
                        WM_APP + WM_APP_OFFSET_BOX_LOGIN_ERROR,
                    );
                }
                return;
            }
            if let Some(fs) = state.services.cloud_fs.box_storage() {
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
        // job_manager の h_item はオペークな isize 値。安定なノードハンドル（usize）へ戻す。
        let h_item: NodeHandle = completion.h_item as NodeHandle;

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

        // Google Drive / Box は ID チェーン方式のため、親 VirtualPath を直接取得して
        // 子セグメントに表示名を引き継ぐ（子 FileItem の path は id しか持たないため）。
        let parent_cloud_vpath: Option<VirtualPath> = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .and_then(|vp| {
                if matches!(
                    vp,
                    VirtualPath::GoogleDrive { .. } | VirtualPath::Box { .. }
                ) {
                    Some(vp.clone())
                } else {
                    None
                }
            });

        // 旧子孫の bookkeeping 残骸を、モデルの子を差し替える前にクリーンアップする (#477 指摘 5)。
        Self::clear_tree_subtree_state(state, h_item);

        // 挿入する子 FileItem 群（"." / ".." を除外）。仮アイコンはモデルが file_type から
        // 自動付与し、可視範囲ロール解決ジョブ (#477) が後で実アイコンへ差し替える。
        let children: Vec<FileItem> = dirs
            .into_iter()
            .filter(|d| d.name != "." && d.name != "..")
            .collect();

        // 子の VirtualPath を入力順で事前計算する（set_children は入力順ハンドルを返すためジップ可）。
        // Google Drive / Box は親 segments に file_id と表示名を足した VirtualPath を登録する。
        let child_vpaths: Vec<VirtualPath> = children
            .iter()
            .map(|dir| {
                let path_cow = dir.path.to_string_lossy();
                match parent_cloud_vpath {
                    Some(ref parent_vpath @ VirtualPath::GoogleDrive { .. }) => {
                        let file_id = path_cow.strip_prefix("gdrive://").unwrap_or(&path_cow);
                        parent_vpath
                            .google_drive_child(file_id, &dir.name)
                            .unwrap_or_else(|| VirtualPath::from_string(&path_cow))
                    }
                    Some(ref parent_vpath @ VirtualPath::Box { .. }) => {
                        let file_id = path_cow.strip_prefix("box://").unwrap_or(&path_cow);
                        parent_vpath
                            .box_child(file_id, &dir.name)
                            .unwrap_or_else(|| VirtualPath::from_string(&path_cow))
                    }
                    _ => VirtualPath::from_string(&path_cow),
                }
            })
            .collect();

        // モデルへ子を取り付け、入力順のノードハンドル列を得る（旧子は置換される）。
        let handles = if let Some(tv) = &state.ui.tree_view_state.view {
            tv.set_children(h_item, children)
        } else {
            return;
        };
        for (node, vpath) in handles.into_iter().zip(child_vpaths) {
            state.ui.tree_view_state.item_map.insert(node, vpath);
        }

        // 新規挿入された子ノード群のアイコンを Concurrent レーンで非同期解決する。
        // 解決結果は `WM_APP_ROLE_RESOLVED` 経由で `apply_resolved_icon_to_tree` に届き、
        // HTREEITEM 経由でアイコンを差し替える（#477）。
        Self::submit_role_resolves_for_children(state, h_item);

        // 新たに展開されたローカルノードに監視を張る (#537)。
        Self::reconcile_tree_watchers(state, hwnd);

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
    fn submit_role_resolves_for_children(state: &mut WindowState, h_parent: NodeHandle) {
        // 親直下の子のうち「現在可視」のものだけを対象として `submit_role_resolves_for`
        // に流す。スクロール後に新たに可視になった子は `submit_role_resolves_for_visible_tree_nodes`
        // で追加投入される (#477 PR レビュー指摘 1/3)。
        let targets = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            let visible: std::collections::HashSet<NodeHandle> =
                tv.visible_nodes().into_iter().collect();
            tv.node_children(h_parent)
                .into_iter()
                .filter(|c| visible.contains(c))
                .collect::<Vec<_>>()
        };
        Self::submit_role_resolves_for(state, &targets);
    }

    /// `handles` の各 HTREEITEM について、未解決/未投入のものだけロール解決ジョブを投入する。
    /// 既に解決済み・投入済みのものは bookkeeping を見てスキップする。
    fn submit_role_resolves_for(state: &mut WindowState, handles: &[NodeHandle]) {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        let resolver = state.services.role_resolver.clone();
        for &node in handles {
            if state
                .ui
                .tree_view_state
                .resolved_role_handles
                .contains(&node)
                || state
                    .ui
                    .tree_view_state
                    .in_flight_role_jobs
                    .contains_key(&node)
            {
                continue;
            }
            let Some(vpath) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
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
                index: node,
                path,
                file_type: FileType::Directory,
                name: tv.node_text(node).unwrap_or_default(),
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
                .insert(node, job_id);
        }
    }

    /// `WM_APP_TV_VIEWPORT_CHANGED`（TreeView のスクロール/ホイール）受信時に呼ばれる。
    /// 現在の可視 HTREEITEM 集合に対して、未解決ノードのロール解決ジョブを追加投入し、
    /// 範囲外の in-flight をキャンセルする。
    pub fn submit_role_resolves_for_visible_tree_nodes(state: &mut WindowState) {
        let visible: Vec<NodeHandle> = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            tv.visible_nodes()
        };
        let visible_set: std::collections::HashSet<NodeHandle> = visible.iter().copied().collect();

        // 範囲外になった in-flight をキャンセル。
        if let Some(jm) = state.services.job_manager.as_ref() {
            let to_cancel: Vec<(NodeHandle, crate::application::job_manager::JobId)> = state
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

    /// `h_parent` の子孫ノードハンドル集合をモデルから再帰的に列挙する（h_parent 自身は含めない）。
    fn collect_descendant_tree_handles(
        tv: &dyn TreeViewOperation,
        h_parent: NodeHandle,
    ) -> Vec<NodeHandle> {
        let mut result = Vec::new();
        let mut stack = vec![h_parent];
        while let Some(parent) = stack.pop() {
            for child in tv.node_children(parent) {
                result.push(child);
                stack.push(child);
            }
        }
        result
    }

    /// 子を差し替える（`set_children` / `reset_node_children`）前に必ず呼ぶ。`h_parent` の子孫
    /// として登録されているノードを `item_map` / `resolved_role_handles` / `in_flight_role_jobs`
    /// から漏れなく除去し、in-flight ジョブはキャンセルする。古い「解決済み」フラグが新規ノードへ
    /// 持ち越されないようにする (#477 PR レビュー指摘 5)。
    pub fn clear_tree_subtree_state(state: &mut WindowState, h_parent: NodeHandle) {
        let descendants = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            Self::collect_descendant_tree_handles(tv.as_ref(), h_parent)
        };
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
        let valid: std::collections::HashSet<NodeHandle> =
            state.ui.tree_view_state.item_map.keys().copied().collect();
        state
            .ui
            .tree_view_state
            .resolved_role_handles
            .retain(|h| valid.contains(h));
        if let Some(jm) = state.services.job_manager.as_ref() {
            let to_drop: Vec<(NodeHandle, crate::application::job_manager::JobId)> = state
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
        // ロール解決の `RoleItem.index` にはノードハンドル（usize）をそのまま載せている。
        let node: NodeHandle = index;
        // in-flight から外し、resolved 集合に追加（item_map に既に存在しない場合は無視）。
        state.ui.tree_view_state.in_flight_role_jobs.remove(&node);
        if !state.ui.tree_view_state.item_map.contains_key(&node) {
            return;
        }
        state.ui.tree_view_state.resolved_role_handles.insert(node);

        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.apply_resolved_icon_for_node(node, icon);
        }
    }

    pub fn refresh_tree_path(state: &mut WindowState, path: &Path) {
        let vpath = VirtualPath::from_string(&path.to_string_lossy());
        let Some(h_item) = Self::find_tree_item_by_virtual_path(state, &vpath) else {
            return;
        };
        // モデルの子を差し替える前に bookkeeping を漏れなく除去する (#477 レビュー指摘 5)。
        Self::clear_tree_subtree_state(state, h_item);

        // path の子孫エントリを item_map から削除（自身は残す）。
        // セパレータ付きプレフィックスで比較してコンポーネント境界を保つ。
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

        // 子を同期取得して差し替える。仮アイコンはモデルが file_type から付与し、
        // 可視範囲ロール解決ジョブ (#477) が後で実アイコンへ差し替える。
        let fs = if VirtualPath::is_shell_parsing_name(&path.to_string_lossy()) {
            state.services.shell_fs.clone()
        } else {
            state.services.file_system.clone()
        };
        let children: Vec<FileItem> =
            if let Ok(items) = crate::domain::file_system::collect_directory(fs.as_ref(), path) {
                let mut dirs: Vec<_> = items
                    .into_iter()
                    .filter(|i| i.file_type.is_dir() && i.name != "." && i.name != "..")
                    .collect();
                dirs.sort_by(|a, b| a.name.cmp(&b.name));
                dirs
            } else {
                Vec::new()
            };
        let child_vpaths: Vec<VirtualPath> = children
            .iter()
            .map(|dir| VirtualPath::from_string(&dir.path.to_string_lossy()))
            .collect();
        if let Some(tv) = &state.ui.tree_view_state.view {
            let handles = tv.set_children(h_item, children);
            for (node, vp) in handles.into_iter().zip(child_vpaths) {
                state.ui.tree_view_state.item_map.insert(node, vp);
            }
            tv.expand_node(h_item);
        }
        // 新規挿入された子ノードのアイコンを非同期解決する。
        // (古い子孫の bookkeeping は set_children 前の `clear_tree_subtree_state` で除去済み。)
        if let Some(h_parent) = Self::find_tree_item_by_virtual_path(state, &vpath) {
            Self::submit_role_resolves_for_children(state, h_parent);
        }
    }

    /// ツリーのローカルディレクトリ監視 (#537) を現在の展開状態へ追従させる。
    ///
    /// 望ましい監視対象 = 「現在展開中のローカルディレクトリノード」のパス集合。各ノードを
    /// 非再帰（`bWatchSubtree=FALSE`）で監視し、その直下の作成/削除/リネームを検知する。
    /// 不要になった監視（折りたたみ・別ルート移動）は `Drop` で停止し、新たに展開された
    /// ノードには監視を張る。`sync_tree_with_current_path`（URL 追従）と展開完了から呼ぶ。
    pub fn reconcile_tree_watchers(state: &mut WindowState, window: HWND) {
        // 望ましい監視対象パスを収集する。ビュー無しなら全停止。
        let desired: std::collections::HashSet<PathBuf> = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                state.ui.tree_watch.watchers.clear();
                return;
            };
            state
                .ui
                .tree_view_state
                .item_map
                .iter()
                .filter(|(node, vpath)| {
                    // 「可視ツリー上に存在し（全祖先が展開済み）かつ展開中」の実ローカル
                    // ディレクトリのみ。親を折りたたむとモデルは子孫の expanded フラグを保持した
                    // まま不可視化するため、is_node_expanded だけでは折りたたんだサブツリー配下の
                    // 監視が残る。is_node_visible で可視ツリー上に限定して不要監視を停止する。
                    // 疑似 Physical パス（sharepoint-root:// 等）は is_absolute=false で除外。
                    matches!(vpath, VirtualPath::Physical(p) if p.is_absolute())
                        && tv.is_node_visible(**node)
                        && tv.is_node_expanded(**node)
                })
                .filter_map(|(_, vpath)| vpath.as_physical_path().cloned())
                .collect()
        };

        // 不要になった監視を停止（Drop でスレッド終了）。
        state
            .ui
            .tree_watch
            .watchers
            .retain(|path, _| desired.contains(path));

        // 新規に必要な監視を張る（非再帰・watcher ごとの専用 events 列、生成失敗は監視なしへ
        // フォールバック）。各 watcher の監視ルート = 親ディレクトリパスなので、events が運ぶ
        // 基底名はその直下の子の名前に直接対応する (#549)。
        let msg = windows::Win32::UI::WindowsAndMessaging::WM_APP
            + crate::presentation::constants::msg::WM_APP_OFFSET_TREE_FS_CHANGED;
        for path in desired {
            if state.ui.tree_watch.watchers.contains_key(&path) {
                continue;
            }
            let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            match crate::infrastructure::directory_watcher::DirectoryWatcher::new(
                &path,
                window,
                msg,
                0,
                Some(events.clone()),
            ) {
                Ok(watcher) => {
                    state.ui.tree_watch.watchers.insert(
                        path,
                        crate::presentation::windows::window_state::state::TreeNodeWatcher {
                            watcher,
                            events,
                        },
                    );
                }
                Err(e) => {
                    log::warn!("Failed to watch tree node {:?}: {}", path, e);
                }
            }
        }
    }

    /// ツリー監視 (#537 / #549) の変更通知を処理する。各 watcher が蓄積した正規化済み
    /// [`FsEvent`] 列を親ディレクトリ（= watcher の map キー）ごとにドレインし、該当ノードの
    /// 子へ**種別ごとに差分適用**する（子の全 re-list を避ける）。
    ///
    /// 浅いパスから処理し、フォールバック（Overflow / stat 失敗 / ロード済みサブツリーのリネーム）
    /// で `refresh_tree_path` が走った祖先の配下はスキップする（祖先の再取得が子孫を内包し畳み直す
    /// ため）。差分適用後は展開状態・選択・解決済みアイコンが保たれる。
    pub fn handle_tree_fs_change(state: &mut WindowState, hwnd: HWND) {
        // 各 watcher が蓄積したイベントを親ディレクトリ（map のキー）ごとにドレインする。
        let mut batches: Vec<(PathBuf, Vec<FsEvent>)> = state
            .ui
            .tree_watch
            .watchers
            .iter()
            .filter_map(|(path, w)| {
                let evs = w.events.lock().ok().map(|mut g| std::mem::take(&mut *g))?;
                (!evs.is_empty()).then(|| (path.clone(), evs))
            })
            .collect();
        if batches.is_empty() {
            return;
        }
        // 浅い順（コンポーネント数の昇順）に処理して祖先を先に扱う。
        batches.sort_by_key(|(p, _)| p.components().count());

        // 適用前の選択ノードの VirtualPath を控える。削除やフォールバック refresh で選択ハンドルが
        // 破棄されると、可視 index 保持の選択が無関係なノードへずれるため、適用中の選択変化は無視し、
        // 適用後に vpath で復元する。
        let selected_vpath = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .and_then(|tv| tv.selected_node())
            .and_then(|n| state.ui.tree_view_state.item_map.get(&n).cloned());

        let prev_ignore = state.ui.tree_view_state.ignore_selection_change;
        state.ui.tree_view_state.ignore_selection_change = true;

        let mut applied_any = false;
        let mut refreshed: Vec<PathBuf> = Vec::new();
        for (dir, events) in batches {
            // フォールバック refresh 済みの祖先配下は省く（祖先の refresh が畳み直して内包するため）。
            if refreshed.iter().any(|a| dir.starts_with(a)) {
                continue;
            }
            applied_any |= Self::apply_tree_fs_events_for_dir(state, &dir, events, &mut refreshed);
        }

        state.ui.tree_view_state.ignore_selection_change = prev_ignore;

        if applied_any {
            // 削除/リネームで不要になった監視（折りたたみ・消失ノード配下）を張り替える。
            Self::reconcile_tree_watchers(state, hwnd);
            // 選択を復元する。選択ノードが健在なら選択だけ戻す。フォールバック refresh で選択ノードが
            // 畳まれて消えた場合のみ sync で現在地へ再展開・再選択する。
            if let Some(vp) = &selected_vpath {
                match Self::find_tree_item_by_virtual_path(state, vp) {
                    Some(h) => {
                        if let Some(tv) = &state.ui.tree_view_state.view {
                            tv.select_node(h);
                        }
                    }
                    None => Self::sync_tree_with_current_path(state, hwnd),
                }
            }
        }
    }

    /// 親ディレクトリ `dir` の [`FsEvent`] 列を、その親ノードの子へ種別ごとに差分適用する (#549)。
    /// 何か変更したら `true`。差分適用不能なケース（Overflow / stat 失敗 / ロード済みサブツリーの
    /// リネーム）は `refresh_tree_path` で当該親を全再取得し `refreshed` へ記録して `true` を返す。
    ///
    /// 親ノードが「展開中・ロード済み」でなければ何もしない（子が不可視で更新不要。再展開時に
    /// populate される）。監視対象は reconcile で Physical 絶対パスのみに限定済みのためローカル
    /// `file_system` で stat する。
    fn apply_tree_fs_events_for_dir(
        state: &mut WindowState,
        dir: &Path,
        events: Vec<FsEvent>,
        refreshed: &mut Vec<PathBuf>,
    ) -> bool {
        let dir_vpath = VirtualPath::from_string(&dir.to_string_lossy());
        let Some(parent) = Self::find_tree_item_by_virtual_path(state, &dir_vpath) else {
            return false;
        };
        let ready = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.is_node_expanded(parent) && tv.is_node_loaded(parent));
        if !ready {
            return false;
        }

        let fs = state.services.file_system.clone();
        let mut changed = false;
        let mut inserted = false;
        for ev in events {
            match ev {
                // ツリーは名前/アイコンのみ表示。既存エントリの mtime/サイズ/属性変更は無関係。
                FsEvent::Modified(_) => {}
                // バッファ溢れ: 情報欠落のため当該親を全再取得へフォールバック。
                FsEvent::Overflow => {
                    Self::refresh_tree_path(state, dir);
                    refreshed.push(dir.to_path_buf());
                    return true;
                }
                FsEvent::Added(name) => match fs.get_item(&dir.join(&name)) {
                    Ok(item) if item.file_type.is_dir() => {
                        if Self::find_tree_child_by_name(state, parent, &name).is_none() {
                            Self::insert_tree_child(state, parent, item);
                            changed = true;
                            inserted = true;
                        }
                    }
                    // ファイルはツリー非表示。
                    Ok(_) => {}
                    // stat 失敗（直後に削除/移動された等）→ 全再取得へフォールバック。
                    Err(_) => {
                        Self::refresh_tree_path(state, dir);
                        refreshed.push(dir.to_path_buf());
                        return true;
                    }
                },
                FsEvent::Removed(name) => {
                    if let Some(child) = Self::find_tree_child_by_name(state, parent, &name) {
                        Self::remove_tree_child(state, parent, child);
                        changed = true;
                    }
                    // ツリーに無い（元々ファイル）なら無視。
                }
                FsEvent::Renamed { old_name, new_name } => {
                    match Self::find_tree_child_by_name(state, parent, &old_name) {
                        Some(child) => {
                            // 配下にロード済みサブツリーがあると子孫のパスが stale 化するため、
                            // 当該親を全再取得へフォールバックする（深い展開は畳まれるが正しい）。
                            let loaded = state
                                .ui
                                .tree_view_state
                                .view
                                .as_ref()
                                .is_some_and(|tv| tv.is_node_loaded(child));
                            if loaded {
                                Self::refresh_tree_path(state, dir);
                                refreshed.push(dir.to_path_buf());
                                return true;
                            }
                            match fs.get_item(&dir.join(&new_name)) {
                                Ok(item) if item.file_type.is_dir() => {
                                    Self::update_tree_child(state, parent, child, item);
                                    changed = true;
                                }
                                // ディレクトリでなくなった/消えた → 旧ノードをツリーから外す。
                                Ok(_) => {
                                    Self::remove_tree_child(state, parent, child);
                                    changed = true;
                                }
                                Err(_) => {
                                    Self::refresh_tree_path(state, dir);
                                    refreshed.push(dir.to_path_buf());
                                    return true;
                                }
                            }
                        }
                        // 旧名がツリーに無い（元々ファイル/未表示）→ 新名がディレクトリなら追加。
                        None => {
                            if let Ok(item) = fs.get_item(&dir.join(&new_name))
                                && item.file_type.is_dir()
                                && Self::find_tree_child_by_name(state, parent, &new_name).is_none()
                            {
                                Self::insert_tree_child(state, parent, item);
                                changed = true;
                                inserted = true;
                            }
                        }
                    }
                }
            }
        }
        // 新規挿入があれば、可視になった子のアイコンを非同期ロール解決する
        //（既に解決済み/投入済みは安定キーでスキップされる）。
        if inserted {
            Self::submit_role_resolves_for_children(state, parent);
        }
        changed
    }

    /// `parent` の直下にある、表示名 `name` の子ノードハンドルを返す（ツリー差分の名前照合用 #549）。
    fn find_tree_child_by_name(
        state: &WindowState,
        parent: NodeHandle,
        name: &str,
    ) -> Option<NodeHandle> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        tv.node_children(parent)
            .into_iter()
            .find(|&c| tv.node_text(c).as_deref() == Some(name))
    }

    /// ローカルディレクトリ `item` を `parent` の子へ差分挿入し、node→VirtualPath を登録する (#549)。
    fn insert_tree_child(state: &mut WindowState, parent: NodeHandle, item: FileItem) {
        let vpath = VirtualPath::from_string(&item.path.to_string_lossy());
        let node = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            tv.append_child(parent, item)
        };
        if let Some(node) = node {
            state.ui.tree_view_state.item_map.insert(node, vpath);
        }
    }

    /// `parent` の子 `child` をツリーから差分除去し、子孫を含む bookkeeping を掃除する (#549)。
    fn remove_tree_child(state: &mut WindowState, parent: NodeHandle, child: NodeHandle) {
        // 子孫の item_map / 解決済み / in-flight ジョブを先に掃除する。
        Self::clear_tree_subtree_state(state, child);
        // 子自身の bookkeeping を掃除する。
        state.ui.tree_view_state.item_map.remove(&child);
        state
            .ui
            .tree_view_state
            .resolved_role_handles
            .remove(&child);
        if let Some(id) = state.ui.tree_view_state.in_flight_role_jobs.remove(&child)
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(id);
        }
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.remove_child(parent, child);
        }
    }

    /// `parent` の子 `child` の表示元データを `item`（新名/パス）へ差し替え、node→VirtualPath を
    /// 更新する (#549)。ディレクトリ→ディレクトリのリネームなのでアイコン（フォルダー）は不変で、
    /// 解決済みフラグはそのまま保持する。
    fn update_tree_child(
        state: &mut WindowState,
        parent: NodeHandle,
        child: NodeHandle,
        item: FileItem,
    ) {
        let vpath = VirtualPath::from_string(&item.path.to_string_lossy());
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.update_child(parent, child, item);
        }
        state.ui.tree_view_state.item_map.insert(child, vpath);
    }

    /// クラウドルート等を「未展開・未ロード・子なし」へ戻す（bookkeeping も掃除）。
    /// ネイティブ TreeView の「delete_children ＋ ダミー再挿入」の置換。再展開で再 populate される。
    fn collapse_to_unloaded(state: &mut WindowState, h_item: NodeHandle) {
        Self::clear_tree_subtree_state(state, h_item);
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.reset_node_children(h_item);
        }
    }

    /// クラウドコンテナ（SharePoint サイト/ライブラリ等）の子ノードを、表示名と VirtualPath が
    /// 乖離する形でモデルへ取り付ける。各ノードは固定フォルダーアイコンを使い、非同期ロール解決の
    /// 対象から外す（`resolved_role_handles` へ登録）。`(label, vpath)` 列を順に取り付ける。
    fn attach_cloud_children(
        state: &mut WindowState,
        h_item: NodeHandle,
        items: Vec<(String, VirtualPath)>,
        folder_icon: i32,
    ) {
        let children: Vec<FileItem> = items
            .iter()
            .map(|(label, vpath)| {
                FileItem::new(
                    label.clone(),
                    vpath.to_path_buf(),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let vpaths: Vec<VirtualPath> = items.into_iter().map(|(_, vp)| vp).collect();
        if let Some(tv) = &state.ui.tree_view_state.view {
            let handles = tv.set_children(h_item, children);
            for (node, vp) in handles.into_iter().zip(vpaths) {
                tv.apply_resolved_icon_for_node(node, folder_icon);
                state.ui.tree_view_state.item_map.insert(node, vp);
                state.ui.tree_view_state.resolved_role_handles.insert(node);
            }
            // ログイン直後の再 populate では当ノードが折り畳まれている場合がある（未ログイン時に
            // collapse_to_unloaded したため）。子取付け後に展開して可視化する。通常の展開フローでは
            // 既に展開済みのため no-op。
            tv.expand_node(h_item);
        }
    }

    /// SharePoint 親ノードの子要素を同期的に挿入する。
    /// - 登録済みサイトが0件かつ未認証: URL 入力ダイアログを表示してログインを促す
    /// - デフォルトサイト（/sites/ なし）: ライブラリを SP 直下に配置
    /// - 通常サイト: サイトノード（sharepoint-site://）を挿入し、ライブラリはその下に遅延展開
    pub fn populate_sharepoint_root_children(
        state: &mut WindowState,
        hwnd: HWND,
        h_item: NodeHandle,
    ) {
        // 既に子ロード済みなら何もしない（ネイティブ TreeView の「ダミー子あり」判定の置換）。
        let needs_load = if let Some(tv) = &state.ui.tree_view_state.view {
            !tv.is_node_loaded(h_item)
        } else {
            return;
        };
        if !needs_load {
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
            Self::collapse_to_unloaded(state, h_item);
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
                // キャンセル: 折り畳み・未ロードへ戻して展開ボタンを維持する
                Self::collapse_to_unloaded(state, h_item);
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
            Self::collapse_to_unloaded(state, h_item);
            return;
        }

        // 挿入するアイテムを事前に収集する: (label, vpath)
        // ノードはサイト/ライブラリ単位で重複排除し、パスをライブラリルートに正規化する。
        // 全てディレクトリとしてモデルへ取り付けるため展開可能（旧 has_dummy_child は不要）。
        let mut items: Vec<(String, VirtualPath)> = Vec::new();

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
                if items.iter().any(|(_, p)| p == &site_vpath) {
                    continue;
                }
                let display_name = folder
                    .label
                    .clone()
                    .unwrap_or_else(|| site_display_name(&site_url).to_string());
                items.push((display_name, site_vpath));
            } else {
                // デフォルトサイト: ライブラリルートURLで重複排除して SP 直下に配置
                let library_root_url = VirtualPath::build_sharepoint_url(&site_url, &library, "");
                let library_root_vpath = VirtualPath::from_string(&library_root_url);
                if items.iter().any(|(_, p)| p == &library_root_vpath) {
                    continue;
                }
                let label = folder.label.clone().unwrap_or_else(|| library.clone());
                items.push((label, library_root_vpath));
            }
        }

        let folder_icon =
            crate::presentation::icon_helper::get_file_icon_index_virtual(&FileType::Directory, "");
        Self::clear_tree_subtree_state(state, h_item);
        Self::attach_cloud_children(state, h_item, items, folder_icon);
    }

    /// SharePoint サイトノード（sharepoint-site://）の子ライブラリを同期的に挿入する。
    fn populate_sharepoint_site_children(
        state: &mut WindowState,
        h_item: NodeHandle,
        site_url: &str,
    ) {
        let needs_load = if let Some(tv) = &state.ui.tree_view_state.view {
            !tv.is_node_loaded(h_item)
        } else {
            return;
        };
        if !needs_load {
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
        Self::attach_cloud_children(state, h_item, items, folder_icon);
    }

    /// 展開済みクラウドコンテナ `parent` へ子を 1 件追加し、表示名と乖離する VirtualPath を登録する。
    /// 固定フォルダーアイコンを設定し、非同期ロール解決の対象から外す。
    fn append_cloud_child(
        state: &mut WindowState,
        parent: NodeHandle,
        label: &str,
        vpath: VirtualPath,
        folder_icon: i32,
    ) {
        if let Some(tv) = &state.ui.tree_view_state.view {
            let item = FileItem::new(
                label.to_string(),
                vpath.to_path_buf(),
                FileType::Directory,
                0,
                None,
                0,
            );
            if let Some(node) = tv.append_child(parent, item) {
                tv.apply_resolved_icon_for_node(node, folder_icon);
                state.ui.tree_view_state.item_map.insert(node, vpath);
                state.ui.tree_view_state.resolved_role_handles.insert(node);
            }
        }
    }

    /// SharePoint 親ノードが展開済みの場合に新しいサイト/ライブラリノードを追加する。
    /// 未展開（未ロード）の場合は何もしない（次回展開時に populate_sharepoint_root_children が読み込む）。
    pub fn add_sharepoint_site_to_tree(state: &mut WindowState, url: &str) {
        let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
        let Some(h_sp) = Self::find_tree_item_by_virtual_path(state, &sp_root) else {
            return;
        };

        // SP ルートが未ロード（未展開）なら何もしない
        let sp_loaded = if let Some(tv) = &state.ui.tree_view_state.view {
            tv.is_node_loaded(h_sp)
        } else {
            return;
        };
        if !sp_loaded {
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
            Self::append_cloud_child(state, h_sp, &library, library_root_vpath, folder_icon);
        } else {
            // 通常サイト
            let site_vpath = VirtualPath::Physical(PathBuf::from(format!(
                "{}{}",
                SHAREPOINT_SITE_PREFIX, site_url
            )));
            if let Some(h_site) = Self::find_tree_item_by_virtual_path(state, &site_vpath) {
                // サイトノードが存在: 展開済み（ロード済み）ならライブラリを追加、未展開なら何もしない
                let site_loaded = if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.is_node_loaded(h_site)
                } else {
                    return;
                };
                if !site_loaded {
                    return;
                }
                if Self::find_tree_item_by_virtual_path(state, &library_root_vpath).is_some() {
                    return;
                }
                Self::append_cloud_child(state, h_site, &library, library_root_vpath, folder_icon);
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
                Self::append_cloud_child(state, h_sp, &display_name, site_vpath, folder_icon);
            }
        }
    }

    /// 「ピン留め」セクション（`pinned://`, #657）へ 1 件のピンノードを差分追加する。
    ///
    /// `rebuild_tree_roots`（ツリー全体の再構築）を避け、ピンセクション配下にノードを 1 件
    /// `append_child` するだけにすることで、他セクションの展開状態・現在の選択・スクロール
    /// 位置を保つ（`append_child` は選択ノードを維持したまま再描画する）。セクションが未ロード
    /// （未展開）のときは何もしない（次回展開時に `PinnedRootFileSystem` が読み込む）。同一ピンが
    /// 既に配下にあれば多重追加しない。
    pub fn add_pin_to_tree(state: &mut WindowState, pin_path: &str) {
        let pinned_root = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
        ));
        let Some(h_pinned) = Self::find_tree_item_by_virtual_path(state, &pinned_root) else {
            return;
        };
        let vpath = VirtualPath::from_string(pin_path);
        if let Some(tv) = &state.ui.tree_view_state.view {
            if !tv.is_node_loaded(h_pinned) {
                return;
            }
            let dup = tv
                .node_children(h_pinned)
                .into_iter()
                .any(|c| state.ui.tree_view_state.item_map.get(&c) == Some(&vpath));
            if dup {
                return;
            }
            // サービスルートのピンはブランド SVG、ローカルは実フォルダーアイコン、クラウドの
            // サブフォルダーは固定フォルダーアイコン（build_tree_roots のピン子構築と同じ規則）。
            // 表示名/アイコンのシェル解決は実パスへアクセスするため、切断ドライブのピンで
            // UI スレッドがブロックしないよう FAILCRITICALERRORS で包む（#657 レビュー）。
            let (name, icon, resolved) =
                crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
                    let name = crate::infrastructure::pinned_root_filesystem::pinned_display_name(
                        pin_path,
                    );
                    let (icon, resolved) =
                        match crate::infrastructure::cloud_root_filesystem::service_svg_id(pin_path)
                        {
                            Some(res_id) => (tv.custom_icon_from_svg(res_id), true),
                            None if matches!(vpath, VirtualPath::Physical(_)) => (
                                crate::presentation::icon_helper::get_file_icon_index(
                                    &vpath.to_path_buf(),
                                ),
                                false,
                            ),
                            None => (
                                crate::presentation::icon_helper::get_file_icon_index_virtual(
                                    &FileType::Directory,
                                    "",
                                ),
                                true,
                            ),
                        };
                    (name, icon, resolved)
                });
            let item = FileItem::new(name, vpath.to_path_buf(), FileType::Directory, 0, None, 0);
            if let Some(node) = tv.append_child(h_pinned, item) {
                if icon >= 0 {
                    tv.apply_resolved_icon_for_node(node, icon);
                }
                state.ui.tree_view_state.item_map.insert(node, vpath);
                if resolved {
                    state.ui.tree_view_state.resolved_role_handles.insert(node);
                }
            }
        }
    }

    /// 「ピン留め」セクション（`pinned://`, #657）から `pin_path`（正規 URL）一致のピンノードを
    /// 差分削除する。`add_pin_to_tree` と同じく `rebuild_tree_roots` を使わずツリー全体の
    /// 展開状態・現在の選択を保つ（`remove_child` は選択ノードを維持したまま再描画する）。
    pub fn remove_pin_from_tree(state: &mut WindowState, pin_path: &str) {
        let pinned_root = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
        ));
        let Some(h_pinned) = Self::find_tree_item_by_virtual_path(state, &pinned_root) else {
            return;
        };
        let target = VirtualPath::from_string(pin_path);
        let child = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            tv.node_children(h_pinned)
                .into_iter()
                .find(|c| state.ui.tree_view_state.item_map.get(c) == Some(&target))
        };
        let Some(child) = child else {
            return;
        };
        // 子孫を含む bookkeeping ごと差分除去する（#549 の remove_tree_child に合流）。
        // 展開済みピンの解除で子孫の item_map エントリや in-flight ロールジョブが
        // 残らない（孤立ハンドルへの select/refresh を防ぐ #657 レビュー）。
        Self::remove_tree_child(state, h_pinned, child);
    }

    /// OneDrive 親ノードの子要素を挿入する。
    /// Personal / Business ノードを常時表示する。未ログイン時はプレースホルダーパスを使う。
    ///
    /// 認証ラベルや Business の実 URL 取得 (OAuth API) を含むため、`fs.list_directory` ではなく
    /// `request_tree_expansion_custom` 経由でカスタムプロデューサとして実行する。
    pub fn populate_onedrive_root_children(
        state: &mut WindowState,
        _hwnd: HWND,
        h_item: NodeHandle,
    ) {
        let needs_load = if let Some(tv) = &state.ui.tree_view_state.view {
            !tv.is_node_loaded(h_item)
        } else {
            return;
        };
        if !needs_load {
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

        Self::submit_tree_expansion(state, h_item, |jm, node| {
            jm.request_tree_expansion_custom(node as isize, producer)
        });
    }

    /// OneDrive 親ノードの子ノードをリセットしてダミーを再挿入する。
    /// ログイン成功時に呼び出すことで、再展開時に最新の認証状態が反映される。
    /// SharePoint / OneDrive / Google Drive のルートノードを「折りたたみ状態にリセット」する。
    /// 登録フォルダーの変更後に呼び出すことで、次回展開時に最新リストが読み込まれる。
    pub fn refresh_cloud_roots(state: &mut WindowState) {
        // SharePoint root を折り畳み・未ロードへ戻す（次回展開で最新リスト読み込み）。
        let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
        if let Some(h_sp) = Self::find_tree_item_by_virtual_path(state, &sp_root) {
            state.ui.tree_view_state.ignore_selection_change = true;
            Self::collapse_to_unloaded(state, h_sp);
            state.ui.tree_view_state.ignore_selection_change = false;
        }
        // OneDrive root (既存メソッドを再利用)
        Self::refresh_onedrive_root_children(state);
        // Google Drive root
        let gd_root = VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        };
        if let Some(h_gd) = Self::find_tree_item_by_virtual_path(state, &gd_root) {
            state.ui.tree_view_state.ignore_selection_change = true;
            Self::collapse_to_unloaded(state, h_gd);
            state.ui.tree_view_state.ignore_selection_change = false;
        }
        // Box root
        let box_root = VirtualPath::Box {
            segments: vec![("0".to_string(), "Box".to_string())],
        };
        if let Some(h_box) = Self::find_tree_item_by_virtual_path(state, &box_root) {
            state.ui.tree_view_state.ignore_selection_change = true;
            Self::collapse_to_unloaded(state, h_box);
            state.ui.tree_view_state.ignore_selection_change = false;
        }
    }

    pub fn refresh_onedrive_root_children(state: &mut WindowState) {
        let od_root = VirtualPath::Physical(PathBuf::from(ONEDRIVE_ROOT_PATH));
        let Some(h_od) = Self::find_tree_item_by_virtual_path(state, &od_root) else {
            return;
        };
        // 子削除に伴う選択変更でログインダイアログが連鎖しないよう、リセット中は選択変更を無視する。
        state.ui.tree_view_state.ignore_selection_change = true;
        Self::collapse_to_unloaded(state, h_od);
        state.ui.tree_view_state.ignore_selection_change = false;
    }

    /// ツリービューで選択されているアイテムのパスを取得する
    pub fn get_tree_selected_path(state: &WindowState) -> Option<PathBuf> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let node = tv.selected_node()?;
        state
            .ui
            .tree_view_state
            .item_map
            .get(&node)
            .map(|vp| vp.to_path_buf())
    }

    /// 選択中ツリーノードの (path, 表示名) を返す。表示名はノードに表示中のテキスト
    /// (`node_text`) を使うため、`gdrive://{id}` のようにパスと表示名が一致しない
    /// FS でも実名を保持できる。
    pub fn get_tree_selected_path_with_name(state: &WindowState) -> Option<(PathBuf, String)> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let node = tv.selected_node()?;
        let path = state
            .ui
            .tree_view_state
            .item_map
            .get(&node)
            .map(|vp| vp.to_path_buf())?;
        Some((path, tv.node_text(node).unwrap_or_default()))
    }

    /// ツリーで選択中のノードのフル `VirtualPath` を返す（#542）。move の Undo の戻し先を
    /// ノードの親から導くために使う。`item_map` は GD の segments を含むフルパスを保持するため、
    /// `VirtualPath::parent()` で正しい親フォルダ（実 ID）を辿れる。
    pub fn get_tree_selected_vpath(state: &WindowState) -> Option<VirtualPath> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let node = tv.selected_node()?;
        state.ui.tree_view_state.item_map.get(&node).cloned()
    }
}
