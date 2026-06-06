//! 左サイドバーのツリービューの URL 追従を担う [`Panel`] 実装。
//!
//! Dolphin の Folders パネル相当。アクティブ URL の変更時にツリーの展開・選択を
//! 現在パスへ同期する。

use super::{Panel, PanelContext};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::TreeController;

/// ツリービューの展開・選択をアクティブ URL に追従させる Panel。
#[derive(Default)]
pub struct TreeViewPanel {
    url: Option<VirtualPath>,
}

impl TreeViewPanel {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Panel for TreeViewPanel {
    fn url(&self) -> Option<&VirtualPath> {
        self.url.as_ref()
    }

    fn set_stored_url(&mut self, url: VirtualPath) {
        self.url = Some(url);
    }

    fn on_url_changed(&mut self, ctx: &mut PanelContext) -> bool {
        TreeController::sync_tree_with_current_path(ctx.state, ctx.window);
        true
    }

    /// フォルダー内容は URL と独立に変わり得る（ファイル操作後など）ため、強制再同期に応答する。
    fn supports_forced_reload(&self) -> bool {
        true
    }
}
