use super::WindowState;
use super::tree_view_state::NodeHandle;
use crate::application::job_manager::TreeExpansionProducer;
use crate::domain::FileSystem;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::domain::watcher::FsEvent;
use crate::infrastructure::async_utils::block_on_async;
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
            crate::infrastructure::system_icon::get_file_icon_index(std::path::Path::new(drive));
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
        // セクション疑似ルート（#656 / #657）は対応する疑似 FS で列挙する。ローカル FS へ
        // 流すと列挙エラー → 空 Vec の set_children でプリセット済みの子が全消去される。
        // ルート解決と同じ section_spec レジストリから構築する（配線集約 #664）。
        if let Some(spec) = crate::application::navigator::section_spec_for(&path_str) {
            let fs = (spec.make_fs)(&state.services.file_system, &state.services.cloud_fs);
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
                    use crate::presentation::windows::main_window::app_message::AppMessage;
                    AuthenticationOrchestrator::run_login(
                        hwnd.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "OneDrive Personal",
                        AppMessage::OdpLoginSuccess,
                        AppMessage::OdpLoginError,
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
                    use crate::presentation::windows::main_window::app_message::AppMessage;
                    AuthenticationOrchestrator::run_login(
                        hwnd.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "SharePoint/OneDrive Business",
                        AppMessage::SpLoginSuccess,
                        AppMessage::SpLoginError,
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
                    use crate::presentation::windows::main_window::app_message::AppMessage;
                    AuthenticationOrchestrator::run_login(
                        hwnd.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "Google Drive",
                        AppMessage::GdLoginSuccess,
                        AppMessage::GdLoginError,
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
                    use crate::presentation::windows::main_window::app_message::AppMessage;
                    AuthenticationOrchestrator::run_login(
                        hwnd.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "Dropbox",
                        AppMessage::DropboxLoginSuccess,
                        AppMessage::DropboxLoginError,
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
                    use crate::presentation::windows::main_window::app_message::AppMessage;
                    AuthenticationOrchestrator::run_login(
                        hwnd.0 as isize,
                        state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                        auth,
                        "Box",
                        AppMessage::BoxLoginSuccess,
                        AppMessage::BoxLoginError,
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
    pub fn handle_tree_expansion_complete(
        state: &mut WindowState,
        hwnd: HWND,
        completion: crate::application::job_manager::TreeExpansionCompletion,
    ) {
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
    /// 現在のツリー状態から「張るべきローカルディレクトリ監視の対象パス集合」を算出する
    /// （[`Self::reconcile_tree_watchers`] の判定ロジックの純粋関数版, #701）。
    ///
    /// 対象は「可視ツリー上に存在し（全祖先が展開済み）かつ展開中」の実ローカルディレクトリのみ。
    /// 親を折りたたむとモデルは子孫の expanded フラグを保持したまま不可視化するため、
    /// `is_node_expanded` だけでは折りたたんだサブツリー配下の監視が残る。`is_node_visible` で
    /// 可視ツリー上に限定して不要監視を除く。疑似 Physical パス（`sharepoint-root://` 等）は
    /// `is_absolute()==false` で、クラウド `VirtualPath` は Physical でないため除外される。
    /// ビュー無しのときは空集合。
    fn desired_tree_watch_paths(state: &WindowState) -> std::collections::HashSet<PathBuf> {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return std::collections::HashSet::new();
        };
        state
            .ui
            .tree_view_state
            .item_map
            .iter()
            .filter(|(node, vpath)| {
                matches!(vpath, VirtualPath::Physical(p) if p.is_absolute())
                    && tv.is_node_visible(**node)
                    && tv.is_node_expanded(**node)
            })
            .filter_map(|(_, vpath)| vpath.as_physical_path().cloned())
            .collect()
    }

    pub fn reconcile_tree_watchers(state: &mut WindowState, window: HWND) {
        // 望ましい監視対象パスを収集する。ビュー無しなら全停止。
        if state.ui.tree_view_state.view.is_none() {
            state.ui.tree_watch.watchers.clear();
            return;
        }
        let desired = Self::desired_tree_watch_paths(state);

        // 不要になった監視を停止（Drop でスレッド終了）。
        state
            .ui
            .tree_watch
            .watchers
            .retain(|path, _| desired.contains(path));

        // 新規に必要な監視を張る（非再帰・watcher ごとの専用 events 列、生成失敗は監視なしへ
        // フォールバック）。各 watcher の監視ルート = 親ディレクトリパスなので、events が運ぶ
        // 基底名はその直下の子の名前に直接対応する (#549)。
        // HWND は Send でないため isize でキャプチャし、コールバック内で復元して
        // AppMessage::TreeFsChanged を post する（infra 層は WM_APP を知らない, #685）。
        let hwnd_raw = window.0 as isize;
        // 監視は FileSystem のケイパビリティ経由で張る (#693)。監視対象は常にローカル Physical で
        // `as_watchable()` は Some を返す。非対応 FS なら監視なしへフォールバックする。
        let fs = state.services.file_system.clone();
        for path in desired {
            if state.ui.tree_watch.watchers.contains_key(&path) {
                continue;
            }
            let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let watch_result = fs.as_watchable().map(|w| {
                w.watch(
                    &path,
                    Box::new(move || {
                        crate::presentation::windows::main_window::app_message::post_app_message(
                            windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                            crate::presentation::windows::main_window::app_message::AppMessage::TreeFsChanged,
                        );
                    }),
                    Some(events.clone()),
                )
            });
            match watch_result {
                Some(Ok(watcher)) => {
                    state.ui.tree_watch.watchers.insert(
                        path,
                        crate::presentation::windows::window_state::state::TreeNodeWatcher {
                            watcher,
                            events,
                        },
                    );
                }
                Some(Err(e)) => {
                    log::warn!("Failed to watch tree node {:?}: {}", path, e);
                }
                None => {
                    log::warn!("File system is not watchable for tree node {:?}", path);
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
                use crate::presentation::windows::main_window::app_message::AppMessage;
                AuthenticationOrchestrator::run_login(
                    hwnd.0 as isize,
                    state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                    auth,
                    "SharePoint/OneDrive Business",
                    AppMessage::SpLoginSuccess,
                    AppMessage::SpLoginError,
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

        let folder_icon = crate::infrastructure::system_icon::get_file_icon_index_virtual(
            &FileType::Directory,
            "",
        );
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

        let folder_icon = crate::infrastructure::system_icon::get_file_icon_index_virtual(
            &FileType::Directory,
            "",
        );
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

        let folder_icon = crate::infrastructure::system_icon::get_file_icon_index_virtual(
            &FileType::Directory,
            "",
        );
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
    /// （未展開）のときは何もしない（次回展開時に `pinned://` セクション疑似 FS が読み込む）。同一ピンが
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
                                crate::infrastructure::system_icon::get_file_icon_index(
                                    &vpath.to_path_buf(),
                                ),
                                false,
                            ),
                            None => (
                                crate::infrastructure::system_icon::get_file_icon_index_virtual(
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

#[cfg(test)]
mod tests {
    //! ツリー監視差分適用（#549 の `apply_tree_fs_events_for_dir`）と、監視対象集合の算出
    //! （`desired_tree_watch_paths`, #701 で抽出）を検証する。
    //!
    //! ステートフルな [`MockTreeView`](crate::tests::mocks::MockTreeView)（実データ構造
    //! `TreeItemModel` 裏打ち）と [`MockFileSystem`] を組み合わせ、HWND / 実 watcher に依存せず
    //! 差分適用ロジックを end-to-end で回す。`job_manager` は `None`（非同期ロール解決は投入
    //! されず素通り）。
    use super::*;
    use crate::domain::archive_provider::ArchiveFileSystemFactory;
    use crate::domain::file_system::{FileItem, FileType};
    use crate::domain::virtual_path::VirtualPath;
    use crate::domain::watcher::FsEvent;
    use crate::presentation::components::pane::Pane;
    use crate::presentation::theme::Theme;
    use crate::presentation::windows::window_state::UIState;
    use crate::presentation::windows::window_state::layout_state::LayoutState;
    use crate::presentation::windows::window_state::pane_manager::PaneManager;
    use crate::presentation::windows::window_state::search_state::SearchState;
    use crate::presentation::windows::window_state::state::WindowServices;
    use crate::presentation::windows::window_state::theme_state::ThemeState;
    use crate::presentation::windows::window_state::tree_view_state::TreeViewState;
    use crate::presentation::windows::window_state::ui_components::UIComponents;
    use crate::tests::mocks::{
        CapturingFileOperationNotifier, MockDialogService, MockFactory, MockFileSystem,
        MockTreeView, MockViewFactory,
    };
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    /// ディレクトリの `FileItem`（表示名 = パス末尾コンポーネント）。
    fn dir_item(path: &str) -> FileItem {
        FileItem::new(
            leaf_name(path),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn leaf_name(path: &str) -> String {
        Path::new(path)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string())
    }

    /// pane_controller のテストヘルパーに倣った最小 `WindowState`。ツリービューは未設定
    /// （`view = None`）。`job_manager` は `None`。返す `Arc<MockFileSystem>` は `services` /
    /// `pane` と同一インスタンスなので、`mark_as_dir` などで `get_item` 応答を制御できる。
    fn create_test_state() -> (WindowState, Arc<MockFileSystem>) {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let dialog_service = Arc::new(MockDialogService::new());
        let view_factory = Arc::new(MockViewFactory);
        let archive_factory = Box::new(MockFactory {});
        let cloud_fs = Arc::new(crate::application::navigator::CloudFileSystems::new());

        let pane = Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs.clone(),
            fs.clone(),
            cloud_fs.clone(),
            None,
            None,
            None,
            None,
            None,
            None,
            archive_factory.clone_box(),
            Vec::new(),
        );

        let state = WindowState {
            ui: UIState {
                pane_manager: PaneManager::new(pane),
                tree_view_state: TreeViewState::default(),
                layout_state: LayoutState::default(),
                ui_components: UIComponents::default(),
                theme_state: ThemeState::new(Theme::new(&None)),
                search_state: SearchState::default(),
                processing_tasks_count: 0,
                progress_dialog: None,
                progress_dialog_job: None,
                progress_dialog_shown: false,
                current_op_label: None,
                pending_op_labels: Default::default(),
                last_focused_hwnd: None,
                toast_manager: None,
                roles_updater: crate::application::roles_updater::ViewportRolesUpdater::new(),
                panels: Vec::new(),
                dir_watchers: Vec::new(),
                tree_watch: Default::default(),
                undo: Default::default(),
            },
            services: WindowServices {
                job_manager: None,
                auth_service: None,
                onedrive_business_auth_service: None,
                onedrive_personal_auth_service: None,
                google_drive_auth_service: None,
                history_manager,
                registered_folder_manager: Arc::new(
                    crate::application::registered_folder_manager::RegisteredFolderManager::new(),
                ),
                config_repository: None,
                file_system: fs.clone(),
                shell_fs: fs.clone(),
                cloud_fs,
                dropbox_auth_service: None,
                box_auth_service: None,
                file_operation_notifier: notifier,
                list_directory_notifier: Arc::new(
                    crate::application::job_manager::NoopListDirectoryNotifier,
                ),
                tree_expansion_notifier: Arc::new(
                    crate::application::job_manager::NoopTreeExpansionNotifier,
                ),
                role_resolved_notifier: Arc::new(
                    crate::application::job_manager::NoopRoleResolvedNotifier,
                ),
                sort_done_notifier: Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
                role_resolver: Arc::new(crate::infrastructure::system_icon::DefaultRoleResolver),
                archive_factory,
                archive_providers: Vec::new(),
                dialog_service,
                view_factory,
            },
        };
        (state, fs)
    }

    /// `roots`（`(item_map に登録する VirtualPath, ツリーへ積む FileItem)` 列）でツリービューを
    /// 据え、各ルートの node→VirtualPath を登録する。ルートハンドルは入力順で返る。
    fn install_view(
        state: &mut WindowState,
        roots: Vec<(VirtualPath, FileItem)>,
    ) -> Vec<NodeHandle> {
        let items: Vec<FileItem> = roots.iter().map(|(_, it)| it.clone()).collect();
        let view = Box::new(MockTreeView::new(items));
        let handles = view.root_nodes();
        for ((vpath, _), &h) in roots.iter().zip(&handles) {
            state.ui.tree_view_state.item_map.insert(h, vpath.clone());
        }
        state.ui.tree_view_state.view = Some(view);
        handles
    }

    /// `parent` を展開し `children` を取り付け（＝ロード済みにし）、各子の node→VirtualPath を
    /// 登録する。取り付けた子ハンドルを入力順で返す。
    fn expand_and_load(
        state: &mut WindowState,
        parent: NodeHandle,
        children: Vec<FileItem>,
    ) -> Vec<NodeHandle> {
        let handles = {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(parent);
            tv.set_children(parent, children.clone())
        };
        for (&h, item) in handles.iter().zip(&children) {
            let vp = VirtualPath::from_string(&item.path.to_string_lossy());
            state.ui.tree_view_state.item_map.insert(h, vp);
        }
        handles
    }

    /// `C:\p` を展開・ロード済みルートにし、`child_items` を子として取り付けた状態を用意する。
    /// 返り値: `(state, fs, parent ハンドル, 子ハンドル列)`。
    fn parent_with_children(
        child_items: Vec<FileItem>,
    ) -> (
        WindowState,
        Arc<MockFileSystem>,
        NodeHandle,
        Vec<NodeHandle>,
    ) {
        let (mut state, fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        let parent = roots[0];
        let kids = expand_and_load(&mut state, parent, child_items);
        (state, fs, parent, kids)
    }

    /// `parent` 直下の表示順の子表示名を返す。
    fn child_names(state: &WindowState, parent: NodeHandle) -> Vec<String> {
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.node_children(parent)
            .into_iter()
            .filter_map(|c| tv.node_text(c))
            .collect()
    }

    fn apply(state: &mut WindowState, dir: &str, events: Vec<FsEvent>) -> (bool, Vec<PathBuf>) {
        let mut refreshed = Vec::new();
        let changed = TreeController::apply_tree_fs_events_for_dir(
            state,
            Path::new(dir),
            events,
            &mut refreshed,
        );
        (changed, refreshed)
    }

    // ---- apply_tree_fs_events_for_dir: Added -------------------------------

    #[test]
    fn added_new_directory_is_inserted() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Added("b".into())]);

        assert!(changed);
        assert!(
            refreshed.is_empty(),
            "差分適用のみ。フォールバック refresh は起きない"
        );
        assert_eq!(child_names(&state, parent), vec!["a", "b"]);
        // 挿入子の node→VirtualPath が登録される。
        let inserted = TreeController::find_tree_child_by_name(&state, parent, "b").unwrap();
        assert_eq!(
            state.ui.tree_view_state.item_map.get(&inserted),
            Some(&VirtualPath::from_string("C:\\p\\b"))
        );
    }

    #[test]
    fn added_file_is_ignored() {
        let (mut state, _fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        // "f.txt" は mark_as_dir しない → get_item はファイル扱い → ツリー非表示。
        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Added("f.txt".into())]);

        assert!(!changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["a"]);
    }

    #[test]
    fn added_existing_directory_is_not_duplicated() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.mark_as_dir(PathBuf::from("C:\\p\\a"));

        let (changed, _) = apply(&mut state, "C:\\p", vec![FsEvent::Added("a".into())]);

        assert!(!changed);
        assert_eq!(child_names(&state, parent), vec!["a"]);
    }

    #[test]
    fn added_stat_failure_falls_back_to_refresh() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        // get_item を失敗させる（直後に消えた等）。refresh の collect_directory も失敗し空になる。
        fs.set_should_fail(true);

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Added("b".into())]);

        assert!(changed);
        assert_eq!(refreshed, vec![PathBuf::from("C:\\p")]);
        assert!(child_names(&state, parent).is_empty());
    }

    // ---- apply_tree_fs_events_for_dir: Removed -----------------------------

    #[test]
    fn removed_existing_directory_is_dropped() {
        let (mut state, _fs, parent, kids) =
            parent_with_children(vec![dir_item("C:\\p\\a"), dir_item("C:\\p\\b")]);
        let removed_handle = kids[0]; // "a"（入力順ハンドル）

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Removed("a".into())]);

        assert!(changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["b"]);
        // 除去された子の bookkeeping が掃除される。
        assert!(
            !state
                .ui
                .tree_view_state
                .item_map
                .contains_key(&removed_handle)
        );
    }

    #[test]
    fn removed_unknown_name_is_noop() {
        let (mut state, _fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);

        let (changed, _) = apply(&mut state, "C:\\p", vec![FsEvent::Removed("zzz".into())]);

        assert!(!changed);
        assert_eq!(child_names(&state, parent), vec!["a"]);
    }

    // ---- apply_tree_fs_events_for_dir: Renamed -----------------------------

    #[test]
    fn renamed_unloaded_directory_is_updated_in_place() {
        let (mut state, fs, parent, kids) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        let child = kids[0];
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));

        let (changed, refreshed) = apply(
            &mut state,
            "C:\\p",
            vec![FsEvent::Renamed {
                old_name: "a".into(),
                new_name: "b".into(),
            }],
        );

        assert!(changed);
        assert!(
            refreshed.is_empty(),
            "未ロードなので差分 update。refresh は起きない"
        );
        assert_eq!(child_names(&state, parent), vec!["b"]);
        // ハンドルは不変・item_map は新パスへ更新。
        assert_eq!(
            state.ui.tree_view_state.item_map.get(&child),
            Some(&VirtualPath::from_string("C:\\p\\b"))
        );
    }

    #[test]
    fn renamed_loaded_subtree_falls_back_to_refresh() {
        let (mut state, fs, parent, kids) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        let child = kids[0];
        // 子 "a" をロード済み（孫あり）にする → リネームはフォールバック refresh になる。
        expand_and_load(&mut state, child, vec![dir_item("C:\\p\\a\\g")]);
        // refresh 後の再列挙で "b" を返す。
        fs.set_directory_listing(PathBuf::from("C:\\p"), vec![dir_item("C:\\p\\b")]);

        let (changed, refreshed) = apply(
            &mut state,
            "C:\\p",
            vec![FsEvent::Renamed {
                old_name: "a".into(),
                new_name: "b".into(),
            }],
        );

        assert!(changed);
        assert_eq!(refreshed, vec![PathBuf::from("C:\\p")]);
        assert_eq!(child_names(&state, parent), vec!["b"]);
    }

    #[test]
    fn renamed_directory_to_file_removes_node() {
        let (mut state, _fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        // "b" は mark_as_dir しない → 新名はファイル → 旧ディレクトリノードを外す。

        let (changed, refreshed) = apply(
            &mut state,
            "C:\\p",
            vec![FsEvent::Renamed {
                old_name: "a".into(),
                new_name: "b".into(),
            }],
        );

        assert!(changed);
        assert!(refreshed.is_empty());
        assert!(child_names(&state, parent).is_empty());
    }

    #[test]
    fn renamed_from_untracked_to_directory_inserts_node() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        // 旧名 "x" はツリーに無い（元々ファイル/未表示）。新名 "b" はディレクトリ → 追加。
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));

        let (changed, _) = apply(
            &mut state,
            "C:\\p",
            vec![FsEvent::Renamed {
                old_name: "x".into(),
                new_name: "b".into(),
            }],
        );

        assert!(changed);
        assert_eq!(child_names(&state, parent), vec!["a", "b"]);
    }

    // ---- apply_tree_fs_events_for_dir: Overflow / Modified / ガード ---------

    #[test]
    fn overflow_falls_back_to_refresh() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.set_directory_listing(PathBuf::from("C:\\p"), vec![dir_item("C:\\p\\c")]);

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Overflow]);

        assert!(changed);
        assert_eq!(refreshed, vec![PathBuf::from("C:\\p")]);
        assert_eq!(child_names(&state, parent), vec!["c"]);
    }

    #[test]
    fn modified_event_is_ignored() {
        let (mut state, _fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Modified("a".into())]);

        assert!(!changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["a"]);
    }

    #[test]
    fn unexpanded_parent_is_noop() {
        // 親をロード済みにするが展開しない → ready=false で何もしない。
        let (mut state, fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        let parent = roots[0];
        // set_children でロード済みにするが expand しない。
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.set_children(parent, vec![dir_item("C:\\p\\a")]);
        }
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Added("b".into())]);

        assert!(!changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["a"]);
    }

    #[test]
    fn unknown_directory_is_noop() {
        let (mut state, fs, _parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.mark_as_dir(PathBuf::from("C:\\other\\b"));

        // item_map に無いディレクトリ → 親ノードが見つからず false。
        let (changed, refreshed) = apply(&mut state, "C:\\other", vec![FsEvent::Added("b".into())]);

        assert!(!changed);
        assert!(refreshed.is_empty());
    }

    #[test]
    fn multiple_events_apply_in_one_batch() {
        let (mut state, fs, parent, _) =
            parent_with_children(vec![dir_item("C:\\p\\a"), dir_item("C:\\p\\keep")]);
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));

        let (changed, refreshed) = apply(
            &mut state,
            "C:\\p",
            vec![
                FsEvent::Added("b".into()),
                FsEvent::Removed("a".into()),
                FsEvent::Modified("keep".into()),
            ],
        );

        assert!(changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["b", "keep"]);
    }

    // ---- desired_tree_watch_paths -----------------------------------------

    #[test]
    fn desired_includes_expanded_visible_local_dir() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        expand_and_load(&mut state, roots[0], vec![dir_item("C:\\p\\a")]);

        let desired = TreeController::desired_tree_watch_paths(&state);
        assert!(desired.contains(&PathBuf::from("C:\\p")));
    }

    #[test]
    fn desired_excludes_collapsed_node() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        // ロード済みだが折りたたみ（未展開）→ 監視対象外。
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.set_children(roots[0], vec![dir_item("C:\\p\\a")]);
        }

        let desired = TreeController::desired_tree_watch_paths(&state);
        assert!(desired.is_empty());
    }

    #[test]
    fn desired_excludes_pseudo_and_cloud_roots() {
        let (mut state, _fs) = create_test_state();
        // 疑似 Physical（sharepoint-root://, is_absolute=false）とクラウド（GoogleDrive）は
        // 展開・可視でも監視対象にしない。実絶対パスの "C:\\p" のみ対象。
        let gd = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let gd_item = FileItem::new(
            "Google Drive".into(),
            gd.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        );
        let roots = install_view(
            &mut state,
            vec![
                (VirtualPath::from_string("C:\\p"), dir_item("C:\\p")),
                (
                    VirtualPath::from_string(SHAREPOINT_ROOT_PATH),
                    dir_item("sharepoint"),
                ),
                (gd, gd_item),
            ],
        );
        for &r in &roots {
            expand_and_load_marker(&mut state, r);
        }

        let desired = TreeController::desired_tree_watch_paths(&state);
        assert_eq!(
            desired,
            std::collections::HashSet::from([PathBuf::from("C:\\p")])
        );
    }

    #[test]
    fn desired_excludes_invisible_descendant() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        let parent = roots[0];
        let kids = expand_and_load(&mut state, parent, vec![dir_item("C:\\p\\a")]);
        // 子 a を展開・ロード（可視・展開中）。
        expand_and_load(&mut state, kids[0], vec![dir_item("C:\\p\\a\\g")]);
        // 親を折りたたむ → a は expanded フラグを保持したまま不可視になる。
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.collapse_node(parent);
        }

        let desired = TreeController::desired_tree_watch_paths(&state);
        // 親は折りたたみ（未展開）で対象外、子 a は不可視で対象外 → 空。
        assert!(desired.is_empty());
    }

    /// ノードを展開しロード済みにする（子は 1 件のダミー）。監視対象集合テスト用。
    fn expand_and_load_marker(state: &mut WindowState, node: NodeHandle) {
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.expand_node(node);
        tv.set_children(node, vec![dir_item("child")]);
    }
}
