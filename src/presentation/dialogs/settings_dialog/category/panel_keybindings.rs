//! The "Customize > Key bindings" panel (#1409). It checks, adds, deletes and resets to the
//! default the bindings of each command.
//!
//! The upper list (ListView) lines up the commands, their current keys and their default keys,
//! and the keys of the selected command appear one per row in the lower list. Adding one entry is
//! done with [`KeybindingEditDialog`].
//!
//! All edits are applied to a [`KeymapDraft`], and written back to `[keybindings]` when OK is
//! pressed. **If nothing was changed, nothing is written back** — so that a hand-written
//! `[keybindings]` (comments, order, lines that have no effect) is not reformatted and broken.
//! When something was changed, it is rebuilt from the difference against the default, so
//! hand-written lines that had no effect to begin with (such as unknown command names) do not
//! remain. The saved bindings take effect without a restart (`SettingsChanged` →
//! `binding::reload_from_config`).
//!
//! **The rows of user-defined commands are built from the registrations at the time the dialog
//! was opened.** The panels do not share values until OK, so a registration to which an alias was
//! added in the "User commands" panel of the same dialog does not appear in the list until it is
//! reopened, and the binding of a registration whose alias was changed is written back with the
//! old alias (it is ignored on load as an "unknown command name" — the same as when the alias is
//! changed by hand).
//!
//! [`KeybindingEditDialog`]: crate::presentation::dialogs::keybinding_edit_dialog::KeybindingEditDialog

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LIST_VIEW_ITEM_STATE_FLAGS,
    LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_INSERTITEMW,
    LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVM_SETITEMW,
    LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS,
    LVS_SINGLESEL, WC_LISTVIEWW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, LB_ADDSTRING, LB_GETCURSEL,
    LB_RESETCONTENT, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::domain::config::AppConfig as Config;
use crate::presentation::command_registry::{self, Category, user_entries};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::keybinding_edit_dialog::{KeybindingEditDialog, target_label};
use crate::presentation::keyboard::binding::Scope;
use crate::presentation::keyboard::binding::keymap_draft::{DraftBinding, KeymapDraft, Target};

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are unique across the whole dialog (#855). Up to the 2900s is in use.
pub const ID_KB_FILTER_LABEL: i32 = 3000;
pub const ID_KB_FILTER: i32 = 3001;
pub const ID_KB_LIST: i32 = 3002;
pub const ID_KB_KEYS_LABEL: i32 = 3003;
pub const ID_KB_KEYS: i32 = 3004;
pub const ID_KB_BTN_ADD: i32 = 3005;
pub const ID_KB_BTN_REMOVE: i32 = 3006;
pub const ID_KB_BTN_RESET: i32 = 3007;
pub const ID_KB_BTN_RESET_ALL: i32 = 3008;
pub const ID_KB_NOTE: i32 = 3009;

const EN_CHANGE: u32 = 0x0300;
const LBN_SELCHANGE: u32 = 1;
const BN_CLICKED: u32 = 0;

/// The 96 DPI-based layout of (id, x, y, w, h). The panel area is `PANEL_W` wide and
/// `PANEL_H` high, controls end at `CONTENT_BOTTOM`
/// (`settings_dialog/layout.rs`).
const LAYOUT: &[(i32, i32, i32, i32, i32)] = &[
    (ID_KB_FILTER_LABEL, CONTENT_X, 15, 90, 18),
    (ID_KB_FILTER, 110, 12, 240, 24),
    (ID_KB_LIST, CONTENT_X, 44, CONTENT_W, 208),
    (ID_KB_KEYS_LABEL, CONTENT_X, 260, CONTENT_W, 18),
    (ID_KB_KEYS, CONTENT_X, 280, 352, 96),
    (ID_KB_BTN_ADD, 376, 280, 208, 28),
    (ID_KB_BTN_REMOVE, 376, 314, 208, 28),
    (ID_KB_BTN_RESET, 376, 348, 208, 28),
    (ID_KB_BTN_RESET_ALL, CONTENT_X, 388, 216, 28),
    (ID_KB_NOTE, 240, 388, 344, 40),
];

/// The column widths of the command list (96 DPI-based). The total is about the list's width
/// minus the vertical scroll bar.
const COLUMN_WIDTHS: [i32; 3] = [210, 140, 110];

/// The order of the categories lined up in the list (the same as the F1 shortcut list, the
/// declaration order of `Category`).
const CATEGORY_ORDER: [Category; 6] = [
    Category::Navigation,
    Category::FileOps,
    Category::Selection,
    Category::View,
    Category::Tab,
    Category::Misc,
];

/// All the commands that can hold a binding. The built-in commands in category order and
/// declaration order, followed by the user-defined commands that have an alias (#1344; only a
/// registration with an alias can be named from `[keybindings]`).
fn bindable_targets(config: &Config) -> Vec<Target> {
    let mut targets: Vec<Target> = CATEGORY_ORDER
        .iter()
        .flat_map(|category| {
            command_registry::COMMANDS
                .iter()
                .filter(move |c| c.category == *category)
                .map(|c| Target::Builtin(c.id))
        })
        .collect();
    targets.extend(
        user_entries::user_entries(config)
            .into_iter()
            .map(|e| Target::User(e.alias)),
    );
    targets
}

/// The notation of one binding. Only a binding written in a per-context section
/// (`strict`) gets "(list only)" / "(tree only)" appended (a flat binding takes effect in the
/// command's own context, so appending it would turn every list-only command into "(list only)"
/// and make it hard to read).
fn binding_label(b: &DraftBinding) -> String {
    let suffix = match (b.strict, b.scope) {
        (true, Scope::List) => crate::fl!("settings-keybindings-scope-list"),
        (true, Scope::Tree) => crate::fl!("settings-keybindings-scope-tree"),
        _ => String::new(),
    };
    format!("{}{suffix}", b.seq.display())
}

fn keys_text(bindings: &[DraftBinding]) -> String {
    bindings
        .iter()
        .map(binding_label)
        .collect::<Vec<_>>()
        .join(", ")
}

/// One row of the command list.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    target: Target,
    name: String,
    keys: String,
    defaults: String,
}

/// Builds the rows of the list (a pure function that does not touch Win32). `filter` is a
/// case-insensitive partial match, and a row is kept if it hits any of the display name, the
/// command name, the current keys or the default keys (so that you can look up in reverse from a
/// key; this is the only way to check "what is currently assigned to this key").
fn rows(draft: &KeymapDraft, targets: &[Target], filter: &str) -> Vec<Row> {
    let needle = filter.trim().to_lowercase();
    targets
        .iter()
        .map(|t| Row {
            target: t.clone(),
            name: target_label(t),
            keys: keys_text(&draft.bindings_for(t)),
            defaults: keys_text(&draft.defaults_for(t)),
        })
        .filter(|r| {
            needle.is_empty()
                || [&r.name, &r.target.config_name(), &r.keys, &r.defaults]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&needle))
        })
        .collect()
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The panel of the Key bindings category.
pub struct KeybindingsPanel {
    container: HWND,
    list: HWND,
    keys: HWND,
    filter: HWND,
    h_font: HFONT,
    draft: RefCell<KeymapDraft>,
    targets: Vec<Target>,
    /// The binding targets of the rows currently shown in the list (in row order).
    shown: RefCell<Vec<Target>>,
    /// The bindings currently shown in the lower list (in row order).
    shown_keys: RefCell<Vec<DraftBinding>>,
    /// The list is being rebuilt. The `LVN_ITEMCHANGED` that the rebuild causes is gathered into
    /// a single one at the end of the rebuild.
    repopulating: Cell<bool>,
}

/// Creates the controls of the Key bindings panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    unsafe {
        let icce = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES,
        };
        let _ = InitCommonControlsEx(&icce);
    }

    let mut handles = Vec::with_capacity(LAYOUT.len());
    for &(ctrl_id, x, y, width, height) in LAYOUT {
        let text = match ctrl_id {
            ID_KB_FILTER_LABEL => crate::fl!("settings-keybindings-filter"),
            ID_KB_BTN_ADD => crate::fl!("settings-keybindings-btn-add"),
            ID_KB_BTN_REMOVE => crate::fl!("settings-keybindings-btn-remove"),
            ID_KB_BTN_RESET => crate::fl!("settings-keybindings-btn-reset"),
            ID_KB_BTN_RESET_ALL => crate::fl!("settings-keybindings-btn-reset-all"),
            ID_KB_NOTE => crate::fl!("settings-keybindings-note"),
            _ => String::new(),
        };
        let builder = ControlBuilder::new(parent, dpi)
            .text(&text)
            .rect(x, y, width, height)
            .id(ctrl_id);
        let builder = match ctrl_id {
            ID_KB_FILTER => builder
                .class(w!("EDIT"))
                .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32)),
            ID_KB_LIST => builder.class(WC_LISTVIEWW).style(WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | LVS_REPORT
                    | LVS_SHOWSELALWAYS
                    | LVS_SINGLESEL,
            )),
            ID_KB_KEYS => builder
                .class(w!("LISTBOX"))
                .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE),
            ID_KB_BTN_ADD => builder.class(w!("BUTTON")),
            // The vertical stack on the right is put in the same group so that the arrow keys can
            // move to the neighbor (#1697).
            ID_KB_BTN_REMOVE | ID_KB_BTN_RESET => builder
                .class(w!("BUTTON"))
                .group_member(GroupMember::Button),
            ID_KB_BTN_RESET_ALL => builder.class(w!("BUTTON")),
            _ => builder,
        };
        handles.push(builder.build()?);
    }
    let item = |ctrl_id: i32| {
        let index = LAYOUT.iter().position(|(id, ..)| *id == ctrl_id).unwrap();
        handles[index]
    };
    let list = item(ID_KB_LIST);

    unsafe {
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(0)),
            Some(LPARAM(
                (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
            )),
        );
        let titles = [
            crate::fl!("settings-keybindings-col-command"),
            crate::fl!("settings-keybindings-col-keys"),
            crate::fl!("settings-keybindings-col-default"),
        ];
        for (i, (title, width)) in titles.iter().zip(COLUMN_WIDTHS).enumerate() {
            let mut text = wide(title);
            let mut col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: s(width, dpi),
                pszText: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                list,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(i)),
                Some(LPARAM(&mut col as *mut _ as isize)),
            );
        }
    }

    let all_ids: Vec<i32> = LAYOUT.iter().map(|(id, ..)| *id).collect();
    DialogHelper::apply_font_to_controls(parent, &all_ids, h_font);

    let panel = KeybindingsPanel {
        container: parent,
        list,
        keys: item(ID_KB_KEYS),
        filter: item(ID_KB_FILTER),
        h_font,
        draft: RefCell::new(KeymapDraft::from_config(&{
            // Align the reference for the default column and the difference with the table that is
            // actually in effect (the table built by detecting the layout at startup).
            let mut config = config.clone();
            crate::infrastructure::keyboard_layout::fill_if_missing(&mut config);
            config
        })),
        targets: bindable_targets(config),
        shown: RefCell::new(Vec::new()),
        shown_keys: RefCell::new(Vec::new()),
        repopulating: Cell::new(false),
    };
    panel.populate(None);
    Ok(Box::new(panel))
}

impl KeybindingsPanel {
    fn filter_text(&self) -> String {
        let length = unsafe { GetWindowTextLengthW(self.filter) };
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let written = unsafe { GetWindowTextW(self.filter, &mut buffer) };
        String::from_utf16_lossy(&buffer[..written.max(0) as usize])
    }

    fn selected_row(&self) -> Option<usize> {
        let index = unsafe {
            SendMessageW(
                self.list,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
            .0
        };
        usize::try_from(index).ok()
    }

    fn selected_target(&self) -> Option<Target> {
        let row = self.selected_row()?;
        self.shown.borrow().get(row).cloned()
    }

    /// Rebuilds the command list. If there is a row for `keep`, it is selected again (otherwise
    /// nothing is selected).
    ///
    /// The contents of the rows are assembled first and then sent to the ListView — because the
    /// `LVN_ITEMCHANGED` that fires while sending calls [`refresh_keys`](Self::refresh_keys) and
    /// comes to borrow the `RefCell`.
    fn populate(&self, keep: Option<Target>) {
        let built = rows(&self.draft.borrow(), &self.targets, &self.filter_text());
        *self.shown.borrow_mut() = built.iter().map(|r| r.target.clone()).collect();

        self.repopulating.set(true);
        unsafe {
            SendMessageW(self.list, LVM_DELETEALLITEMS, None, None);
            for (index, row) in built.iter().enumerate() {
                for (column, text) in [&row.name, &row.keys, &row.defaults].iter().enumerate() {
                    let mut text = wide(text);
                    let mut item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: index as i32,
                        iSubItem: column as i32,
                        pszText: PWSTR(text.as_mut_ptr()),
                        ..Default::default()
                    };
                    let message = if column == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        self.list,
                        message,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
        }
        if let Some(row) = keep.and_then(|t| built.iter().position(|r| r.target == t)) {
            self.select_row(row);
        }
        self.repopulating.set(false);
        self.refresh_keys();
    }

    fn select_row(&self, row: usize) {
        let flags = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        let mut item = LVITEMW {
            stateMask: flags,
            state: flags,
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                self.list,
                LVM_SETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
            SendMessageW(
                self.list,
                LVM_ENSUREVISIBLE,
                Some(WPARAM(row)),
                Some(LPARAM(0)),
            );
        }
    }

    /// Shows the keys of the selected command in the lower list and sets the buttons' enabled /
    /// disabled state to match.
    fn refresh_keys(&self) {
        let target = self.selected_target();
        let bindings = target
            .as_ref()
            .map(|t| self.draft.borrow().bindings_for(t))
            .unwrap_or_default();

        let label = target.as_ref().map_or_else(String::new, |t| {
            crate::fl!("settings-keybindings-keys-of", name = target_label(t))
        });
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_KB_KEYS_LABEL) {
                let text = wide(&label);
                let _ = SetWindowTextW(ctrl, PCWSTR(text.as_ptr()));
            }
            SendMessageW(self.keys, LB_RESETCONTENT, None, None);
            for b in &bindings {
                let text = wide(&binding_label(b));
                SendMessageW(
                    self.keys,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(text.as_ptr() as isize)),
                );
            }
        }
        *self.shown_keys.borrow_mut() = bindings;
        self.update_buttons();
    }

    fn selected_key(&self) -> Option<DraftBinding> {
        let index = unsafe { SendMessageW(self.keys, LB_GETCURSEL, None, None).0 };
        let index = usize::try_from(index).ok()?;
        self.shown_keys.borrow().get(index).cloned()
    }

    fn update_buttons(&self) {
        let has_target = self.selected_target().is_some();
        let has_key = self.selected_key().is_some();
        for (ctrl_id, enabled) in [
            (ID_KB_BTN_ADD, has_target),
            (ID_KB_BTN_REMOVE, has_key),
            (ID_KB_BTN_RESET, has_target),
        ] {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), ctrl_id) {
                    let _ = EnableWindow(ctrl, enabled);
                }
            }
        }
    }

    fn handle_add(&self, window: HWND) {
        let Some(target) = self.selected_target() else {
            return;
        };
        // Do not carry the borrow out into the modal loop (pass a copy).
        let draft = self.draft.borrow().clone();
        let Some((seq, choice)) =
            KeybindingEditDialog::show(window, self.h_font, draft, target.clone())
        else {
            return;
        };
        if let Err(rejection) = self.draft.borrow_mut().assign(seq, choice, target.clone()) {
            // The dialog stops OK with the same check, so we get here only when the checks
            // disagree.
            log::warn!("keybindings panel: the binding was not accepted: {rejection:?}");
        }
        self.populate(Some(target));
    }

    fn handle_remove(&self) {
        let (Some(target), Some(binding)) = (self.selected_target(), self.selected_key()) else {
            return;
        };
        self.draft.borrow_mut().remove(&binding);
        self.populate(Some(target));
    }

    fn handle_reset(&self) {
        let Some(target) = self.selected_target() else {
            return;
        };
        self.draft.borrow_mut().reset_command(&target);
        self.populate(Some(target));
    }

    fn handle_reset_all(&self) {
        let keep = self.selected_target();
        self.draft.borrow_mut().reset_all();
        self.populate(keep);
    }
}

impl SettingsPanel for KeybindingsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let draft = self.draft.borrow();
        // If nothing changed, the hand-written `[keybindings]` is not touched (top of the module).
        if draft.is_dirty() {
            config.keybindings = draft.to_entries();
        }
    }

    fn after_save(&self, _saved: &Config) {
        self.draft.borrow_mut().mark_saved();
    }

    fn reposition(&self, dpi: u32) {
        for &(ctrl_id, x, y, width, height) in LAYOUT {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(y, dpi),
                        s(width, dpi),
                        s(height, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
        for (column, width) in COLUMN_WIDTHS.iter().enumerate() {
            unsafe {
                SendMessageW(
                    self.list,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(column)),
                    Some(LPARAM(s(*width, dpi) as isize)),
                );
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        let all_ids: Vec<i32> = LAYOUT.iter().map(|(id, ..)| *id).collect();
        DialogHelper::apply_font_to_controls(self.container, &all_ids, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, code: u32) -> bool {
        match id {
            ID_KB_FILTER => {
                if code == EN_CHANGE {
                    self.populate(self.selected_target());
                }
            }
            ID_KB_KEYS => {
                if code == LBN_SELCHANGE {
                    self.update_buttons();
                }
            }
            ID_KB_BTN_ADD if code == BN_CLICKED => self.handle_add(window),
            ID_KB_BTN_REMOVE if code == BN_CLICKED => self.handle_remove(),
            ID_KB_BTN_RESET if code == BN_CLICKED => self.handle_reset(),
            ID_KB_BTN_RESET_ALL if code == BN_CLICKED => self.handle_reset_all(),
            ID_KB_BTN_ADD | ID_KB_BTN_REMOVE | ID_KB_BTN_RESET | ID_KB_BTN_RESET_ALL => {}
            _ => return false,
        }
        true
    }

    fn on_list_item_changed(&self, _window: HWND, id: i32) -> bool {
        if id != ID_KB_LIST {
            return false;
        }
        if !self.repopulating.get() {
            self.refresh_keys();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::menu;
    use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;
    use crate::presentation::dialogs::settings_dialog::layout::PANEL_W;
    use std::collections::BTreeMap;

    /// The `(x, y, width, height)` of a control in [`LAYOUT`].
    fn lay(ctrl_id: i32) -> (i32, i32, i32, i32) {
        let &(_, x, y, width, height) = LAYOUT.iter().find(|(id, ..)| *id == ctrl_id).unwrap();
        (x, y, width, height)
    }

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_line_fits_in_every_catalog(
            "settings-keybindings-filter",
            lay(ID_KB_FILTER_LABEL).2,
            0,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-keybindings-keys-of",
            lay(ID_KB_KEYS_LABEL).2,
            0,
        );
        lc::assert_button_fits_in_every_catalog(
            "settings-keybindings-btn-add",
            lay(ID_KB_BTN_ADD).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "settings-keybindings-btn-remove",
            lay(ID_KB_BTN_REMOVE).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "settings-keybindings-btn-reset",
            lay(ID_KB_BTN_RESET).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "settings-keybindings-btn-reset-all",
            lay(ID_KB_BTN_RESET_ALL).2,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-keybindings-note",
            lay(ID_KB_NOTE).2,
            lay(ID_KB_NOTE).3,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-keybindings-col-command",
            COLUMN_WIDTHS[0],
            12,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-keybindings-col-keys",
            COLUMN_WIDTHS[1],
            12,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-keybindings-col-default",
            COLUMN_WIDTHS[2],
            12,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        let rects: Vec<(i32, i32, i32, i32)> =
            LAYOUT.iter().map(|&(_, x, y, w, h)| (x, y, w, h)).collect();
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&rects);
    }
    use crate::domain::config::{KeybindingEntry, UserCommandConfig};

    /// All built-in commands are listed, and the user-defined commands that have an alias are
    /// listed too.
    ///
    /// Fails when a command of the registry is missing from the list (= a command that cannot be
    /// assigned from the GUI appears, a return of #1530), or when a registration that can be named
    /// from `[keybindings]` is missing.
    #[test]
    fn every_bindable_command_is_listed() {
        let config = config_with_user();
        let targets = bindable_targets(&config);
        assert_eq!(
            targets
                .iter()
                .filter(|t| matches!(t, Target::Builtin(_)))
                .count(),
            command_registry::COMMANDS.len()
        );
        assert!(targets.contains(&Target::User("wm".into())));
    }

    fn config_with_user() -> Config {
        Config {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("WinMerge".into()),
                program: Some("winmerge.exe".into()),
                alias: Some("wm".into()),
                ..Default::default()
            }]),
            ..Default::default()
        }
    }

    /// The filter can also look up by key (the way to check "what is currently assigned to this
    /// key").
    #[test]
    fn the_filter_matches_names_and_keys() {
        crate::tests::i18n::init_i18n();
        let config = Config {
            keybindings: Some(BTreeMap::from([(
                "F9".to_string(),
                KeybindingEntry::Command("new-folder".into()),
            )])),
            ..Default::default()
        };
        let draft = KeymapDraft::from_config(&config);
        let targets = bindable_targets(&config);

        let by_key = rows(&draft, &targets, "f9");
        assert_eq!(by_key.len(), 1, "{by_key:?}");
        assert_eq!(by_key[0].target, Target::Builtin(menu::IDM_DIR_NEW));
        assert!(by_key[0].keys.contains("F9"));
        assert!(
            by_key[0].defaults.contains('K'),
            "the default stays visible as K"
        );

        let by_name = rows(&draft, &targets, "NEW-FOLDER");
        assert!(
            by_name
                .iter()
                .any(|r| r.target == Target::Builtin(menu::IDM_DIR_NEW))
        );

        assert_eq!(rows(&draft, &targets, "").len(), targets.len());
    }

    /// Only a binding written in a per-context section gets "(list only)" / "(tree only)"
    /// appended.
    #[test]
    fn only_scoped_bindings_carry_a_suffix() {
        crate::tests::i18n::init_i18n();
        let draft = KeymapDraft::from_config(&Config::default());
        let plain = draft
            .bindings_for(&Target::Builtin(menu::IDM_DIR_NEW))
            .remove(0);
        assert_eq!(binding_label(&plain), plain.seq.display());

        let scoped = DraftBinding {
            strict: true,
            scope: Scope::Tree,
            ..plain.clone()
        };
        assert_ne!(binding_label(&scoped), plain.seq.display());
    }

    /// The placement does not stick out of the panel's frame (`PANEL_W` × `CONTENT_BOTTOM`).
    #[test]
    fn the_controls_fit_inside_the_panel() {
        for &(id, x, y, width, height) in LAYOUT {
            assert!(x + width <= PANEL_W - 8, "id={id} sticks out to the right");
            assert!(
                y + height <= CONTENT_BOTTOM,
                "id={id} sticks out at the bottom"
            );
        }
        assert!(COLUMN_WIDTHS.iter().sum::<i32>() <= CONTENT_W - 20);
    }
}
