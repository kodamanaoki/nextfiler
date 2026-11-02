//! The common base abstraction of side-pane Panels (Issue #483).
//!
//! Following Dolphin's `Panel` (`src/panels/panel.h`), elements that update themselves on receiving
//! a URL change of the active ViewContainer are unified under the common [`Panel`] trait. The
//! "following of the active URL" that TreeView, the address bar and others implemented separately
//! until now is notified to all Panels centrally by [`PanelHost`]. It is also a scaffold for adding
//! a Properties panel, a tag panel and the like in the future.

mod address_bar_panel;
mod tree_view_panel;

pub use address_bar_panel::AddressBarPanel;
pub use tree_view_panel::TreeViewPanel;

use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::StatusUiController;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;

/// The mutable context passed to Panel methods. It bundles the whole `WindowState` and the target
/// window.
///
/// `WindowState` owns `panels`, so at dispatch time [`PanelHost`] first takes `panels` out and then
/// builds this context (avoiding a double borrow).
pub struct PanelContext<'a> {
    pub state: &'a mut WindowState,
    pub window: HWND,
}

/// A custom action a Panel offers to the context menu (the equivalent of Dolphin's
/// `customContextMenuActions()`). At present the Panel implementations only return an empty Vec;
/// it is an extension point for a future Properties/tag panel and the like (a scaffold of
/// Issue #483).
#[allow(dead_code)]
pub struct PanelAction {
    pub id: u32,
    pub label: String,
}

/// The common base of side-pane Panels (Dolphin's `Panel`).
///
/// A derived Panel only needs to implement [`Panel::on_url_changed`] to take part in following
/// changes of the active URL. The default implementation of `set_url` handles the diff check
/// "call `on_url_changed` only when the URL changes".
pub trait Panel {
    /// The URL this Panel received last (Dolphin's `Panel::url()`).
    fn url(&self) -> Option<&VirtualPath>;

    /// Updates the URL held internally ([`PanelHost`] uses it for the diff check and the forced
    /// resync).
    fn set_stored_url(&mut self, url: VirtualPath);

    /// Sets a new URL (the equivalent of Dolphin's `Panel::setUrl` slot).
    /// Only when it differs from the existing URL, it updates the held value and calls
    /// [`Panel::on_url_changed`].
    /// Returns `true` if the following process actually ran.
    fn set_url(&mut self, url: VirtualPath, ctx: &mut PanelContext) -> bool {
        if self.url() == Some(&url) {
            return false;
        }
        self.set_stored_url(url);
        self.on_url_changed(ctx)
    }

    /// Updates itself to follow the URL change (Dolphin's pure virtual `urlChanged()`).
    fn on_url_changed(&mut self, ctx: &mut PanelContext) -> bool;

    /// Whether this Panel should be a target of the forced resync ([`PanelHost::reload`]), because
    /// its displayed content can change even with the same URL. The default is `false` (a Panel
    /// whose displayed content is a pure function of the URL; for example the address bar is
    /// excluded because a resync with the same URL is meaningless and could overwrite the text
    /// being typed). A Panel whose folder content changes independently of the URL, like the tree
    /// view, returns `true`.
    fn supports_forced_reload(&self) -> bool {
        false
    }

    /// Custom actions to add to the context menu (none by default).
    fn custom_context_menu_actions(&self) -> Vec<PanelAction> {
        Vec::new()
    }

    /// Called when the settings change (does nothing by default).
    fn refresh_settings(&mut self, _ctx: &mut PanelContext) {}
}

/// The gateway that bundles the registered Panels and notifies a change of the active URL to all
/// of them at once.
///
/// The `Vec<Box<dyn Panel>>` is held in `WindowState.ui.panels`. Each dispatch takes it out once
/// with `std::mem::take`, iterates passing `&mut WindowState` through `PanelContext`, and puts it
/// back when done (a standard pattern that follows Rust's borrowing rules).
pub struct PanelHost;

impl PanelHost {
    /// Returns the current path of the active pane.
    fn active_url(state: &WindowState) -> Option<VirtualPath> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .map(|p| p.get_current_path().clone())
    }

    /// Notifies all Panels of a change of the active URL (with the diff check). It also updates the
    /// status bar. For the same URL, each Panel's `set_url` skips the following.
    pub fn url_changed(state: &mut WindowState, window: HWND) {
        // Every tab / pane switch by mouse on the list side passes through here (#2296. A switch to
        // the Home view does not pass here, and the same check is made on the `HVN_GOT_FOCUS`
        // side). If the view where the search was started has been left, end the search so that no
        // match highlight is left in the original view.
        crate::presentation::windows::window_state::SearchController::end_search_if_active_view_changed(
            state, window,
        );
        let Some(url) = Self::active_url(state) else {
            return;
        };
        let mut panels = std::mem::take(&mut state.ui.panels);
        {
            let mut ctx = PanelContext {
                state: &mut *state,
                window,
            };
            for panel in panels.iter_mut() {
                panel.set_url(url.clone(), &mut ctx);
            }
        }
        state.ui.panels = panels;
        // The status bar (item count) / cloud connection icon are not URL-following elements, so
        // they are not made Panels and are updated explicitly here.
        StatusUiController::update_status_bar(state);
    }

    /// Forcibly resyncs the Panels whose content can change even with the same URL (bypassing the
    /// diff check). Used when the tree view display is switched ON, for the redraw after a file
    /// operation, for an explicit tree sync request, and so on.
    ///
    /// Panels whose displayed content is a pure function of the URL, like the address bar
    /// ([`Panel::supports_forced_reload`] is `false`), are excluded. This way, a file operation
    /// completing while the address bar is being typed into does not overwrite the user's input.
    pub fn reload(state: &mut WindowState, window: HWND) {
        let Some(url) = Self::active_url(state) else {
            return;
        };
        let mut panels = std::mem::take(&mut state.ui.panels);
        {
            let mut ctx = PanelContext {
                state: &mut *state,
                window,
            };
            for panel in panels.iter_mut() {
                if !panel.supports_forced_reload() {
                    continue;
                }
                panel.set_stored_url(url.clone());
                panel.on_url_changed(&mut ctx);
            }
        }
        state.ui.panels = panels;
    }

    /// Notifies all Panels of a settings change.
    pub fn refresh_settings(state: &mut WindowState, window: HWND) {
        let mut panels = std::mem::take(&mut state.ui.panels);
        {
            let mut ctx = PanelContext {
                state: &mut *state,
                window,
            };
            for panel in panels.iter_mut() {
                panel.refresh_settings(&mut ctx);
            }
        }
        state.ui.panels = panels;
    }
}
