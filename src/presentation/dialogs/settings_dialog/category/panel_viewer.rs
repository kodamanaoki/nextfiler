//! The "External apps > Viewer" panel (#855 / #1384). It registers the view-only app that `V`
//! opens.
//!
//! What it holds is not the path of an executable but the **prefix of a command line**. This is so
//! that a registration with arguments (`"C:\…\notepad++.exe" -multiInst`) passes through as it is;
//! the path of the target file is appended to the end at launch
//! ([`external_app_launch`](crate::infrastructure::external_app_launch)).
//!
//! # Two tiers (#1384)
//!
//! The list at the top is the **dispatch by extension** (`[[viewer.rules]]`), and its order is the
//! evaluation order as it is — `V` looks from the top and opens with the app of the first row that
//! matches. The input field below is the fallback for when none matched (`[viewer] command`), and
//! is the single registration that existed before #1384, as it was.
//!
//! The contents of one entry (pattern and prefix) are edited in [`LaunchRuleEditDialog`], and this
//! panel handles only the **order and the count** (the same shape as
//! [`panel_user_commands`](super::panel_user_commands)). The source of the values is the
//! [`RefCell`] under edit, and everything is written to the config together when OK is pressed
//! (so an edit that should be discarded on cancel never touches the config).

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, SendMessageW,
    SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::domain::config::{AppConfig as Config, LaunchRuleConfig};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::launch_rule_edit_dialog::LaunchRuleEditDialog;
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;

use super::executable_prefix::{browse_executable, quote_if_needed, read_edit};
use crate::presentation::dialogs::settings_dialog::layout::{
    BROWSE_FIELD_W, BROWSE_W, BROWSE_X, CONTENT_W, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into one band of 100 per panel (the 900s are in use by the cloud).
// Each control is a child of its own panel's container, so `GetDlgItem` can look it up even if the
// bands overlap, but in a **panel that forwards `WM_COMMAND` to the dialog itself**, unless the id
// is unique across the whole dialog, the panel scan in `DialogState::on_command` can grab another
// panel's id.
pub const ID_VIEWER_DESC_LABEL: i32 = 1000;
pub const ID_VIEWER_COMMAND_LABEL: i32 = 1001;
pub const ID_VIEWER_COMMAND_EDIT: i32 = 1002;
pub const ID_VIEWER_BTN_BROWSE: i32 = 1003;
pub const ID_VIEWER_RULES_LABEL: i32 = 1004;
pub const ID_VIEWER_RULES_LISTBOX: i32 = 1005;
pub const ID_VIEWER_BTN_RULE_ADD: i32 = 1006;
pub const ID_VIEWER_BTN_RULE_EDIT: i32 = 1007;
pub const ID_VIEWER_BTN_RULE_DELETE: i32 = 1008;
pub const ID_VIEWER_BTN_RULE_UP: i32 = 1009;
pub const ID_VIEWER_BTN_RULE_DOWN: i32 = 1010;

// The height of a label that wraps is taken as an integer multiple of `LABEL_LINE_H` (20px at
// 96dpi). If too little is taken, the overflowing lines are silently cut off below the frame, so
// the number of lines is pinned by `label_heights_fit_both_languages`.
/// The description takes 3 lines (it comes to 3 lines in both ja and en).
const DESC: (i32, i32, i32, i32) = (16, 12, CONTENT_W, LABEL_LINE_H * 4);
/// The dispatch heading takes 2 lines. en fits in 1 line, but **ja does not fit in 488px**.
const RULES_LABEL: (i32, i32, i32, i32) = (16, 96, CONTENT_W, LABEL_LINE_H * 3);
const LISTBOX: (i32, i32, i32, i32) = (16, 160, CONTENT_W, 170);
const BTN_Y: i32 = LISTBOX.1 + LISTBOX.3 + 8; // 298
const BTN_H: i32 = 30;
const BTN_W: i32 = 112;
const BTN_ARROW_W: i32 = 40;
const BTN_ADD_X: i32 = 16;
const BTN_EDIT_X: i32 = BTN_ADD_X + BTN_W + 8; // 120
const BTN_DELETE_X: i32 = BTN_EDIT_X + BTN_W + 8; // 224
const BTN_UP_X: i32 = BTN_DELETE_X + BTN_W + 8; // 328
const BTN_DOWN_X: i32 = BTN_UP_X + BTN_ARROW_W + 8; // 376
/// The fallback heading is 1 line (it fits in 488px in both ja and en).
const LABEL: (i32, i32, i32, i32) = (16, BTN_Y + BTN_H + 12, CONTENT_W, 20);
const EDIT: (i32, i32, i32, i32) = (16, LABEL.1 + 24, BROWSE_FIELD_W, 24); // y = 364
// Right next to the input field. 16 + BROWSE_FIELD_W + 8 = BROWSE_X (the right edge is CONTENT_RIGHT, aligned with the
// input field).
const BROWSE: (i32, i32, i32, i32) = (BROWSE_X, EDIT.1, BROWSE_W, 24);

/// (id, x, width). Shared by creation and re-layout.
const BUTTONS: &[(i32, i32, i32)] = &[
    (ID_VIEWER_BTN_RULE_ADD, BTN_ADD_X, BTN_W),
    (ID_VIEWER_BTN_RULE_EDIT, BTN_EDIT_X, BTN_W),
    (ID_VIEWER_BTN_RULE_DELETE, BTN_DELETE_X, BTN_W),
    (ID_VIEWER_BTN_RULE_UP, BTN_UP_X, BTN_ARROW_W),
    (ID_VIEWER_BTN_RULE_DOWN, BTN_DOWN_X, BTN_ARROW_W),
];

/// (id, x, y, w, h). The controls whose position is fixed (labels, list, input field). The button
/// band is held by [`BUTTONS`]. Shared by creation and re-layout.
const FIXED: &[(i32, i32, i32, i32, i32)] = &[
    (ID_VIEWER_DESC_LABEL, DESC.0, DESC.1, DESC.2, DESC.3),
    (
        ID_VIEWER_RULES_LABEL,
        RULES_LABEL.0,
        RULES_LABEL.1,
        RULES_LABEL.2,
        RULES_LABEL.3,
    ),
    (
        ID_VIEWER_RULES_LISTBOX,
        LISTBOX.0,
        LISTBOX.1,
        LISTBOX.2,
        LISTBOX.3,
    ),
    (ID_VIEWER_COMMAND_LABEL, LABEL.0, LABEL.1, LABEL.2, LABEL.3),
    (ID_VIEWER_COMMAND_EDIT, EDIT.0, EDIT.1, EDIT.2, EDIT.3),
    (ID_VIEWER_BTN_BROWSE, BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3),
];

/// The controls the font is applied to. They are **derived from the layout**, so adding a control
/// needs no extra line here (if one is missed, only that one is drawn in the system font).
fn all_control_ids() -> Vec<i32> {
    FIXED
        .iter()
        .map(|(id, ..)| *id)
        .chain(BUTTONS.iter().map(|(id, ..)| *id))
        .collect()
}

/// The panel of the Viewer category.
pub struct ViewerPanel {
    container: HWND,
    command: HWND,
    listbox: HWND,
    h_font: HFONT,
    /// The dispatch rules under edit (written to the config when OK is pressed).
    rules: RefCell<Vec<LaunchRuleConfig>>,
}

/// Creates the controls of the viewer panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let command_init = config.viewer_command().unwrap_or_default().to_string();

    for (id, rect) in [
        (ID_VIEWER_DESC_LABEL, DESC),
        (ID_VIEWER_RULES_LABEL, RULES_LABEL),
    ] {
        let text = if id == ID_VIEWER_DESC_LABEL {
            crate::fl!("settings-viewer-description")
        } else {
            crate::fl!("settings-viewer-rules-label")
        };
        ControlBuilder::new(parent, dpi)
            .text(&text)
            .rect(rect.0, rect.1, rect.2, rect.3)
            .id(id)
            .build()?;
    }

    let listbox = ControlBuilder::new(parent, dpi)
        .class(w!("LISTBOX"))
        .ex_style(windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(
            WS_EX_CLIENTEDGE.0,
        ))
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
        .rect(LISTBOX.0, LISTBOX.1, LISTBOX.2, LISTBOX.3)
        .id(ID_VIEWER_RULES_LISTBOX)
        .build()?;

    for (index, &(id, x, w)) in BUTTONS.iter().enumerate() {
        let text = match id {
            ID_VIEWER_BTN_RULE_ADD => crate::fl!("settings-user-commands-btn-add"),
            ID_VIEWER_BTN_RULE_EDIT => crate::fl!("settings-user-commands-btn-edit"),
            ID_VIEWER_BTN_RULE_DELETE => crate::fl!("dialog-registered-folders-btn-delete"),
            ID_VIEWER_BTN_RULE_UP => crate::fl!("dialog-registered-folders-btn-up"),
            _ => crate::fl!("dialog-registered-folders-btn-down"),
        };
        let builder = ControlBuilder::new(parent, dpi)
            .class(w!("BUTTON"))
            .text(&text)
            .rect(x, BTN_Y, w, BTN_H)
            .id(id);
        // The second and later buttons of the band are placed in the same group so that the arrow
        // keys move to the neighbor (#1697).
        if index == 0 {
            builder.build()?
        } else {
            builder.group_member(GroupMember::Button).build()?
        };
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-viewer-command-label"))
        .rect(LABEL.0, LABEL.1, LABEL.2, LABEL.3)
        .id(ID_VIEWER_COMMAND_LABEL)
        .build()?;

    let command = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&command_init)
        // ES_AUTOHSCROLL: lets a long path + arguments be typed and shown with horizontal
        // scrolling.
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(EDIT.0, EDIT.1, EDIT.2, EDIT.3)
        .id(ID_VIEWER_COMMAND_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-viewer-browse"))
        .rect(BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3)
        .id(ID_VIEWER_BTN_BROWSE)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &all_control_ids(), h_font);

    // While editing, **incomplete rows are kept too** (the narrowing in `viewer_rules()` is a
    // runtime one, and dropping them here would erase a half-typed registration every time the
    // settings are reopened).
    let rules = config
        .viewer
        .as_ref()
        .and_then(|viewer| viewer.rules.clone())
        .unwrap_or_default();
    let panel = ViewerPanel {
        container: parent,
        command,
        listbox,
        h_font,
        rules: RefCell::new(rules),
    };
    panel.populate();
    Ok(Box::new(panel))
}

impl ViewerPanel {
    /// Rebuilds the list box with the current dispatch rules.
    fn populate(&self) {
        unsafe {
            let _ = SendMessageW(self.listbox, LB_RESETCONTENT, None, None);
        }
        for rule in self.rules.borrow().iter() {
            let wide: Vec<u16> = list_label(rule)
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = SendMessageW(
                    self.listbox,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let idx = unsafe { SendMessageW(self.listbox, LB_GETCURSEL, None, None).0 };
        (idx >= 0).then_some(idx as usize)
    }

    fn select(&self, index: usize) {
        unsafe {
            let _ = SendMessageW(self.listbox, LB_SETCURSEL, Some(WPARAM(index)), None);
        }
    }

    fn handle_add(&self, window: HWND) {
        let Some(rule) = LaunchRuleEditDialog::show(window, self.h_font, None) else {
            return;
        };
        self.rules.borrow_mut().push(rule);
        self.populate();
        let last = self.rules.borrow().len() - 1;
        self.select(last);
    }

    fn handle_edit(&self, window: HWND) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let Some(current) = self.rules.borrow().get(index).cloned() else {
            return;
        };
        let Some(edited) = LaunchRuleEditDialog::show(window, self.h_font, Some(&current)) else {
            return;
        };
        self.rules.borrow_mut()[index] = edited;
        self.populate();
        self.select(index);
    }

    fn handle_delete(&self) {
        let Some(index) = self.selected_index() else {
            return;
        };
        {
            let mut rules = self.rules.borrow_mut();
            if index >= rules.len() {
                return;
            }
            rules.remove(index);
        }
        self.populate();
        // Leave the next row at the removed position (move up by one only when the last was
        // removed).
        let count = self.rules.borrow().len();
        if count > 0 {
            self.select(index.min(count - 1));
        }
    }

    /// Reordering. The order is the **evaluation order**, so this is not tidying the look but
    /// changing the priority of the dispatch.
    fn handle_move(&self, delta: isize) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let new_index = index as isize + delta;
        {
            let mut rules = self.rules.borrow_mut();
            if new_index < 0 || new_index as usize >= rules.len() {
                return;
            }
            rules.swap(index, new_index as usize);
        }
        self.populate();
        self.select(new_index as usize);
    }
}

/// One row shown in the list box. In the form `pattern → prefix`.
///
/// A missing side shows that fact instead of blank. If it were removed from the list or shown
/// blank, it would become "saved but gone" or "a row whose reason for not working is unclear"
/// (an incomplete row is dropped at runtime by `viewer_rules()`).
fn list_label(rule: &LaunchRuleConfig) -> String {
    let unset = crate::fl!("settings-viewer-rules-unset");
    let patterns = rule.patterns().unwrap_or(&unset);
    // There is not necessarily only one thing to open with (#1919). It is read the same way as in
    // the "Open with" panel.
    let commands = rule.commands();
    let first = commands.first().copied().unwrap_or(&unset);
    match commands.len() {
        0 | 1 => format!("{patterns}  →  {first}"),
        n => format!("{patterns}  →  {first}  (+{})", n - 1),
    }
}

impl SettingsPanel for ViewerPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // A blank is written out as `Some("")`, and an empty list as `Some(vec![])`. Collapsing
        // them to `None` would make serde's `skip_serializing_if` remove the key altogether,
        // leaving **the old config's value in place** ("I removed the registration but V still
        // opens it"). The "not registered" decision is made in one place by
        // `AppConfig::viewer_command` / `viewer_rules` with a whitespace trim.
        let mut viewer = config.viewer.clone().unwrap_or_default();
        viewer.command = Some(read_edit(self.command));
        viewer.rules = Some(self.rules.borrow().clone());
        config.viewer = Some(viewer);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |ctrl: HWND, r: (i32, i32, i32, i32)| unsafe {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(r.0, dpi),
                s(r.1, dpi),
                s(r.2, dpi),
                s(r.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        unsafe {
            for (id, x, y, w, h) in FIXED.iter().copied() {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, (x, y, w, h));
                }
            }
            for &(id, x, w) in BUTTONS {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, (x, BTN_Y, w, BTN_H));
                }
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &all_control_ids(), font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        match id {
            ID_VIEWER_BTN_RULE_ADD => self.handle_add(window),
            ID_VIEWER_BTN_RULE_EDIT => self.handle_edit(window),
            ID_VIEWER_BTN_RULE_DELETE => self.handle_delete(),
            ID_VIEWER_BTN_RULE_UP => self.handle_move(-1),
            ID_VIEWER_BTN_RULE_DOWN => self.handle_move(1),
            ID_VIEWER_BTN_BROWSE => {
                if let Some(path) =
                    browse_executable(window, &crate::fl!("settings-viewer-browse-title"))
                {
                    let text: Vec<u16> = quote_if_needed(&path)
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    unsafe {
                        let _ = SetWindowTextW(self.command, windows::core::PCWSTR(text.as_ptr()));
                    }
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_label_fits_in_every_catalog("settings-viewer-description", DESC.2, DESC.3);
        lc::assert_label_fits_in_every_catalog(
            "settings-viewer-rules-label",
            RULES_LABEL.2,
            RULES_LABEL.3,
        );
        lc::assert_label_fits_in_every_catalog("settings-viewer-command-label", LABEL.2, LABEL.3);
        lc::assert_button_fits_in_every_catalog("settings-viewer-browse", BROWSE.2);
        lc::assert_button_fits_in_every_catalog(
            "settings-user-commands-btn-add",
            (BTN_ADD_X, BTN_Y, BTN_W, BTN_H).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "settings-user-commands-btn-edit",
            (BTN_EDIT_X, BTN_Y, BTN_W, BTN_H).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "dialog-registered-folders-btn-delete",
            (BTN_DELETE_X, BTN_Y, BTN_W, BTN_H).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "dialog-registered-folders-btn-up",
            (BTN_UP_X, BTN_Y, BTN_ARROW_W, BTN_H).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "dialog-registered-folders-btn-down",
            (BTN_DOWN_X, BTN_Y, BTN_ARROW_W, BTN_H).2,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC,
            RULES_LABEL,
            LISTBOX,
            (BTN_ADD_X, BTN_Y, BTN_W, BTN_H),
            (BTN_EDIT_X, BTN_Y, BTN_W, BTN_H),
            (BTN_DELETE_X, BTN_Y, BTN_W, BTN_H),
            (BTN_UP_X, BTN_Y, BTN_ARROW_W, BTN_H),
            (BTN_DOWN_X, BTN_Y, BTN_ARROW_W, BTN_H),
            LABEL,
            EDIT,
            BROWSE,
        ]);
    }
    use crate::domain::config::ViewerConfig;

    fn rule(patterns: Option<&str>, command: Option<&str>) -> LaunchRuleConfig {
        LaunchRuleConfig {
            patterns: patterns.map(str::to_string),
            command: command.map(str::to_string),
            commands: None,
        }
    }

    /// The value the panel writes out is `Some("")` even for a blank. With `None`,
    /// `skip_serializing_if = "Option::is_none"` would remove the key altogether and the old
    /// config's registration would survive (i.e. `V` still opens it even though it was cleared in
    /// the settings).
    #[test]
    fn cleared_command_is_written_as_empty_not_absent() {
        let mut config = Config {
            viewer: Some(ViewerConfig {
                command: Some("notepad.exe".to_string()),
                rules: None,
            }),
            ..Default::default()
        };

        // Reproduce the write with the input field emptied, without creating controls.
        let mut viewer = config.viewer.clone().unwrap_or_default();
        viewer.command = Some(String::new());
        config.viewer = Some(viewer);

        assert_eq!(config.viewer.as_ref().unwrap().command.as_deref(), Some(""));
        assert_eq!(
            config.viewer_command(),
            None,
            "an empty string should resolve as not registered"
        );
    }

    /// A write that cleared all the dispatch rules is also `Some(vec![])` (#1384).
    ///
    /// Collapsing it to `None` would remove the key altogether and **the old config's rules would
    /// survive** — "`V` still opens with another app even though it was cleared in the settings"
    /// (the same type as `command`).
    #[test]
    fn cleared_rules_are_written_as_an_empty_list_not_absent() {
        let mut config = Config {
            viewer: Some(ViewerConfig {
                command: None,
                rules: Some(vec![rule(Some("*.log"), Some("tail.exe"))]),
            }),
            ..Default::default()
        };

        let mut viewer = config.viewer.clone().unwrap_or_default();
        viewer.rules = Some(Vec::new());
        config.viewer = Some(viewer);

        assert_eq!(
            config.viewer.as_ref().unwrap().rules.as_deref(),
            Some(&[][..]),
            "written out as an empty array (the key is not removed)"
        );
        assert!(config.viewer_rules().is_empty());
    }

    /// A row of the list shows the pattern and the prefix side by side, and an incomplete row is
    /// shown **without being removed**.
    ///
    /// Removing it would look like "saved, but gone when the settings were reopened" (the real
    /// entity remains).
    #[test]
    fn the_list_shows_every_rule_including_incomplete_ones() {
        crate::tests::i18n::init_i18n();

        assert_eq!(
            list_label(&rule(Some("*.log;*.txt"), Some("tail.exe"))),
            "*.log;*.txt  →  tail.exe"
        );
        let unset = crate::fl!("settings-viewer-rules-unset");
        assert_eq!(
            list_label(&rule(None, Some("tail.exe"))),
            format!("{unset}  →  tail.exe"),
            "a row is shown even when the pattern is empty"
        );
        assert_eq!(
            list_label(&rule(Some("*.log"), Some("   "))),
            format!("*.log  →  {unset}"),
            "a whitespace-only prefix is shown as \"(not set)\" (so it is clear the row is dropped at runtime)"
        );
    }

    /// The button band fits under the list and the buttons do not overlap each other. The fallback
    /// field is further below that.
    ///
    /// Overlapping would make an unpressable control (it shows up when the DPI is raised).
    #[test]
    fn the_controls_stack_without_overlapping() {
        assert!(
            RULES_LABEL.1 >= DESC.1 + DESC.3,
            "the description and the list heading overlap"
        );
        assert!(
            LISTBOX.1 >= RULES_LABEL.1 + RULES_LABEL.3,
            "the heading and the list overlap"
        );
        assert!(
            BTN_Y >= LISTBOX.1 + LISTBOX.3,
            "the buttons overlap the list"
        );
        assert!(
            LABEL.1 >= BTN_Y + BTN_H,
            "the fallback heading overlaps the button band"
        );
        assert!(
            EDIT.1 >= LABEL.1 + LABEL.3,
            "the fallback input field overlaps the heading"
        );
        for pair in BUTTONS.windows(2) {
            let (_, left_x, left_w) = pair[0];
            let (_, right_x, _) = pair[1];
            assert!(
                left_x + left_w <= right_x,
                "the buttons overlap horizontally: {left_x}+{left_w} > {right_x}"
            );
        }
        let (_, last_x, last_w) = *BUTTONS.last().unwrap();
        assert!(
            last_x + last_w <= LISTBOX.0 + LISTBOX.2,
            "the last button sticks out past the right edge of the list"
        );
        assert!(
            BROWSE.0 + BROWSE.2 <= LISTBOX.0 + LISTBOX.2,
            "\"Browse...\" sticks out past the right edge of the list"
        );
    }

    /// Control ids do not duplicate each other (font application and re-layout look them up by id).
    ///
    /// Uniqueness across the whole dialog is pinned separately by `settings_category_doc_test`.
    #[test]
    fn control_ids_are_unique_within_the_panel() {
        let ids = all_control_ids();
        let unique: std::collections::BTreeSet<i32> = ids.iter().copied().collect();
        assert_eq!(ids.len(), unique.len(), "ids are duplicated: {ids:?}");
    }
}
