use std::cell::RefCell;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, GetObjectW, HFONT, InvalidateRect, LOGFONTW,
};
use windows::Win32::UI::Controls::{
    HTREEITEM, ICC_TREEVIEW_CLASSES, ICC_UPDOWN_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    LVN_ITEMCHANGED, NM_TREEVIEW_ACTION, NMHDR, NMTREEVIEWW, TVC_BYMOUSE, TVE_COLLAPSE, TVE_EXPAND,
    TVGN_CARET, TVI_LAST, TVI_ROOT, TVIF_PARAM, TVIF_TEXT, TVINSERTSTRUCTW, TVINSERTSTRUCTW_0,
    TVITEMW, TVM_EXPAND, TVM_INSERTITEMW, TVM_SELECTITEM, TVN_SELCHANGEDW, TVS_HASBUTTONS,
    TVS_LINESATROOT, TVS_SHOWSELALWAYS, WC_TREEVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, GWLP_WNDPROC, GetDlgItem, GetParent, GetPropW, KillTimer, SW_HIDE, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetPropW, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_NOTIFY, WM_TIMER,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPSIBLINGS, WS_DISABLED, WS_POPUP, WS_SYSMENU,
    WS_VISIBLE,
};
use windows::core::w;

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::config::{AppConfig, ConfigStore};
use crate::presentation::constants::id as const_id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, DialogHelper, WindowCreateParams,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

pub mod category;
pub mod layout;
pub mod panel;

use category::{CATEGORIES, PanelDeps};
use layout::{
    APPLY_BUTTON_W, BUTTON_AREA_TOP, BUTTON_ROW_WIDTH, BUTTON_WIDTHS, BUTTON_Y,
    DIALOG_CLIENT_HEIGHT, DIALOG_CLIENT_WIDTH, ID_PANEL_BASE, ID_SETTINGS_APPLY, ID_SETTINGS_TREE,
    PANEL_H, PANEL_W, PANEL_X, PANEL_Y, TREE_RECT, scale_to_dpi as s,
};
use panel::{EmptyPanel, SettingsPanel, WM_SETTINGS_OPEN_CATEGORY};

/// The timer that re-evaluates whether Apply can be pressed (#3003).
const ID_TIMER_CHANGES: usize = 1;
/// Its period. Short enough that Apply follows the typing, long enough that reading every panel
/// (a few hundred `SendMessageW` and one serialization of the config) costs nothing noticeable.
const CHANGE_POLL_MS: u32 = 250;

/// Decides whether Apply can be pressed (#3003): whether the panels now write something other than
/// what they wrote when the dialog opened or at the last save.
///
/// It compares what the panels **write**, not the notifications of their controls: a notification
/// also arrives when a panel refills a field by itself, and an edit undone by hand must disable
/// Apply again. The baseline is what the untouched panels write on top of the loaded config, not
/// the loaded config itself — several panels write a default explicitly (`Some(default)` where the
/// file has nothing), which is not a change. That is also why
/// [`SettingsPanel::write_to_config`] must be side-effect free: it runs on every tick.
///
/// State outside the config (secrets, registrations, a typed but uncommitted value) comes from
/// [`SettingsPanel::has_unsaved_changes`].
struct ChangeTracker {
    /// The config the panels write on top of: the one loaded when the dialog opened, or the one
    /// saved by the last Apply. It is held, not reloaded, so that a save made elsewhere while the
    /// dialog is open is not taken for an edit. The one exception is the bookmarks: that panel
    /// writes its edits on top of the live list, so a bookmark registered from another window
    /// while the dialog is open enables Apply — and Apply then writes that live list, which is
    /// what OK would write too.
    base: AppConfig,
    baseline: serde_json::Value,
}

impl ChangeTracker {
    fn new(base: AppConfig, panels: &[Box<dyn SettingsPanel>]) -> Self {
        let baseline = Self::written(&base, panels);
        Self { base, baseline }
    }

    /// What the panels write on top of `base`, in a form compared as values (`serde_json::Value`
    /// compares maps by key, so the iteration order of a `HashMap` in the config does not matter).
    fn written(base: &AppConfig, panels: &[Box<dyn SettingsPanel>]) -> serde_json::Value {
        let mut config = base.clone();
        for p in panels {
            p.write_to_config(&mut config);
        }
        serde_json::to_value(&config).unwrap_or(serde_json::Value::Null)
    }

    fn has_unapplied_changes(&self, panels: &[Box<dyn SettingsPanel>]) -> bool {
        panels.iter().any(|p| p.has_unsaved_changes())
            || Self::written(&self.base, panels) != self.baseline
    }
}

/// Why [`save_panels`] did not save.
#[derive(Debug, PartialEq, Eq)]
enum SaveError {
    /// The panel at this index refused its unconfirmed input; it shows the reason itself.
    Refused(usize),
    /// Writing the file failed (logged); the reason, for Apply to show.
    Failed(String),
}

/// The one path that saves the settings, shared by OK and Apply (#3003). Returns the saved config.
///
/// If a panel refuses its unconfirmed input, nothing is saved (`SettingsPanel::commit_pending`).
/// Each panel then writes the values of its own controls to a freshly loaded config. Every panel
/// that touches the same config section does clone-modify-write, so the result does not depend on
/// the scan order (index order) (see the doc of `category::CATEGORIES`). Only after the file is
/// written do the panels persist what is not in it and apply their shared in-memory state
/// (`SettingsPanel::after_save`, #3002), so that the windows notified next read the saved state.
fn save_panels(
    panels: &[Box<dyn SettingsPanel>],
    store: &dyn ConfigStore,
) -> Result<AppConfig, SaveError> {
    if let Some(index) = panels.iter().position(|p| !p.commit_pending()) {
        return Err(SaveError::Refused(index));
    }
    let mut config = store.load();
    for p in panels {
        p.write_to_config(&mut config);
    }
    if let Err(e) = store.save(&config) {
        log::error!("Failed to save config: {}", e);
        return Err(SaveError::Failed(e.to_string()));
    }
    for p in panels {
        p.after_save(&config);
    }
    Ok(config)
}

/// A copy of `font` that the dialog owns (#3003).
///
/// The font the main window passes is deleted and recreated by that window when the settings
/// change (`LayoutController::apply_theme_all`). With Apply the dialog is still open at that
/// moment, and its controls would be left pointing at a deleted font.
fn copy_font(font: HFONT) -> Option<HFONT> {
    if font.is_invalid() {
        return None;
    }
    let mut logfont = LOGFONTW::default();
    let read = unsafe {
        GetObjectW(
            font.into(),
            std::mem::size_of::<LOGFONTW>() as i32,
            Some(&mut logfont as *mut LOGFONTW as *mut std::ffi::c_void),
        )
    };
    if read == 0 {
        return None;
    }
    let copy = unsafe { CreateFontIndirectW(&logfont) };
    (!copy.is_invalid()).then_some(copy)
}

struct DialogState {
    hwnd_tree: HWND,
    /// The tree nodes. The index follows `CATEGORIES` (= the panel index). Held so that the
    /// groups can be expanded and collapsed to follow the selection
    /// ([`DialogState::expand_only_root_of`]).
    tree_items: Vec<HTREEITEM>,
    /// The category panels. The index corresponds to the tree node's lParam (the panel ID).
    /// Each panel holds the HWNDs of its own controls and handles reading and writing values,
    /// repositioning, applying the font and processing commands by itself, through
    /// `SettingsPanel`.
    panels: Vec<Box<dyn SettingsPanel>>,
    current_panel: usize,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    config_store: Arc<dyn ConfigStore>,
    registered_folder_manager: Arc<RegisteredFolderManager>,
    /// The loading state of the migemo dictionary (#864). `MigemoState` is shared through an `Arc`,
    /// so a clone of it still points at the same slot the main window holds.
    migemo: crate::presentation::windows::window_state::MigemoState,
    /// Whether Apply can be pressed (#3003). `None` until the panels exist.
    changes: Option<ChangeTracker>,
    /// The state Apply was last given, so that it is enabled or disabled only when it changes.
    apply_enabled: bool,
}

impl DialogState {
    fn insert_tree_node(
        hwnd_tree: HWND,
        text: &str,
        parent: HTREEITEM,
        panel_idx: usize,
    ) -> HTREEITEM {
        unsafe {
            let mut text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let tv_item = TVITEMW {
                mask: TVIF_TEXT | TVIF_PARAM,
                pszText: windows::core::PWSTR(text_wide.as_mut_ptr()),
                cchTextMax: text_wide.len() as i32,
                lParam: LPARAM(panel_idx as isize),
                ..Default::default()
            };
            let mut insert_struct = TVINSERTSTRUCTW {
                hParent: parent,
                hInsertAfter: TVI_LAST,
                Anonymous: TVINSERTSTRUCTW_0 { item: tv_item },
            };
            let result = SendMessageW(
                hwnd_tree,
                TVM_INSERTITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut insert_struct as *mut _ as isize)),
            );
            HTREEITEM(result.0)
        }
    }

    /// The scaled position and size of every panel container (#3004). Creation and the DPI change
    /// both take it from here, so the two cannot place the panels differently.
    fn panel_rect(dpi: u32) -> (i32, i32, i32, i32) {
        (
            s(PANEL_X, dpi),
            s(PANEL_Y, dpi),
            s(PANEL_W, dpi),
            s(PANEL_H, dpi),
        )
    }

    /// Creates one container for a category panel.
    ///
    /// **This is the only place that creates a container.** `hosts_controls()` is the key: without
    /// it the controls inside the panel do not become candidates of `GetNextDlgTabItem` even when
    /// they have `WS_TABSTOP`, and Tab only goes back and forth between OK and Cancel (#1681). It
    /// is not a forgotten flag but a problem of the reachability route, so checking the styles one
    /// by one does not reveal it — `the_controls_inside_a_panel_container_join_the_tab_cycle`
    /// binds it with real HWNDs.
    ///
    /// `rect` is the scaled position and size. `visible` is true only for the category that is
    /// visible at startup; later switches are done by `ShowWindow` in `switch_panel`.
    fn create_panel_container(
        window: HWND,
        dpi: u32,
        panel_id: i32,
        rect: (i32, i32, i32, i32),
        visible: bool,
    ) -> anyhow::Result<HWND> {
        let style = if visible {
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS
        } else {
            WS_CHILD | WS_CLIPSIBLINGS
        };

        ControlBuilder::new(window, dpi)
            .hosts_controls()
            .style(style)
            .rect_raw(rect.0, rect.1, rect.2, rect.3)
            .id(panel_id)
            .build()
    }

    /// Expands only the group that the node at `index` belongs to and collapses the other groups
    /// (#2589).
    ///
    /// Expanding every group makes more rows than fit in the tree (height ~446px).
    /// Collapsing them shows the 14 root rows at once. The group of `index` itself is not
    /// collapsed, so the selected row is never hidden from the tree (collapsing a node that
    /// contains the selection moves the selection to its parent, and `TVN_SELCHANGED` is sent once
    /// more).
    ///
    /// `TVN_ITEMEXPANDING` / `TVN_ITEMEXPANDED`, sent by the expanding and collapsing, arrive
    /// inside this call while the state is borrowed, so `try_borrow_mut` in `dialog_wnd_proc`
    /// fails and they fall to the default handling (= the expanding or collapsing is allowed).
    ///
    /// It is called from a selection change only when the node was selected with the mouse
    /// ([`reshapes_tree`]).
    fn expand_only_root_of(hwnd_tree: HWND, tree_items: &[HTREEITEM], index: usize) {
        let open = category::root_of(index);
        for (i, (spec, item)) in CATEGORIES.iter().zip(tree_items).enumerate() {
            if spec.parent.is_some() {
                continue;
            }
            let action = if i == open { TVE_EXPAND } else { TVE_COLLAPSE };
            unsafe {
                SendMessageW(
                    hwnd_tree,
                    TVM_EXPAND,
                    Some(WPARAM(action.0 as usize)),
                    Some(LPARAM(item.0)),
                );
            }
        }
    }

    /// Creates the Apply button (#3003), disabled: nothing has changed yet when the dialog opens.
    ///
    /// **This is the only place that creates it** (the keyboard tests build it through here too,
    /// in `PanelHost`). It is created after OK / Cancel and joins their arrow-key group, so the Tab
    /// order is tree → panel → OK → Cancel → Apply, as in a property sheet.
    pub(super) fn create_apply_button(
        window: HWND,
        x: i32,
        y: i32,
        h_font: HFONT,
        dpi: u32,
    ) -> anyhow::Result<HWND> {
        let button = ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("settings-apply"))
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE | WS_DISABLED)
            .rect_raw(x, y, s(APPLY_BUTTON_W, dpi), s(BUTTON_HEIGHT, dpi))
            .id(ID_SETTINGS_APPLY)
            .build()?;
        DialogHelper::apply_font_to_controls(window, &[ID_SETTINGS_APPLY], h_font);
        Ok(button)
    }

    /// Creates the tree and each category panel.
    /// Returns: (the HWND of the tree, the tree nodes in index order, the panels in index order,
    /// the config the panels were filled from).
    #[allow(clippy::type_complexity)]
    fn create_controls(
        window: HWND,
        h_font: HFONT,
        dpi: u32,
        config_store: &Arc<dyn ConfigStore>,
        registered_folder_manager: &Arc<RegisteredFolderManager>,
        migemo: &crate::presentation::windows::window_state::MigemoState,
    ) -> anyhow::Result<(HWND, Vec<HTREEITEM>, Vec<Box<dyn SettingsPanel>>, AppConfig)> {
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TREEVIEW_CLASSES | ICC_UPDOWN_CLASS,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        let tree_style_val = WINDOW_STYLE(
            WS_CHILD.0
                | WS_VISIBLE.0
                | WS_BORDER.0
                | WS_CLIPSIBLINGS.0
                | TVS_HASBUTTONS
                | TVS_LINESATROOT
                | TVS_SHOWSELALWAYS,
        );

        let hwnd_tree = ControlBuilder::new(window, dpi)
            .class(WC_TREEVIEWW)
            .style(tree_style_val)
            .rect(TREE_RECT.0, TREE_RECT.1, TREE_RECT.2, TREE_RECT.3)
            .id(ID_SETTINGS_TREE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &[ID_SETTINGS_TREE], h_font);

        let (right_x, right_y, right_w, right_h) = Self::panel_rect(dpi);

        // From here on, just scanning the category definitions (`CATEGORIES` in category.rs)
        // produces the containers, tree nodes and panels. The index (= the tree node's lParam =
        // the panel ID) is the order of `CATEGORIES` itself.
        let mut containers: Vec<HWND> = Vec::with_capacity(CATEGORIES.len());
        for i in 0..CATEGORIES.len() {
            // The panel of the first category is the one visible at startup (it matches the
            // initial value of `current_panel`).
            containers.push(Self::create_panel_container(
                window,
                dpi,
                ID_PANEL_BASE + i as i32,
                (right_x, right_y, right_w, right_h),
                i == 0,
            )?);
        }

        // Insert the tree nodes. A parent is always defined before its children in `CATEGORIES`
        // (guaranteed by `category::tests::parent_ids_exist_and_precede_children`), so the parent
        // `HTREEITEM` can be looked up among those already inserted.
        let mut items: Vec<(&'static str, HTREEITEM)> = Vec::with_capacity(CATEGORIES.len());
        for (i, spec) in CATEGORIES.iter().enumerate() {
            let parent = spec
                .parent
                .and_then(|parent_id| {
                    items
                        .iter()
                        .find(|(id, _)| *id == parent_id)
                        .map(|(_, item)| *item)
                })
                .unwrap_or(TVI_ROOT);
            // The display name is looked up by a key decided at run time, so it uses `tr`, not
            // `fl!` (which requires a literal).
            let item = Self::insert_tree_node(
                hwnd_tree,
                &crate::infrastructure::i18n::tr(spec.i18n_key),
                parent,
                i,
            );
            items.push((spec.id, item));
        }

        let tree_items: Vec<HTREEITEM> = items.iter().map(|(_, item)| *item).collect();
        // Only the group of the initial selection (index 0) is left open. After that, `on_message`
        // expands and collapses the groups to follow the selection changes.
        Self::expand_only_root_of(hwnd_tree, &tree_items, 0);
        unsafe {
            // The initial selection is the first category (index 0 = the panel visible at
            // startup).
            if let Some((_, first)) = items.first() {
                SendMessageW(
                    hwnd_tree,
                    TVM_SELECTITEM,
                    Some(WPARAM(TVGN_CARET as usize)),
                    Some(LPARAM(first.0)),
                );
            }
        }

        let config = config_store.load();
        let deps = PanelDeps {
            config: &config,
            registered_folder_manager,
            migemo,
        };

        // The panels are lined up in the index order that matches the tree node's lParam (= the
        // panel ID). A parent category that only groups and has no controls gets an EmptyPanel.
        let mut panels: Vec<Box<dyn SettingsPanel>> = Vec::with_capacity(CATEGORIES.len());
        for (spec, container) in CATEGORIES.iter().zip(containers) {
            panels.push(match spec.make_panel {
                Some(make) => make(container, h_font, dpi, &deps)?,
                None => Box::new(EmptyPanel::new(container)),
            });
        }

        let btn_xs =
            DialogHelper::right_aligned_button_xs(s(BUTTON_ROW_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
        DialogHelper::create_ok_cancel_buttons(
            window,
            btn_xs[0],
            s(BUTTON_Y, dpi),
            btn_xs[1],
            s(BUTTON_Y, dpi),
            h_font,
            dpi,
        )?;
        Self::create_apply_button(window, btn_xs[2], s(BUTTON_Y, dpi), h_font, dpi)?;

        Ok((hwnd_tree, tree_items, panels, config))
    }

    /// Moves to the category at `index` at the request of a panel
    /// ([`WM_SETTINGS_OPEN_CATEGORY`]) (#2809).
    ///
    /// The `TVN_SELCHANGED` that `TVM_SELECTITEM` sends synchronously arrives inside this call
    /// while the state is borrowed, so `try_borrow_mut` in `dialog_wnd_proc` fails and it falls to
    /// the default handling — **the panel switch cannot be left to the notification**, so it is
    /// done here directly. The expanding and collapsing is done first for the same reason.
    ///
    /// The button that made the request sits on the panel that is about to be hidden, and it
    /// becomes invisible while holding the focus. The keyboard would have nowhere to go, so the
    /// focus is moved to the tree.
    fn open_category(&mut self, index: usize) {
        let Some(item) = self.tree_items.get(index).copied() else {
            return;
        };
        Self::expand_only_root_of(self.hwnd_tree, &self.tree_items, index);
        unsafe {
            SendMessageW(
                self.hwnd_tree,
                TVM_SELECTITEM,
                Some(WPARAM(TVGN_CARET as usize)),
                Some(LPARAM(item.0)),
            );
        }
        self.switch_panel(index);
        unsafe {
            let _ = SetFocus(Some(self.hwnd_tree));
        }
    }

    /// Saves through [`save_panels`] and tells every window. A refusal opens the panel that
    /// refused.
    fn save(&mut self) -> Result<AppConfig, SaveError> {
        let result = save_panels(&self.panels, self.config_store.as_ref());
        match &result {
            Ok(_) => {
                // To all windows (#798). Applying the theme, the pane layout and the sort is each
                // window's own job, so sending to the one parent window would leave the other
                // windows on the old settings until a restart.
                crate::presentation::windows::window_registry::broadcast(|| {
                    crate::presentation::windows::main_window::app_message::AppMessage::SettingsChanged
                });
            }
            Err(SaveError::Refused(index)) => self.open_category(*index),
            Err(SaveError::Failed(_)) => {}
        }
        result
    }

    /// Apply (#3003): saves and applies without closing. What was applied becomes the new
    /// baseline, so a later Cancel discards only what changed after it.
    ///
    /// A failed write is shown here: the dialog stays open with Apply still enabled, and without a
    /// message pressing it would look like doing nothing (OK closes, as it always has, with the
    /// failure only in the log).
    fn apply(&mut self, window: HWND) {
        match self.save() {
            Ok(saved) => {
                self.changes = Some(ChangeTracker::new(saved, &self.panels));
                self.refresh_apply(window);
            }
            Err(SaveError::Failed(message)) => DialogHelper::show_error_message(
                window,
                &crate::fl!("dialog-settings-title"),
                &crate::fl!("settings-apply-failed", message = message),
            ),
            Err(SaveError::Refused(_)) => {}
        }
    }

    /// Enables Apply exactly when there is an unapplied change (#3003).
    fn refresh_apply(&mut self, window: HWND) {
        let Some(changes) = &self.changes else {
            return;
        };
        let enable = changes.has_unapplied_changes(&self.panels);
        if enable == self.apply_enabled {
            return;
        }
        self.apply_enabled = enable;
        let Ok(apply) = (unsafe { GetDlgItem(Some(window), ID_SETTINGS_APPLY) }) else {
            return;
        };
        unsafe {
            // Disabling the focused button would leave the keyboard nowhere to go (it was pressed,
            // so it holds the focus), so the focus moves to OK first.
            if !enable
                && GetFocus() == apply
                && let Ok(ok) = GetDlgItem(Some(window), const_id::ID_OK)
            {
                let _ = SetFocus(Some(ok));
            }
            let _ = EnableWindow(apply, enable);
        }
    }

    fn switch_panel(&mut self, new_idx: usize) {
        if new_idx == self.current_panel || new_idx >= self.panels.len() {
            return;
        }
        unsafe {
            let _ = ShowWindow(self.panels[self.current_panel].container(), SW_HIDE);
            let _ = ShowWindow(self.panels[new_idx].container(), SW_SHOW);
        }
        self.current_panel = new_idx;
    }

    /// The subclass procedure of a category panel that has buttons.
    ///
    /// The `WM_COMMAND` of a child button reaches the container (the panel), but the dialog itself
    /// handles the commands, so it is forwarded there. Without the forwarding, pressing the button
    /// does nothing.
    unsafe extern "system" fn panel_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let old_proc = unsafe { GetPropW(window, w!("panel_old_proc")).0 as isize };

        if message == WM_COMMAND
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            let _ = unsafe { SendMessageW(parent, WM_COMMAND, Some(wparam), Some(lparam)) };
            return LRESULT(0);
        }

        // Only the selection change of a ListView (#1409) is also reported to the dialog itself. It
        // is not intercepted, and is passed on as is to the container's default handling (the
        // theme subclass and so on) — so as not to swallow a notification whose return value
        // matters.
        if message == WM_NOTIFY
            && lparam.0 != 0
            && unsafe { (*(lparam.0 as *const NMHDR)).code } == LVN_ITEMCHANGED
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            let _ = unsafe { SendMessageW(parent, WM_NOTIFY, Some(wparam), Some(lparam)) };
        }

        unsafe {
            CallWindowProcW(
                Some(std::mem::transmute::<
                    isize,
                    unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                >(old_proc)),
                window,
                message,
                wparam,
                lparam,
            )
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        match Self::create_controls(
            window,
            self.h_font,
            self.dpi,
            &self.config_store.clone(),
            &self.registered_folder_manager.clone(),
            &self.migemo.clone(),
        ) {
            Ok((hwnd_tree, tree_items, panels, config)) => {
                self.hwnd_tree = hwnd_tree;
                self.tree_items = tree_items;
                self.changes = Some(ChangeTracker::new(config, &panels));
                self.panels = panels;
                unsafe {
                    SetTimer(Some(window), ID_TIMER_CHANGES, CHANGE_POLL_MS, None);
                }

                // Panels that have buttons (adding, deleting and reordering bookmarks, the
                // "Browse..." of the viewer) are subclassed so that the WM_COMMAND inside the panel
                // is forwarded to the dialog itself. The targets are decided by each panel's own
                // declaration (`forwards_commands`), not by hard-coded indexes — so that there is
                // one place to fix when a panel is added (#855). Properties are independent per
                // window, so the same name can be reused.
                for panel in self.panels.iter().filter(|p| p.forwards_commands()) {
                    let container = panel.container();
                    let old_proc = unsafe {
                        SetWindowLongPtrW(
                            container,
                            GWLP_WNDPROC,
                            Self::panel_subclass_proc as *const () as usize as isize,
                        )
                    };
                    unsafe {
                        let _ = SetPropW(
                            container,
                            w!("panel_old_proc"),
                            Some(HANDLE(old_proc as *mut _)),
                        );
                    }
                }
            }
            Err(e) => {
                log::error!("{}", e);
                return LRESULT(-1);
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_SETTINGS_OPEN_CATEGORY {
            self.open_category(wparam.0);
            return Some(LRESULT(0));
        }
        // While a panel runs a modal loop of its own (a picker, an editor), the state is borrowed
        // and the tick falls to the default handling; the next one after it closes catches up.
        if message == WM_TIMER && wparam.0 == ID_TIMER_CHANGES {
            self.refresh_apply(window);
            return Some(LRESULT(0));
        }
        if message == WM_NOTIFY {
            let nmhdr = lparam.0 as *const NMHDR;
            if nmhdr.is_null() {
                return None;
            }
            let code = unsafe { (*nmhdr).code };
            if code == TVN_SELCHANGEDW {
                let nm_tree = lparam.0 as *const NMTREEVIEWW;
                if !nm_tree.is_null() {
                    let panel_idx = unsafe { (*nm_tree).itemNew.lParam.0 as usize };
                    self.switch_panel(panel_idx);
                    if reshapes_tree(unsafe { (*nm_tree).action }) {
                        Self::expand_only_root_of(self.hwnd_tree, &self.tree_items, panel_idx);
                    }
                }
                return Some(LRESULT(0));
            }
            // The selection change forwarded from a panel's ListView (#1409;
            // `panel_subclass_proc`).
            if code == LVN_ITEMCHANGED {
                let id = unsafe { (*nmhdr).idFrom } as i32;
                for p in &self.panels {
                    if p.on_list_item_changed(window, id) {
                        break;
                    }
                }
                return Some(LRESULT(0));
            }
        }
        None
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        if id == const_id::ID_OK {
            // A refusal keeps the dialog open on the panel that refused; a failed write closes it
            // as before (the failure is logged).
            if !matches!(self.save(), Err(SaveError::Refused(_))) {
                DialogHelper::restore_parent_and_close(window);
            }
        } else if id == ID_SETTINGS_APPLY {
            // Only while it is enabled: a `BM_CLICK` or `WM_COMMAND` sent to a disabled button
            // still arrives here, and would save with nothing to apply.
            if self.apply_enabled {
                self.apply(window);
            }
        } else if id == const_id::ID_CANCEL {
            // Discards only what changed after the last Apply: what was applied is saved.
            DialogHelper::restore_parent_and_close(window);
        } else {
            // Delegate the panel-specific commands, such as the buttons of the bookmarks panel.
            // The notification code is passed on as is — dropping it here would leave the hole
            // that was closed in the common handler (#1946) exactly as it was one level below, in
            // the panel.
            for p in &self.panels {
                if p.on_command(window, id, code) {
                    break;
                }
            }
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[
                    ID_SETTINGS_TREE,
                    const_id::ID_OK,
                    const_id::ID_CANCEL,
                    ID_SETTINGS_APPLY,
                ],
                new_font,
            );
            for p in &self.panels {
                p.apply_font(new_font);
            }
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.hwnd_tree,
                None,
                s(TREE_RECT.0, dpi),
                s(TREE_RECT.1, dpi),
                s(TREE_RECT.2, dpi),
                s(TREE_RECT.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        let (right_x, right_y, right_w, right_h) = Self::panel_rect(dpi);
        for p in &self.panels {
            unsafe {
                let _ = SetWindowPos(
                    p.container(),
                    None,
                    right_x,
                    right_y,
                    right_w,
                    right_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            p.reposition(dpi);
        }

        let btn_xs =
            DialogHelper::right_aligned_button_xs(s(BUTTON_ROW_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
        unsafe {
            for ((btn_id, x), width) in [const_id::ID_OK, const_id::ID_CANCEL, ID_SETTINGS_APPLY]
                .into_iter()
                .zip(btn_xs)
                .zip(BUTTON_WIDTHS)
            {
                if let Ok(ctrl) = GetDlgItem(Some(window), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, dpi),
                        s(width, dpi),
                        s(BUTTON_HEIGHT, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        unsafe {
            let _ = KillTimer(Some(window), ID_TIMER_CHANGES);
        }
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

pub struct SettingsDialog {
    parent: HWND,
    config_store: Arc<dyn ConfigStore>,
    registered_folder_manager: Arc<RegisteredFolderManager>,
    migemo: crate::presentation::windows::window_state::MigemoState,
}

impl SettingsDialog {
    pub fn new(
        parent: HWND,
        config_store: Arc<dyn ConfigStore>,
        registered_folder_manager: Arc<RegisteredFolderManager>,
        migemo: crate::presentation::windows::window_state::MigemoState,
    ) -> Self {
        Self {
            parent,
            config_store,
            registered_folder_manager,
            migemo,
        }
    }

    pub fn show(&self, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerSettingsDialog");
        let title_str = crate::fl!("dialog-settings-title");

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        // The dialog draws with a font of its own (`copy_font`). If the handle cannot be copied, a
        // dialog font is made for the DPI; only if that fails too is the passed handle used.
        let owned_font = copy_font(h_font).or_else(|| DialogHelper::create_dialog_font(dpi));

        let state = Rc::new(RefCell::new(DialogState {
            hwnd_tree: HWND(null_mut()),
            tree_items: Vec::new(),
            panels: Vec::new(),
            current_panel: 0,
            h_font: owned_font.unwrap_or(h_font),
            owned_font,
            dpi,
            config_store: self.config_store.clone(),
            registered_folder_manager: self.registered_folder_manager.clone(),
            migemo: self.migemo.clone(),
            changes: None,
            apply_enabled: false,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name,
            title: &title_str,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        let _ = unsafe { Rc::from_raw(state_ptr) };

        Ok(())
    }
}

/// The selection changes that redo the expanding and collapsing of the groups (#2589). **Only when
/// the node was selected with the mouse.**
///
/// - `TVC_UNKNOWN` also arrives when the user collapses the group that contains the selection with
///   [-] (the control moves the selection to the parent). Expanding again here would send the
///   opposite `TVM_EXPAND`, nested, in the middle of the collapsing, and the group that was just
///   collapsed would open again.
/// - If `TVC_BYKEYBOARD` expanded and collapsed, the moment ↑ moved to the heading of the previous
///   group it would open, and the next ↑ would jump to the heading above it, so ↑ alone could
///   never stop on a child of the previous group. With the keyboard, the groups are expanded and
///   collapsed with the standard TreeView ← / →.
fn reshapes_tree(action: NM_TREEVIEW_ACTION) -> bool {
    action == TVC_BYMOUSE
}

#[cfg(test)]
mod tests {
    use super::*;
    use panel::test_support::PanelHost;

    /// The expanding and collapsing is redone only when the node was selected with the mouse. If
    /// the keyboard or the move that accompanies a collapse (`TVC_UNKNOWN`) triggered it, ↑ could
    /// not stop on a child of the previous group, and a collapsed group would open again (#2589).
    #[test]
    fn only_a_mouse_click_reshapes_the_tree() {
        use windows::Win32::UI::Controls::{TVC_BYKEYBOARD, TVC_UNKNOWN};
        assert!(reshapes_tree(TVC_BYMOUSE));
        assert!(!reshapes_tree(TVC_BYKEYBOARD));
        assert!(!reshapes_tree(TVC_UNKNOWN));
    }

    /// In a real TreeView, only the group of the selected node opens and the other groups are
    /// collapsed (#2589).
    ///
    /// A pure-function test of `root_of` alone would pass even if the root were mistaken and the
    /// expanding or collapsing were sent to the wrong target, or if a collapse were forgotten. The
    /// expanded state is read from `TVIS_EXPANDED` through `TVM_GETITEMSTATE`.
    #[test]
    fn only_the_group_of_the_selected_node_stays_expanded() {
        use windows::Win32::UI::Controls::{TVIS_EXPANDED, TVM_GETITEMSTATE};

        unsafe {
            let _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TREEVIEW_CLASSES,
            });
        }
        let host = PanelHost::visible();
        let tree = host.add_control(WC_TREEVIEWW, ID_PROBE);

        let mut items: Vec<HTREEITEM> = Vec::with_capacity(CATEGORIES.len());
        for (i, spec) in CATEGORIES.iter().enumerate() {
            let parent = spec
                .parent
                .and_then(|p| CATEGORIES.iter().position(|c| c.id == p))
                .map_or(TVI_ROOT, |pos| items[pos]);
            items.push(DialogState::insert_tree_node(tree, spec.id, parent, i));
        }
        let expanded_roots = || -> Vec<&str> {
            CATEGORIES
                .iter()
                .zip(&items)
                .filter(|(spec, item)| {
                    spec.parent.is_none()
                        && unsafe {
                            SendMessageW(
                                tree,
                                TVM_GETITEMSTATE,
                                Some(WPARAM(item.0 as usize)),
                                Some(LPARAM(TVIS_EXPANDED.0 as isize)),
                            )
                        }
                        .0 as u32
                            & TVIS_EXPANDED.0
                            != 0
                })
                .map(|(spec, _)| spec.id)
                .collect()
        };
        let index_of = |id: &str| CATEGORIES.iter().position(|c| c.id == id).unwrap();

        DialogState::expand_only_root_of(tree, &items, 0);
        assert_eq!(expanded_roots(), ["general"], "initial display");

        DialogState::expand_only_root_of(tree, &items, index_of("layout"));
        assert_eq!(expanded_roots(), ["view"], "a leaf opens only its group");

        DialogState::expand_only_root_of(tree, &items, index_of("customize"));
        assert_eq!(expanded_roots(), ["customize"], "a group opens only itself");
    }

    /// A panel for the Apply tests (#3003). It writes one config value, can write a default
    /// explicitly, can report state outside the config, can refuse, and counts its `after_save`.
    #[derive(Default)]
    struct Fake {
        toolbar: std::cell::Cell<bool>,
        explicit_default: bool,
        outside: std::cell::Cell<bool>,
        refuse: std::cell::Cell<bool>,
        saves: std::cell::Cell<u32>,
    }

    struct FakePanel(Rc<Fake>);

    impl SettingsPanel for FakePanel {
        fn container(&self) -> HWND {
            HWND::default()
        }
        fn write_to_config(&self, config: &mut AppConfig) {
            config.window.show_toolbar = self.0.toolbar.get();
            if self.0.explicit_default {
                config.google_drive.get_or_insert_with(Default::default);
            }
        }
        fn commit_pending(&self) -> bool {
            !self.0.refuse.get()
        }
        fn after_save(&self, _saved: &AppConfig) {
            self.0.saves.set(self.0.saves.get() + 1);
            self.0.outside.set(false);
        }
        fn has_unsaved_changes(&self) -> bool {
            self.0.outside.get()
        }
    }

    /// One fake panel, returned with the handle the test drives it by. Its value starts as the
    /// default config's, so an untouched panel writes nothing new.
    fn fake_panels(explicit_default: bool) -> (Rc<Fake>, Vec<Box<dyn SettingsPanel>>) {
        let fake = Rc::new(Fake {
            toolbar: std::cell::Cell::new(AppConfig::default().window.show_toolbar),
            explicit_default,
            ..Default::default()
        });
        let panels: Vec<Box<dyn SettingsPanel>> = vec![Box::new(FakePanel(fake.clone()))];
        (fake, panels)
    }

    /// A panel that writes only what differs from its own baseline and moves that baseline on
    /// save — the shape of the language, key binding, command bar and config list panels.
    struct DiffPanel {
        value: std::cell::RefCell<String>,
        baseline: std::cell::RefCell<String>,
    }

    impl SettingsPanel for DiffPanel {
        fn container(&self) -> HWND {
            HWND::default()
        }
        fn write_to_config(&self, config: &mut AppConfig) {
            if *self.value.borrow() != *self.baseline.borrow() {
                config.language = Some(self.value.borrow().clone());
            }
        }
        fn after_save(&self, _saved: &AppConfig) {
            *self.baseline.borrow_mut() = self.value.borrow().clone();
        }
    }

    /// Apply, then back to the value the dialog opened with, then OK: the file ends with the
    /// opened value, not the applied one. A panel that writes only differences from the value it
    /// opened with would write nothing on the way back, and the applied value would stay.
    #[test]
    fn returning_to_the_opened_value_after_apply_is_saved() {
        let store = MemoryStore::default();
        let panel = Rc::new(DiffPanel {
            value: std::cell::RefCell::new("ja".into()),
            baseline: std::cell::RefCell::new("ja".into()),
        });
        struct Shared(Rc<DiffPanel>);
        impl SettingsPanel for Shared {
            fn container(&self) -> HWND {
                HWND::default()
            }
            fn write_to_config(&self, config: &mut AppConfig) {
                self.0.write_to_config(config);
            }
            fn after_save(&self, saved: &AppConfig) {
                self.0.after_save(saved);
            }
        }
        let panels: Vec<Box<dyn SettingsPanel>> = vec![Box::new(Shared(panel.clone()))];
        let tracker = ChangeTracker::new(store.load(), &panels);

        *panel.value.borrow_mut() = "de".into();
        assert!(tracker.has_unapplied_changes(&panels));
        let saved = save_panels(&panels, &store).expect("Apply fails");
        assert_eq!(store.load().language.as_deref(), Some("de"));
        let tracker = ChangeTracker::new(saved, &panels);
        assert!(!tracker.has_unapplied_changes(&panels), "after Apply");

        *panel.value.borrow_mut() = "ja".into();
        assert!(
            tracker.has_unapplied_changes(&panels),
            "back to the opened value"
        );
        save_panels(&panels, &store).expect("OK fails");
        assert_eq!(store.load().language.as_deref(), Some("ja"));
    }

    /// A config store in memory that counts its saves.
    #[derive(Default)]
    struct MemoryStore(std::sync::Mutex<(AppConfig, u32)>);

    impl ConfigStore for MemoryStore {
        fn load(&self) -> AppConfig {
            self.0.lock().unwrap().0.clone()
        }
        fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            let mut slot = self.0.lock().unwrap();
            *slot = (config.clone(), slot.1 + 1);
            Ok(())
        }
    }

    impl MemoryStore {
        fn saves(&self) -> u32 {
            self.0.lock().unwrap().1
        }
        fn toolbar(&self) -> bool {
            self.0.lock().unwrap().0.window.show_toolbar
        }
    }

    /// The comparison serializes the whole config. If that failed, both sides would be `Null` and
    /// Apply would never be enabled, silently.
    #[test]
    fn the_config_serializes_for_the_change_comparison() {
        assert_ne!(
            ChangeTracker::written(&AppConfig::default(), &[]),
            serde_json::Value::Null
        );
    }

    /// Apply is enabled by an edit and disabled again when the edit is undone by hand (#3003).
    #[test]
    fn apply_follows_an_edit_and_its_undo() {
        let (fake, panels) = fake_panels(false);
        let tracker = ChangeTracker::new(AppConfig::default(), &panels);
        assert!(!tracker.has_unapplied_changes(&panels), "untouched");

        let original = fake.toolbar.get();
        fake.toolbar.set(!original);
        assert!(tracker.has_unapplied_changes(&panels), "edited");
        fake.toolbar.set(original);
        assert!(!tracker.has_unapplied_changes(&panels), "undone");
    }

    /// A panel that writes a default the file did not have (`Some(default)` for `None`) has not
    /// changed anything: the baseline is what the untouched panels write, not the loaded file.
    #[test]
    fn writing_a_default_explicitly_is_not_a_change() {
        let (_fake, panels) = fake_panels(true);
        assert!(AppConfig::default().google_drive.is_none());
        let tracker = ChangeTracker::new(AppConfig::default(), &panels);
        assert!(!tracker.has_unapplied_changes(&panels));
    }

    /// State that the config does not show (a secret, a registration) enables Apply too.
    #[test]
    fn state_outside_the_config_enables_apply() {
        let (fake, panels) = fake_panels(false);
        let tracker = ChangeTracker::new(AppConfig::default(), &panels);
        fake.outside.set(true);
        assert!(tracker.has_unapplied_changes(&panels));
    }

    /// Apply saves through the same path as OK and makes the saved values the baseline, so Apply
    /// is disabled after it, and a later Cancel (nothing more is saved) keeps the applied value.
    #[test]
    fn applying_saves_and_moves_the_baseline() {
        let store = MemoryStore::default();
        let (fake, panels) = fake_panels(false);
        let applied = !fake.toolbar.get();
        fake.toolbar.set(applied);
        fake.outside.set(true);

        let saved = save_panels(&panels, &store).expect("the save fails");
        assert_eq!(store.saves(), 1);
        assert_eq!(store.toolbar(), applied);
        assert_eq!(fake.saves.get(), 1, "after_save runs once");

        let tracker = ChangeTracker::new(saved, &panels);
        assert!(!tracker.has_unapplied_changes(&panels), "after Apply");

        // An edit after Apply, then Cancel: nothing more is saved, the applied value stays.
        fake.toolbar.set(!applied);
        assert!(tracker.has_unapplied_changes(&panels), "edited after Apply");
        assert_eq!(store.saves(), 1);
        assert_eq!(store.toolbar(), applied);
    }

    /// A panel that refuses its unconfirmed input stops the save before anything is written.
    #[test]
    fn a_refusal_saves_nothing() {
        let store = MemoryStore::default();
        let (fake, panels) = fake_panels(false);
        fake.refuse.set(true);
        assert_eq!(
            save_panels(&panels, &store).err(),
            Some(SaveError::Refused(0))
        );
        assert_eq!(store.saves(), 0);
        assert_eq!(fake.saves.get(), 0);
    }

    /// The dialog's font survives the main window deleting the one it passed (#3003): with Apply
    /// the dialog is still open when `apply_theme_all` deletes and recreates that font.
    #[test]
    fn the_dialog_font_outlives_the_passed_one() {
        let passed = DialogHelper::create_dialog_font(96).expect("cannot create a font");
        let copy = copy_font(passed).expect("cannot copy the font");
        assert_ne!(copy, passed);
        unsafe {
            let _ = DeleteObject(passed.into());
        }
        let mut logfont = LOGFONTW::default();
        let read = unsafe {
            GetObjectW(
                copy.into(),
                std::mem::size_of::<LOGFONTW>() as i32,
                Some(&mut logfont as *mut LOGFONTW as *mut std::ffi::c_void),
            )
        };
        assert_ne!(read, 0, "the copy was deleted with the passed font");
        unsafe {
            let _ = DeleteObject(copy.into());
        }
        assert_eq!(copy_font(HFONT::default()), None);
    }

    /// Apply joins the arrow-key group of OK / Cancel once it is enabled, and is skipped while it
    /// is disabled (#3003).
    #[test]
    fn apply_joins_the_button_row_group_when_enabled() {
        let host = PanelHost::visible();
        assert_eq!(
            host.next_group_item(host.cancel()),
            host.ok(),
            "a disabled Apply is skipped"
        );
        unsafe {
            let _ = EnableWindow(host.apply(), true);
        }
        assert_eq!(host.next_group_item(host.cancel()), host.apply());
        assert_eq!(host.next_group_item(host.apply()), host.ok());
        assert_eq!(host.next_tab_item(host.cancel()), host.apply(), "Tab");
    }

    /// The id for looking up a control inside the panel (an arbitrary value unrelated to the real
    /// panels; it must not overlap the `ID_OK` / `ID_CANCEL` of the button row that `PanelHost`
    /// builds).
    const ID_PROBE: i32 = 9001;

    /// #1681: The controls inside a panel join the Tab cycle.
    ///
    /// What it measures is **reachability, not the style bits** — the children had `WS_TABSTOP`
    /// even when the flag was missing, so a check that looks at the bits one by one passes.
    #[test]
    fn the_controls_inside_a_panel_container_join_the_tab_cycle() {
        let host = PanelHost::visible();
        let control = host.add_control(w!("BUTTON"), ID_PROBE);

        assert_eq!(
            host.next_tab_item(host.start()),
            control,
            "Tab does not reach the control inside the panel"
        );
    }

    /// The controls of a hidden category do not mix into the cycle. `switch_panel` calls
    /// `ShowWindow` on the container as a whole, so it relies directly on the property that
    /// **the cycle does not descend into an invisible container**. Since it relies on it, the
    /// property itself is pinned.
    #[test]
    fn a_hidden_panel_keeps_its_controls_out_of_the_cycle() {
        let host = PanelHost::hidden();
        let control = host.add_control(w!("BUTTON"), ID_PROBE);

        let next = host.next_tab_item(host.start());
        assert_ne!(
            next, control,
            "a control of the hidden panel is in the cycle"
        );
        assert_eq!(
            next,
            host.ok(),
            "the cycle does not skip the container and go to the button row"
        );
    }

    /// #1697: The panel's group does not extend to the button row.
    ///
    /// If it extended past the container, the Down arrow from the last control of the panel would
    /// get out to OK (the measurement in the Issue went further from there, to Cancel and the
    /// category tree).
    #[test]
    fn the_arrow_key_cycle_does_not_reach_the_button_row_from_a_panel() {
        let host = PanelHost::visible();
        let control = host.add_control(w!("BUTTON"), ID_PROBE);

        assert_eq!(
            host.next_group_item(control),
            control,
            "an arrow key gets out from a control inside the panel to the button row"
        );
        assert_eq!(
            host.next_group_item(host.ok()),
            host.cancel(),
            "inside the button row, an arrow key moves to the neighbor"
        );
        assert_eq!(
            host.next_group_item(host.cancel()),
            host.ok(),
            "does not wrap from the button row to the start (the group extends to the panel side)"
        );
    }

    /// #1697: The job of closing a group **also lies outside the panel**.
    ///
    /// If the end of a panel is a radio group, there is no following control inside the panel to
    /// close the group. In the measurement, without the `WS_GROUP` on the OK side the group
    /// extended past the container to OK — **closing the start of the panel is not enough**. It
    /// holds because the button row is also closed by the builder's default.
    #[test]
    fn a_radio_group_at_the_end_of_a_panel_is_closed_by_the_button_row() {
        let host = PanelHost::visible();
        let first = host.add_control(w!("BUTTON"), ID_PROBE);
        let member = host.add_group_member(w!("BUTTON"), ID_PROBE + 1);

        assert_eq!(
            host.next_group_item(member),
            first,
            "the radio group at the end extends to the button row"
        );
    }
}
