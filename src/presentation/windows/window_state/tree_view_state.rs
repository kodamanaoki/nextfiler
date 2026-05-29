use crate::application::job_manager::JobId;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::treeview::TreeView;
use std::collections::{HashMap, HashSet};

/// ログイン後にナビゲートする OneDrive の種別
#[derive(Clone, PartialEq)]
pub enum OneDrivePending {
    Personal,
    Business,
}

#[derive(Default)]
pub struct TreeViewState {
    pub view: Option<TreeView>,
    pub ignore_selection_change: bool,
    pub item_map: HashMap<isize, VirtualPath>,
    pub pending_selection_path: Option<VirtualPath>,
    /// 実行中のツリー展開ジョブ ID。h_item → JobId。
    /// - 二重ロード防止: 新規投入時に既存エントリがあれば `request_cancel(old_id)` で
    ///   旧ジョブを止め、新ジョブで上書きする。
    /// - 古い completion の破棄: 受信側は `completion.job_id == self[h_item]` の場合のみ
    ///   ツリーを更新し、不一致 (キャンセル済み/上書き済み) なら payload を破棄する。
    pub in_flight_expansions: HashMap<isize, JobId>,
    /// SharePoint ログイン後に登録するサイト (url, label)
    pub pending_sharepoint_site: Option<(String, String)>,
    /// OneDrive ログイン後にナビゲートする種別
    pub pending_onedrive_nav: Option<OneDrivePending>,
    /// アドレスバー等からログイン後にナビゲートするクラウドパス
    pub pending_cloud_nav: Option<VirtualPath>,
    /// SharePoint ログイン後に SP ルートノードを展開するフラグ
    pub pending_sharepoint_root_expand: bool,
    /// アイコン解決済みの HTREEITEM 集合 (#477)。次回スクロール時に再投入しないためのフラグ。
    /// 該当ノードが削除された場合は `gc_role_bookkeeping` で掃除する。
    pub resolved_role_handles: HashSet<isize>,
    /// 投入済み未完了のロール解決ジョブ (HTREEITEM → JobId)。スクロールで可視範囲外に
    /// なったものは `request_cancel` してから削除し、可視範囲内に戻ったら再投入する。
    pub in_flight_role_jobs: HashMap<isize, JobId>,
}

impl TreeViewState {
    pub fn new(_fs: std::sync::Arc<dyn crate::domain::FileSystem>) -> Self {
        Self::default()
    }
}
