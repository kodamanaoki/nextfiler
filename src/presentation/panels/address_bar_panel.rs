//! The [`Panel`] implementation in charge of making the address bar (+ drive bar) follow the URL.
//!
//! As in Dolphin, the address bar is not a dock widget of the side-pane Panel area, but Issue #483
//! lists it as an element that implements the "following of the active URL" on its own, so it is
//! put on the common [`Panel`] abstraction.

use super::{Panel, PanelContext};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::StatusUiController;

/// A Panel that makes the address bar string and the drive bar selection follow the active URL.
#[derive(Default)]
pub struct AddressBarPanel {
    url: Option<VirtualPath>,
}

impl AddressBarPanel {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Panel for AddressBarPanel {
    fn url(&self) -> Option<&VirtualPath> {
        self.url.as_ref()
    }

    fn set_stored_url(&mut self, url: VirtualPath) {
        self.url = Some(url);
    }

    fn on_url_changed(&mut self, ctx: &mut PanelContext) -> bool {
        // Called only when the URL actually changes (Push/Back/Forward). Update with force=true so
        // that the display name and the drive bar are reliably synced even when the focus is in the
        // address bar being typed into (#531).
        StatusUiController::refresh_address_drive_bar(ctx.state, true);
        true
    }
}
