//! The [`Panel`] implementation in charge of making the tree view in the left side-pane Panel area
//! follow the URL.
//!
//! The equivalent of Dolphin's Folders panel. When the active URL changes, it syncs the tree's
//! expansion and selection to the current path.

use super::{Panel, PanelContext};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::TreeController;

/// A Panel that makes the tree view's expansion and selection follow the active URL.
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
        // While the tree selection is locked (#1898), do not follow. If it followed, the locked
        // selection would be pulled back to the current location on every pane move, and the lock
        // would be meaningless. The held value (`url`) has already been updated by `set_url`, and
        // on unlock `TreeController::set_locked` re-aligns it to the current location.
        if TreeController::is_locked(ctx.state) {
            return true;
        }
        TreeController::sync_tree_with_current_path(ctx.state, ctx.window);
        true
    }

    /// Folder content can change independently of the URL (after a file operation, etc.), so it
    /// responds to the forced resync.
    fn supports_forced_reload(&self) -> bool {
        true
    }
}
