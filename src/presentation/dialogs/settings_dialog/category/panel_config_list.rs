//! The "Advanced > All Settings" panel (#2809). It lists the keys of `config.toml` like
//! about:config and edits, one at a time, the keys that have no dedicated panel.
//!
//! The keys shown in the list are [`config_catalog::CATALOG`]. Edits accumulate in a
//! [`ConfigDraft`], and on OK or Apply **only the changed keys** are written back (if nothing was
//! changed, the config is not touched).
//!
//! **Keys that have a dedicated panel, and arrays of tables, are read-only.** A dedicated panel
//! writes back its own value from the time it was opened when OK or Apply is pressed, so anything
//! written from the list would be erased. The value is shown, the edit field, [Set] and [Reset to
//! default] are disabled, and when there is a dedicated panel only [Open panel] is enabled. The
//! request to the dialog itself just posts [`WM_SETTINGS_OPEN_CATEGORY`]; receiving it and
//! switching the selection is the dialog's job.

mod draft;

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
    ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, PostMessageW, SW_HIDE,
    SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, ShowWindow,
    WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::{
    SettingsPanel, WM_SETTINGS_OPEN_CATEGORY,
};

use super::CATEGORIES;
use super::config_catalog::{ConfigKeySpec, KeyKind};
use draft::{ConfigDraft, State, candidates, hint, is_read_only, parse_edit};

// Control ids are unique across the whole dialog (#855). Up to 3702 is in use.
pub const ID_CL_FILTER_LABEL: i32 = 3710;
pub const ID_CL_FILTER: i32 = 3711;
pub const ID_CL_LIST: i32 = 3712;
pub const ID_CL_KEY: i32 = 3713;
pub const ID_CL_EDIT: i32 = 3714;
pub const ID_CL_COMBO: i32 = 3715;
pub const ID_CL_BTN_APPLY: i32 = 3716;
pub const ID_CL_BTN_RESET: i32 = 3717;
pub const ID_CL_BTN_OPEN: i32 = 3718;
pub const ID_CL_HINT: i32 = 3719;
pub const ID_CL_MESSAGE: i32 = 3720;

const EN_CHANGE: u32 = 0x0300;
const BN_CLICKED: u32 = 0;
const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_RESETCONTENT: u32 = 0x014B;
const CB_ADDSTRING: u32 = 0x0143;
const CB_GETCURSEL: u32 = 0x0147;
const CB_SETCURSEL: u32 = 0x014E;
const CBN_SELCHANGE: u32 = 1;

/// The 96 DPI-based layout of (id, x, y, w, h). The panel area is `PANEL_W` wide and
/// `PANEL_H` high, controls end at `CONTENT_BOTTOM`
/// (`settings_dialog/layout.rs`).
///
/// For editing the value, an EDIT and a COMBOBOX are overlaid at the same position, and only one
/// of them is shown depending on the kind. The combo's height includes the drop-down part (the
/// `CBS_DROPDOWNLIST` convention; the closed height is automatic).
const LAYOUT: &[(i32, i32, i32, i32, i32)] = &[
    (ID_CL_FILTER_LABEL, CONTENT_X, 15, 90, 18),
    (ID_CL_FILTER, 110, 12, 240, 24),
    (ID_CL_LIST, CONTENT_X, 44, CONTENT_W, 200),
    (ID_CL_KEY, CONTENT_X, 250, CONTENT_W, 18),
    (ID_CL_EDIT, CONTENT_X, 274, 352, 24),
    (ID_CL_COMBO, CONTENT_X, 274, 352, 170),
    (ID_CL_BTN_APPLY, 376, 274, 208, 28),
    (ID_CL_BTN_RESET, 376, 308, 208, 28),
    (ID_CL_BTN_OPEN, 376, 342, 208, 28),
    (ID_CL_HINT, CONTENT_X, 306, 352, 72),
    (ID_CL_MESSAGE, CONTENT_X, 386, CONTENT_W, 40),
];

/// The column widths of the list (96 DPI-based). The total is about the list's width minus the
/// vertical scroll bar.
const COLUMN_WIDTHS: [i32; 3] = [240, 200, 90];

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The panel of the All Settings category.
pub struct ConfigListPanel {
    container: HWND,
    list: HWND,
    filter: HWND,
    edit: HWND,
    combo: HWND,
    draft: RefCell<ConfigDraft>,
    /// The rows currently shown in the list (in row order).
    shown: RefCell<Vec<&'static ConfigKeySpec>>,
    /// The list is being rebuilt or a row is being updated. The `LVN_ITEMCHANGED` it causes is
    /// ignored.
    repopulating: Cell<bool>,
    /// The user changed the value field but has not pressed [Set] yet.
    ///
    /// Pressing Enter in the value field runs the dialog's default button (OK). So that input made
    /// before pressing [Set] is not silently discarded there, this is committed before OK's save
    /// (see [`commit_pending`](SettingsPanel::commit_pending); if it is not accepted, nothing is
    /// saved).
    pending: Cell<bool>,
    /// What the editor showed when it was last filled (`input_text` right after `fill_editor`).
    /// Typed input that is back to it is not an unsaved change (#3003): `pending` only records
    /// that a notification came.
    filled: RefCell<Option<String>>,
}

/// Creates the controls of the All Settings panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    Ok(Box::new(build(parent, h_font, dpi, config)?))
}

fn build(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<ConfigListPanel> {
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
            ID_CL_FILTER_LABEL => crate::fl!("settings-config-list-filter"),
            ID_CL_BTN_APPLY => crate::fl!("settings-config-list-btn-apply"),
            ID_CL_BTN_RESET => crate::fl!("settings-config-list-btn-reset"),
            ID_CL_BTN_OPEN => crate::fl!("settings-config-list-btn-open"),
            _ => String::new(),
        };
        let builder = ControlBuilder::new(parent, dpi)
            .text(&text)
            .rect(x, y, width, height)
            .id(ctrl_id);
        let builder = match ctrl_id {
            ID_CL_FILTER | ID_CL_EDIT => builder
                .class(w!("EDIT"))
                .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32)),
            ID_CL_LIST => builder.class(WC_LISTVIEWW).style(WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | LVS_REPORT
                    | LVS_SHOWSELALWAYS
                    | LVS_SINGLESEL,
            )),
            // Initially invisible. Depending on the kind of the selected key, either this or the
            // EDIT is shown.
            ID_CL_COMBO => builder
                .class(w!("COMBOBOX"))
                .style(WS_CHILD | WINDOW_STYLE(CBS_DROPDOWNLIST)),
            ID_CL_BTN_APPLY => builder.class(w!("BUTTON")),
            // The vertical stack on the right is put in the same group so that the arrow keys can
            // move to the neighbor (#1697).
            ID_CL_BTN_RESET | ID_CL_BTN_OPEN => builder
                .class(w!("BUTTON"))
                .group_member(GroupMember::Button),
            _ => builder,
        };
        handles.push(builder.build()?);
    }
    let item = |ctrl_id: i32| {
        let index = LAYOUT.iter().position(|(id, ..)| *id == ctrl_id).unwrap();
        handles[index]
    };
    let list = item(ID_CL_LIST);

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
            crate::fl!("settings-config-list-col-key"),
            crate::fl!("settings-config-list-col-value"),
            crate::fl!("settings-config-list-col-state"),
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

    let panel = ConfigListPanel {
        container: parent,
        list,
        filter: item(ID_CL_FILTER),
        edit: item(ID_CL_EDIT),
        combo: item(ID_CL_COMBO),
        draft: RefCell::new(ConfigDraft::new(config.clone())),
        shown: RefCell::new(Vec::new()),
        repopulating: Cell::new(false),
        pending: Cell::new(false),
        filled: RefCell::new(None),
    };
    panel.populate(None);
    Ok(panel)
}

impl ConfigListPanel {
    fn control(&self, ctrl_id: i32) -> Option<HWND> {
        unsafe { GetDlgItem(Some(self.container), ctrl_id) }.ok()
    }

    fn text_of(hwnd: HWND) -> String {
        let length = unsafe { GetWindowTextLengthW(hwnd) };
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let written = unsafe { GetWindowTextW(hwnd, &mut buffer) };
        String::from_utf16_lossy(&buffer[..written.max(0) as usize])
    }

    fn set_text(&self, ctrl_id: i32, text: &str) {
        if let Some(ctrl) = self.control(ctrl_id) {
            let text = wide(text);
            unsafe {
                let _ = SetWindowTextW(ctrl, PCWSTR(text.as_ptr()));
            }
        }
    }

    fn set_enabled(&self, ctrl_id: i32, enabled: bool) {
        if let Some(ctrl) = self.control(ctrl_id) {
            unsafe {
                let _ = EnableWindow(ctrl, enabled);
            }
        }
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

    fn selected_spec(&self) -> Option<&'static ConfigKeySpec> {
        let row = self.selected_row()?;
        self.shown.borrow().get(row).copied()
    }

    fn row_texts(&self, spec: &ConfigKeySpec) -> [String; 3] {
        let draft = self.draft.borrow();
        let state = match draft.state(spec) {
            State::Default => crate::fl!("settings-config-list-state-default"),
            State::Set => crate::fl!("settings-config-list-state-set"),
            State::Edited => crate::fl!("settings-config-list-state-edited"),
        };
        [spec.key.to_string(), draft.display_value(spec), state]
    }

    fn put_cell(&self, row: usize, column: usize, text: &str) {
        let mut text = wide(text);
        let mut item = LVITEMW {
            mask: LVIF_TEXT,
            iItem: row as i32,
            iSubItem: column as i32,
            pszText: PWSTR(text.as_mut_ptr()),
            ..Default::default()
        };
        let message = if column == 0 {
            LVM_INSERTITEMW
        } else {
            LVM_SETITEMW
        };
        unsafe {
            SendMessageW(
                self.list,
                message,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    /// Rebuilds the list. If there is a row for the `keep` key, it is selected again (otherwise
    /// nothing is selected).
    ///
    /// The contents of the rows are assembled first and then sent to the ListView — because the
    /// `LVN_ITEMCHANGED` that fires while sending comes to borrow the `RefCell`.
    fn populate(&self, keep: Option<&'static str>) {
        let rows = self.draft.borrow().rows(&Self::text_of(self.filter));
        let texts: Vec<[String; 3]> = rows.iter().map(|spec| self.row_texts(spec)).collect();
        *self.shown.borrow_mut() = rows.clone();

        self.repopulating.set(true);
        unsafe {
            SendMessageW(self.list, LVM_DELETEALLITEMS, None, None);
        }
        for (row, cells) in texts.iter().enumerate() {
            for (column, text) in cells.iter().enumerate() {
                self.put_cell(row, column, text);
            }
        }
        if let Some(row) = keep.and_then(|key| rows.iter().position(|spec| spec.key == key)) {
            self.select_row(row);
        }
        self.repopulating.set(false);
        self.refresh_editor();
    }

    /// Rewrites only the "Value" and "State" columns of the selected row.
    fn refresh_row(&self, spec: &'static ConfigKeySpec) {
        let Some(row) = self.shown.borrow().iter().position(|s| s.key == spec.key) else {
            return;
        };
        let cells = self.row_texts(spec);
        self.repopulating.set(true);
        self.put_cell(row, 1, &cells[1]);
        self.put_cell(row, 2, &cells[2]);
        self.repopulating.set(false);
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

    /// Updates the edit field, the buttons and the hint to match the selected key. Because the
    /// value field is refilled, input that has not been applied with [Set] is discarded (when a
    /// row is selected again, the previous row's input is not carried over).
    fn refresh_editor(&self) {
        self.fill_editor();
        self.pending.set(false);
    }

    fn fill_editor(&self) {
        self.set_text(ID_CL_MESSAGE, "");
        let Some(spec) = self.selected_spec() else {
            self.set_text(ID_CL_KEY, "");
            self.set_text(ID_CL_HINT, "");
            self.show_editor(false);
            for ctrl_id in [
                ID_CL_EDIT,
                ID_CL_COMBO,
                ID_CL_BTN_APPLY,
                ID_CL_BTN_RESET,
                ID_CL_BTN_OPEN,
            ] {
                self.set_enabled(ctrl_id, false);
            }
            self.set_text(ID_CL_EDIT, "");
            *self.filled.borrow_mut() = None;
            return;
        };

        let read_only = is_read_only(spec);
        let (current, shown) = {
            let draft = self.draft.borrow();
            (draft.current_value(spec), draft.display_value(spec))
        };

        self.set_text(ID_CL_KEY, spec.key);
        self.set_text(ID_CL_HINT, &hint(spec));

        match candidates(spec) {
            Some(options) => {
                self.show_editor(true);
                let selected = current
                    .as_ref()
                    .map(|v| match v {
                        toml::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .or_else(|| spec.effective.map(|f| f(&Config::default())));
                self.fill_combo(&options, selected.as_deref());
            }
            None => {
                self.show_editor(false);
                // The input field of an unset key is empty (the default is shown in the "Value"
                // column). An array of tables shows its count.
                let text = match (&current, spec.kind) {
                    (None, _) => String::new(),
                    (Some(_), KeyKind::TableArray | KeyKind::Literal) => shown,
                    (Some(toml::Value::String(s)), _) => s.clone(),
                    (Some(other), _) => other.to_string(),
                };
                self.set_text(ID_CL_EDIT, &text);
            }
        }

        let has_value = current.is_some();
        self.set_enabled(ID_CL_EDIT, !read_only);
        self.set_enabled(ID_CL_COMBO, !read_only);
        self.set_enabled(ID_CL_BTN_APPLY, !read_only);
        self.set_enabled(ID_CL_BTN_RESET, !read_only && has_value);
        self.set_enabled(ID_CL_BTN_OPEN, spec.owner.is_some());
        *self.filled.borrow_mut() = self.input_text(spec);
    }

    /// If `combo` is shown, the EDIT is hidden (and vice versa).
    fn show_editor(&self, combo: bool) {
        unsafe {
            let _ = ShowWindow(self.combo, if combo { SW_SHOW } else { SW_HIDE });
            let _ = ShowWindow(self.edit, if combo { SW_HIDE } else { SW_SHOW });
        }
    }

    fn fill_combo(&self, options: &[&str], selected: Option<&str>) {
        unsafe {
            SendMessageW(self.combo, CB_RESETCONTENT, None, None);
            for option in options {
                let text = wide(option);
                SendMessageW(
                    self.combo,
                    CB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(text.as_ptr() as isize)),
                );
            }
            let index = selected
                .and_then(|s| options.iter().position(|o| *o == s))
                .unwrap_or(usize::MAX);
            SendMessageW(
                self.combo,
                CB_SETCURSEL,
                Some(WPARAM(index)),
                Some(LPARAM(0)),
            );
        }
    }

    /// The entered value (the chosen candidate for the combo, the string for the input field).
    /// `None` if nothing is selected in the combo.
    fn input_text(&self, spec: &ConfigKeySpec) -> Option<String> {
        match candidates(spec) {
            Some(options) => {
                let index = unsafe { SendMessageW(self.combo, CB_GETCURSEL, None, None).0 };
                let index = usize::try_from(index).ok()?;
                options.get(index).map(|o| o.to_string())
            }
            None => Some(Self::text_of(self.edit)),
        }
    }

    /// Reflects the result. On success it updates the row and the edit field; on failure it shows
    /// the reason in the message field.
    fn finish(&self, spec: &'static ConfigKeySpec, result: Result<(), draft::Reject>) {
        match result {
            Ok(()) => {
                self.refresh_row(spec);
                self.refresh_editor();
            }
            Err(rejection) => self.set_text(ID_CL_MESSAGE, &rejection.message()),
        }
    }

    fn handle_apply(&self) {
        let Some(spec) = self.selected_spec() else {
            return;
        };
        let Some(text) = self.input_text(spec) else {
            return;
        };
        let result = parse_edit(spec, &text)
            .and_then(|value| self.draft.borrow_mut().apply(spec.key, value));
        self.finish(spec, result);
    }

    fn handle_reset(&self) {
        let Some(spec) = self.selected_spec() else {
            return;
        };
        let result = self.draft.borrow_mut().apply(spec.key, None);
        self.finish(spec, result);
    }

    fn handle_open(&self, window: HWND) {
        let Some(owner) = self.selected_spec().and_then(|spec| spec.owner) else {
            return;
        };
        let Some(index) = CATEGORIES.iter().position(|c| c.id == owner) else {
            return;
        };
        // Post instead of sending: after leaving the current `on_command`, the dialog switches the
        // tree selection.
        unsafe {
            let _ = PostMessageW(
                Some(window),
                WM_SETTINGS_OPEN_CATEGORY,
                WPARAM(index),
                LPARAM(0),
            );
        }
    }
}

impl SettingsPanel for ConfigListPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        self.draft.borrow().write(config);
    }

    /// Commits input that has not been applied with [Set] through the same route as [Set]. If
    /// it is not accepted, the reason is shown in the message field and this returns `false` (OK
    /// neither saves nor closes).
    fn commit_pending(&self) -> bool {
        if !self.pending.get() {
            return true;
        }
        let Some(spec) = self.selected_spec() else {
            return true;
        };
        let Some(text) = self.input_text(spec) else {
            return true;
        };
        let result = parse_edit(spec, &text)
            .and_then(|value| self.draft.borrow_mut().apply(spec.key, value));
        let accepted = result.is_ok();
        self.finish(spec, result);
        accepted
    }

    /// The saved config becomes the draft's base, and the rows show the saved state (Apply keeps
    /// the dialog open, #3003). The selected key stays selected.
    fn after_save(&self, saved: &Config) {
        let keep = self.selected_spec().map(|spec| spec.key);
        self.draft.borrow_mut().rebase(saved.clone());
        // `populate` selects the row again and refills the editor, which clears `pending`.
        self.populate(keep);
    }

    fn reposition(&self, dpi: u32) {
        for &(ctrl_id, x, y, width, height) in LAYOUT {
            if let Some(ctrl) = self.control(ctrl_id) {
                unsafe {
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

    /// The value field holds input that has not been confirmed with [Set] yet.
    fn has_unsaved_changes(&self) -> bool {
        // Compared with what the editor was filled with, not just "a notification came": typing
        // a value and then typing the shown one back (or choosing the shown candidate again) is
        // no change.
        self.pending.get()
            && self
                .selected_spec()
                .is_some_and(|spec| self.input_text(spec) != *self.filled.borrow())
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
            ID_CL_FILTER => {
                if code == EN_CHANGE {
                    self.populate(self.selected_spec().map(|spec| spec.key));
                }
            }
            ID_CL_BTN_APPLY if code == BN_CLICKED => self.handle_apply(),
            ID_CL_BTN_RESET if code == BN_CLICKED => self.handle_reset(),
            ID_CL_BTN_OPEN if code == BN_CLICKED => self.handle_open(window),
            ID_CL_EDIT if code == EN_CHANGE => self.pending.set(true),
            ID_CL_COMBO if code == CBN_SELCHANGE => self.pending.set(true),
            // Other notifications from the value input field, the combo and the buttons do nothing
            // (they are our own ids, so they are handled).
            ID_CL_EDIT | ID_CL_COMBO | ID_CL_BTN_APPLY | ID_CL_BTN_RESET | ID_CL_BTN_OPEN => {}
            _ => return false,
        }
        true
    }

    fn on_list_item_changed(&self, _window: HWND, id: i32) -> bool {
        if id != ID_CL_LIST {
            return false;
        }
        if !self.repopulating.get() {
            self.refresh_editor();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// No two controls overlap. The combo is left out: it sits on the edit on purpose, and only
    /// one of them is shown at a time.
    #[test]
    fn the_controls_do_not_overlap() {
        let rects: Vec<(i32, i32, i32, i32)> = LAYOUT
            .iter()
            .filter(|(id, ..)| *id != ID_CL_COMBO)
            .map(|&(_, x, y, w, h)| (x, y, w, h))
            .collect();
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&rects);
    }

    /// The `(x, y, width, height)` of a control in [`LAYOUT`].
    fn layout_of(ctrl_id: i32) -> (i32, i32, i32, i32) {
        let &(_, x, y, width, height) = LAYOUT.iter().find(|(id, ..)| *id == ctrl_id).unwrap();
        (x, y, width, height)
    }

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_line_fits_in_every_catalog(
            "settings-config-list-filter",
            layout_of(ID_CL_FILTER_LABEL).2,
            0,
        );
        lc::assert_button_fits_in_every_catalog(
            "settings-config-list-btn-apply",
            layout_of(ID_CL_BTN_APPLY).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "settings-config-list-btn-reset",
            layout_of(ID_CL_BTN_RESET).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "settings-config-list-btn-open",
            layout_of(ID_CL_BTN_OPEN).2,
        );
        lc::assert_line_fits_in_every_catalog("settings-config-list-col-key", COLUMN_WIDTHS[0], 12);
        lc::assert_line_fits_in_every_catalog(
            "settings-config-list-col-value",
            COLUMN_WIDTHS[1],
            12,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-config-list-col-state",
            COLUMN_WIDTHS[2],
            12,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-config-list-state-default",
            COLUMN_WIDTHS[2],
            12,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-config-list-state-set",
            COLUMN_WIDTHS[2],
            12,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-config-list-state-edited",
            COLUMN_WIDTHS[2],
            12,
        );
    }
    use crate::presentation::dialogs::settings_dialog::layout::{CONTENT_BOTTOM, PANEL_W};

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

    const TIMEOUT: &str = "network.reachability_timeout_ms";

    fn timeout_of(config: &Config) -> Option<u32> {
        config
            .network
            .as_ref()
            .and_then(|n| n.reachability_timeout_ms)
    }

    /// Builds the panel with real controls and puts it in the state where the row of `key` is
    /// selected.
    fn panel_with_selected(host: &PanelHost, key: &str) -> ConfigListPanel {
        let panel = build(host.container(), HFONT::default(), 96, &Config::default()).unwrap();
        let row = panel
            .shown
            .borrow()
            .iter()
            .position(|spec| spec.key == key)
            .unwrap();
        panel.select_row(row);
        panel.refresh_editor();
        panel
    }

    fn type_into_value(panel: &ConfigListPanel, text: &str) {
        let text = wide(text);
        unsafe {
            let _ = SetWindowTextW(panel.edit, PCWSTR(text.as_ptr()));
        }
        // For user input, EN_CHANGE is forwarded and arrives.
        panel.on_command(panel.container, ID_CL_EDIT, EN_CHANGE);
    }

    /// Even if the value is typed into the field and OK is pressed without [Set] (Enter in the
    /// value field is the default button, OK), the input is written rather than discarded.
    #[test]
    fn an_unapplied_input_is_written_on_ok() {
        let host = PanelHost::visible();
        let panel = panel_with_selected(&host, TIMEOUT);
        type_into_value(&panel, "1500");

        assert!(panel.commit_pending(), "acceptable input can be committed");
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(timeout_of(&config), Some(1500));
    }

    /// After `after_save` the selected row shows the saved value, and nothing is unsaved.
    #[test]
    fn after_save_shows_the_saved_state() {
        let host = PanelHost::visible();
        let panel = panel_with_selected(&host, TIMEOUT);
        type_into_value(&panel, "1500");
        assert!(panel.commit_pending());
        let mut saved = Config::default();
        panel.write_to_config(&mut saved);
        panel.after_save(&saved);

        assert!(!panel.has_unsaved_changes());
        assert_eq!(panel.selected_spec().map(|spec| spec.key), Some(TIMEOUT));
        use windows::Win32::UI::Controls::LVM_GETITEMTEXTW;
        let row = panel.selected_row().unwrap();
        let mut cell = [0u16; 64];
        let mut item = LVITEMW {
            iSubItem: 1,
            pszText: PWSTR(cell.as_mut_ptr()),
            cchTextMax: cell.len() as i32,
            ..Default::default()
        };
        let length = unsafe {
            SendMessageW(
                panel.list,
                LVM_GETITEMTEXTW,
                Some(WPARAM(row)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            )
            .0
        };
        assert_eq!(
            String::from_utf16_lossy(&cell[..usize::try_from(length).unwrap()]),
            "1500"
        );
    }

    #[test]
    fn unconfirmed_input_is_an_unsaved_change() {
        let host = PanelHost::visible();
        let panel = panel_with_selected(&host, TIMEOUT);
        assert!(!panel.has_unsaved_changes());
        type_into_value(&panel, "1500");
        assert!(panel.has_unsaved_changes());
        panel.refresh_editor();
        assert!(!panel.has_unsaved_changes());
    }

    /// Input that is back to what the editor showed is no unsaved change (#3003): Apply must turn
    /// off when an edit is undone by hand, in the value field and in the candidate combo alike.
    #[test]
    fn input_typed_back_to_the_shown_value_is_no_change() {
        let host = PanelHost::visible();
        let panel = panel_with_selected(&host, TIMEOUT);
        let shown = ConfigListPanel::text_of(panel.edit);
        type_into_value(&panel, "1500");
        assert!(panel.has_unsaved_changes());
        type_into_value(&panel, &shown);
        assert!(!panel.has_unsaved_changes(), "typed back to {shown:?}");

        let key = panel
            .shown
            .borrow()
            .iter()
            .find(|spec| candidates(spec).is_some_and(|o| o.len() >= 2) && !is_read_only(spec))
            .map(|spec| spec.key)
            .expect("no editable key with candidates");
        let host = PanelHost::visible();
        let panel = panel_with_selected(&host, key);
        let choose = |index: usize| unsafe {
            SendMessageW(
                panel.combo,
                CB_SETCURSEL,
                Some(WPARAM(index)),
                Some(LPARAM(0)),
            );
            panel.on_command(panel.container, ID_CL_COMBO, CBN_SELCHANGE);
        };
        let original =
            usize::try_from(unsafe { SendMessageW(panel.combo, CB_GETCURSEL, None, None).0 })
                .unwrap_or(0);
        choose(if original == 0 { 1 } else { 0 });
        assert!(panel.has_unsaved_changes(), "{key}: another candidate");
        choose(original);
        assert!(!panel.has_unsaved_changes(), "{key}: back to the shown one");
    }

    /// When a row is selected again, the previous row's unapplied input is not carried over. It is
    /// not written even when only the program refilled the value field (the unapplied mark is set
    /// only by user input).
    #[test]
    fn selecting_another_row_drops_the_unapplied_input() {
        let host = PanelHost::visible();
        let panel = panel_with_selected(&host, TIMEOUT);
        type_into_value(&panel, "1500");
        panel.refresh_editor();

        assert!(panel.commit_pending());
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(timeout_of(&config), None);
    }

    /// Unapplied input that is not accepted stops OK. The reason appears in the message field just
    /// as with [Set], and the input stays in the field (if it were only written to the log and
    /// the dialog closed, the input would vanish while looking as if it had been saved).
    #[test]
    fn a_rejected_unapplied_input_stops_ok_and_shows_why() {
        let host = PanelHost::visible();
        let panel = panel_with_selected(&host, TIMEOUT);
        type_into_value(&panel, "abc");

        assert!(!panel.commit_pending(), "invalid input stops OK");
        let message = ConfigListPanel::text_of(panel.control(ID_CL_MESSAGE).unwrap());
        assert_eq!(message, draft::Reject::NotANumber.message());
        assert_eq!(
            ConfigListPanel::text_of(panel.edit),
            "abc",
            "the input is not erased"
        );

        // After fixing it, OK goes through (the uncommitted mark is not cleared by a rejection).
        type_into_value(&panel, "1500");
        assert!(panel.commit_pending());
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(timeout_of(&config), Some(1500));
    }
}
