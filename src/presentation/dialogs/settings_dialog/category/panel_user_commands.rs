//! The "External apps > User commands" panel (#867). It registers the external commands listed in
//! the `Ctrl+U` launcher.
//!
//! The contents of one entry (display name, executable, argument template, working directory) are
//! edited in [`UserCommandEditDialog`], and this panel handles only the **order and the count**.
//! The launcher lists entries in registration order, so the up / down buttons are an actual
//! reordering, not tidying the look.
//!
//! The source of the values is the [`RefCell`] under edit, and everything is written to the config
//! together when OK is pressed (so an edit that should be discarded on cancel never touches the
//! config).

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_NUMBER, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, LB_ADDSTRING,
    LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetWindowPos, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE, WS_VSCROLL,
};

use crate::domain::config::{
    AppConfig as Config, DEFAULT_LAUNCH_CONFIRM_THRESHOLD, MAX_LAUNCH_CONFIRM_THRESHOLD,
    UserCommandConfig,
};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::user_command_edit_dialog::UserCommandEditDialog;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are made unique across the whole dialog (#855). The 1000s are in use by the viewer.
pub const ID_UC_DESC_LABEL: i32 = 1100;
pub const ID_UC_LISTBOX: i32 = 1101;
pub const ID_UC_BTN_ADD: i32 = 1102;
pub const ID_UC_BTN_EDIT: i32 = 1103;
pub const ID_UC_BTN_DELETE: i32 = 1104;
pub const ID_UC_BTN_UP: i32 = 1105;
pub const ID_UC_BTN_DOWN: i32 = 1106;
pub const ID_UC_THRESHOLD_LABEL: i32 = 1107;
pub const ID_UC_THRESHOLD_EDIT: i32 = 1108;

/// 4 lines: en and de take 3, and de takes the fourth when the menu font is `Meiryo UI`
/// (`the_description_fits_in_every_catalog`).
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 80);
const LISTBOX: (i32, i32, i32, i32) = (CONTENT_X, 100, CONTENT_W, 206);
const BTN_Y: i32 = LISTBOX.1 + LISTBOX.3 + 12; // 318
const BTN_H: i32 = 30;
const BTN_W: i32 = 112;
const BTN_ARROW_W: i32 = 40;
const BTN_ADD_X: i32 = 16;
const BTN_EDIT_X: i32 = BTN_ADD_X + BTN_W + 8; // 136
const BTN_DELETE_X: i32 = BTN_EDIT_X + BTN_W + 8; // 256
const BTN_UP_X: i32 = BTN_DELETE_X + BTN_W + 8; // 376
const BTN_DOWN_X: i32 = BTN_UP_X + BTN_ARROW_W + 8; // 424
/// The count confirmation (#1345) is a separate matter from the order of the registrations, so it
/// is placed independently below the button band.
const THRESHOLD_LABEL: (i32, i32, i32, i32) = (CONTENT_X, BTN_Y + BTN_H + 12, CONTENT_W, 36);
const THRESHOLD_EDIT: (i32, i32, i32, i32) = (CONTENT_X, THRESHOLD_LABEL.1 + 40, 120, 24);

/// (id, x, width). Shared by creation and re-layout.
const BUTTONS: &[(i32, i32, i32)] = &[
    (ID_UC_BTN_ADD, BTN_ADD_X, BTN_W),
    (ID_UC_BTN_EDIT, BTN_EDIT_X, BTN_W),
    (ID_UC_BTN_DELETE, BTN_DELETE_X, BTN_W),
    (ID_UC_BTN_UP, BTN_UP_X, BTN_ARROW_W),
    (ID_UC_BTN_DOWN, BTN_DOWN_X, BTN_ARROW_W),
];

const ALL_IDS: [i32; 9] = [
    ID_UC_DESC_LABEL,
    ID_UC_LISTBOX,
    ID_UC_BTN_ADD,
    ID_UC_BTN_EDIT,
    ID_UC_BTN_DELETE,
    ID_UC_BTN_UP,
    ID_UC_BTN_DOWN,
    ID_UC_THRESHOLD_LABEL,
    ID_UC_THRESHOLD_EDIT,
];

/// The initial value shown in the confirmation threshold input field. `None` (left at the default)
/// is blank.
fn threshold_text(value: Option<i64>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// Rounds the typed threshold into the stored value. A blank is `None` (= default).
///
/// It is put in a function instead of being written directly inside `write_to_config` for the same
/// reason as `panel_editor`: `write_to_config` requires an HWND and cannot be called from a test.
/// If left inside, the test would have to copy the rounding, and **the copy would stay green even
/// with the implementation's clamp removed**.
fn clamp_threshold(typed: Option<i64>) -> Option<i64> {
    typed.map(|count| count.clamp(0, MAX_LAUNCH_CONFIRM_THRESHOLD))
}

/// Reads a numeric input field. A blank field is `None` (left at the default), and input that
/// cannot be read as a number also falls to `None`.
///
/// `ES_NUMBER` rejects anything but digits, so the only non-numeric input that gets here is
/// effectively "blank" and overflow.
fn read_number(hwnd: HWND) -> Option<i64> {
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return None;
    }
    let mut buffer = vec![0u16; length as usize + 1];
    let written = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..written.max(0) as usize])
        .trim()
        .parse::<i64>()
        .ok()
}

/// The panel of the User commands category.
pub struct UserCommandsPanel {
    container: HWND,
    listbox: HWND,
    threshold: HWND,
    h_font: HFONT,
    /// The registrations under edit (written to the config when OK is pressed).
    entries: RefCell<Vec<UserCommandConfig>>,
}

/// Creates the controls of the user commands panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-user-commands-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_UC_DESC_LABEL)
        .build()?;

    let listbox = ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("LISTBOX"))
        .ex_style(windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(
            WS_EX_CLIENTEDGE.0,
        ))
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
        .rect(LISTBOX.0, LISTBOX.1, LISTBOX.2, LISTBOX.3)
        .id(ID_UC_LISTBOX)
        .build()?;

    for (index, &(id, x, w)) in BUTTONS.iter().enumerate() {
        let text = match id {
            ID_UC_BTN_ADD => crate::fl!("settings-user-commands-btn-add"),
            ID_UC_BTN_EDIT => crate::fl!("settings-user-commands-btn-edit"),
            ID_UC_BTN_DELETE => crate::fl!("dialog-registered-folders-btn-delete"),
            ID_UC_BTN_UP => crate::fl!("dialog-registered-folders-btn-up"),
            _ => crate::fl!("dialog-registered-folders-btn-down"),
        };
        let builder = ControlBuilder::new(parent, dpi)
            .class(windows::core::w!("BUTTON"))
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
        .text(&crate::fl!(
            "settings-user-commands-threshold-label",
            default = DEFAULT_LAUNCH_CONFIRM_THRESHOLD.to_string()
        ))
        .rect(
            THRESHOLD_LABEL.0,
            THRESHOLD_LABEL.1,
            THRESHOLD_LABEL.2,
            THRESHOLD_LABEL.3,
        )
        .id(ID_UC_THRESHOLD_LABEL)
        .build()?;

    let threshold = ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("EDIT"))
        .text(&threshold_text(
            config
                .user_command
                .as_ref()
                .and_then(|c| c.confirm_threshold),
        ))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            THRESHOLD_EDIT.0,
            THRESHOLD_EDIT.1,
            THRESHOLD_EDIT.2,
            THRESHOLD_EDIT.3,
        )
        .id(ID_UC_THRESHOLD_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    // While editing, **incomplete registrations are kept too** (the narrowing in `user_commands()`
    // is a runtime one, and dropping them here would erase a half-typed registration every time
    // the settings are reopened).
    let entries = config.user_commands.clone().unwrap_or_default();
    let panel = UserCommandsPanel {
        container: parent,
        listbox,
        threshold,
        h_font,
        entries: RefCell::new(entries),
    };
    panel.populate();
    Ok(Box::new(panel))
}

impl UserCommandsPanel {
    /// Rebuilds the list box with the current registrations.
    fn populate(&self) {
        unsafe {
            let _ = SendMessageW(self.listbox, LB_RESETCONTENT, None, None);
        }
        for entry in self.entries.borrow().iter() {
            let wide: Vec<u16> = list_label(entry)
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
        let siblings = self.entries.borrow().clone();
        let Some(entry) = UserCommandEditDialog::show(window, self.h_font, None, siblings, None)
        else {
            return;
        };
        self.entries.borrow_mut().push(entry);
        self.populate();
        let last = self.entries.borrow().len() - 1;
        self.select(last);
    }

    fn handle_edit(&self, window: HWND) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let siblings = self.entries.borrow().clone();
        let Some(current) = siblings.get(index).cloned() else {
            return;
        };
        // The **position** of the row under edit is passed too. The alias validation is done by
        // building "what it becomes if that row is replaced", so the position is needed (#1344 /
        // PR #1534 review P2).
        let Some(edited) =
            UserCommandEditDialog::show(window, self.h_font, Some(&current), siblings, Some(index))
        else {
            return;
        };
        self.entries.borrow_mut()[index] = edited;
        self.populate();
        self.select(index);
    }

    fn handle_delete(&self) {
        let Some(index) = self.selected_index() else {
            return;
        };
        {
            let mut entries = self.entries.borrow_mut();
            if index >= entries.len() {
                return;
            }
            entries.remove(index);
        }
        self.populate();
        // Leave the next row at the removed position (move up by one only when the last was
        // removed).
        let count = self.entries.borrow().len();
        if count > 0 {
            self.select(index.min(count - 1));
        }
    }

    fn handle_move(&self, delta: isize) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let new_index = index as isize + delta;
        {
            let mut entries = self.entries.borrow_mut();
            if new_index < 0 || new_index as usize >= entries.len() {
                return;
            }
            entries.swap(index, new_index as usize);
        }
        self.populate();
        self.select(new_index as usize);
    }
}

/// One row shown in the list box. It lines up the display name, the alias and the executable.
///
/// The executable is shown too so that registrations with the same display name but different
/// targets (32-bit / 64-bit builds, etc.) can be told apart. A registration whose display name is
/// empty (= does not appear in the launcher) shows that fact in place of the name — removing it
/// from the list would look like "saved but gone".
///
/// The alias (#1344) is appended in square brackets only for registrations that have one. If it
/// could not be told without opening, checking "which ones got a name" would mean opening the edit
/// dialog one entry at a time.
fn list_label(entry: &UserCommandConfig) -> String {
    let name = entry
        .display_name()
        .map(str::to_string)
        .unwrap_or_else(|| crate::fl!("settings-user-commands-unnamed"));
    let name = match entry.alias() {
        Some(alias) => format!("{name} [{alias}]"),
        None => name,
    };
    match (entry.program(), entry.steps()) {
        (Some(program), _) => format!("{name}  —  {program}"),
        (None, steps) if !steps.is_empty() => format!("{name}  —  {}", steps.join(" ")),
        _ => name,
    }
}

impl SettingsPanel for UserCommandsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // Even when empty, write out `Some(vec![])`. Collapsing it to `None` would make
        // `skip_serializing_if = "Option::is_none"` remove the key altogether, and **the old
        // config's registrations would survive** (i.e. they still appear in the launcher even
        // though they were cleared in the settings; the same type as #855).
        config.user_commands = Some(self.entries.borrow().clone());

        // clone-modify-write (the convention of `SettingsPanel::write_to_config`). It is a separate
        // section from the array of registrations, so only one of them is rewritten.
        let mut options = config.user_command.clone().unwrap_or_default();
        options.confirm_threshold = clamp_threshold(read_number(self.threshold));
        config.user_command = Some(options);
    }

    fn reposition(&self, dpi: u32) {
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
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_UC_DESC_LABEL) {
                place(ctrl, DESC);
            }
            for &(id, x, w) in BUTTONS {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, (x, BTN_Y, w, BTN_H));
                }
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_UC_THRESHOLD_LABEL) {
                place(ctrl, THRESHOLD_LABEL);
            }
        }
        place(self.listbox, LISTBOX);
        place(self.threshold, THRESHOLD_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        match id {
            ID_UC_BTN_ADD => self.handle_add(window),
            ID_UC_BTN_EDIT => self.handle_edit(window),
            ID_UC_BTN_DELETE => self.handle_delete(),
            ID_UC_BTN_UP => self.handle_move(-1),
            ID_UC_BTN_DOWN => self.handle_move(1),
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

        lc::assert_label_fits_in_every_catalog(
            "settings-user-commands-description",
            DESC.2,
            DESC.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-user-commands-threshold-label",
            THRESHOLD_LABEL.2,
            THRESHOLD_LABEL.3,
        );
        lc::assert_button_fits_in_every_catalog("settings-user-commands-btn-add", BTN_W);
        lc::assert_button_fits_in_every_catalog("settings-user-commands-btn-edit", BTN_W);
        lc::assert_button_fits_in_every_catalog("dialog-registered-folders-btn-delete", BTN_W);
        lc::assert_button_fits_in_every_catalog("dialog-registered-folders-btn-up", BTN_ARROW_W);
        lc::assert_button_fits_in_every_catalog("dialog-registered-folders-btn-down", BTN_ARROW_W);
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC,
            LISTBOX,
            (BTN_ADD_X, BTN_Y, BTN_W, BTN_H),
            (BTN_EDIT_X, BTN_Y, BTN_W, BTN_H),
            (BTN_DELETE_X, BTN_Y, BTN_W, BTN_H),
            (BTN_UP_X, BTN_Y, BTN_ARROW_W, BTN_H),
            (BTN_DOWN_X, BTN_Y, BTN_ARROW_W, BTN_H),
            THRESHOLD_LABEL,
            THRESHOLD_EDIT,
        ]);
    }

    fn entry(name: Option<&str>, program: Option<&str>) -> UserCommandConfig {
        UserCommandConfig {
            name: name.map(str::to_string),
            alias: None,
            program: program.map(str::to_string),
            args: None,
            working_dir: None,
            patterns: None,
            when: None,
            context_menus: None,
            per_item: None,
            steps: None,
        }
    }

    fn aliased(name: &str, alias: &str, program: &str) -> UserCommandConfig {
        UserCommandConfig {
            alias: Some(alias.to_string()),
            ..entry(Some(name), Some(program))
        }
    }

    /// A registration with only steps (#1536) lines up the steps in place of the executable.
    #[test]
    fn list_label_shows_steps_for_a_steps_entry() {
        crate::tests::i18n::init_i18n();
        let steps_entry = UserCommandConfig {
            steps: Some(vec!["select-all".to_string(), "clipboard-copy".to_string()]),
            ..entry(Some("copy all"), None)
        };
        assert_eq!(
            list_label(&steps_entry),
            "copy all  —  select-all clipboard-copy"
        );
    }

    /// A row of the list shows the display name and the executable side by side, and a registration
    /// without a name is shown **without being removed**.
    ///
    /// Removing it would look like "saved, but gone when the settings were reopened" (the real
    /// entity remains).
    #[test]
    fn the_list_shows_every_entry_including_incomplete_ones() {
        crate::tests::i18n::init_i18n();

        assert_eq!(
            list_label(&entry(Some("差分"), Some("diff.exe"))),
            "差分  —  diff.exe"
        );
        // A registration with an alias (#1344) can be recognized in the list without opening it.
        assert_eq!(
            list_label(&aliased("差分", "win-merge", "diff.exe")),
            "差分 [win-merge]  —  diff.exe"
        );
        // A registration without a name also appears as a row (a half-typed one with only the
        // executable written).
        let unnamed = list_label(&entry(None, Some("diff.exe")));
        assert!(
            unnamed.ends_with("diff.exe"),
            "the executable is shown: {unnamed}"
        );
        assert_ne!(
            unnamed, "  —  diff.exe",
            "even when the name field is empty, that fact is shown instead of blank"
        );
    }

    /// The button band fits under the list box and the buttons do not overlap each other.
    ///
    /// Overlapping would make an unpressable button (it shows up when the DPI is raised).
    #[test]
    fn the_buttons_sit_below_the_list_without_overlapping() {
        assert!(
            BTN_Y >= LISTBOX.1 + LISTBOX.3,
            "the buttons overlap the list"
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
    }

    /// The confirmation-count field fits below the button band and does not go past the bottom
    /// edge of the panel (the button area) (#1345).
    ///
    /// If it did, the input field would be hidden behind the OK / Cancel band and become a
    /// **setting that cannot be touched**. It shows up when the DPI is raised, so it goes unnoticed
    /// by eye at 96 DPI alone.
    #[test]
    fn the_threshold_field_sits_below_the_buttons_and_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        assert!(
            THRESHOLD_LABEL.1 >= BTN_Y + BTN_H,
            "the confirmation-count heading overlaps the button band"
        );
        assert!(
            THRESHOLD_EDIT.1 >= THRESHOLD_LABEL.1 + THRESHOLD_LABEL.3,
            "the input field overlaps the heading"
        );
        assert!(
            THRESHOLD_EDIT.1 + THRESHOLD_EDIT.3 <= CONTENT_BOTTOM,
            "the input field sticks out past the bottom of the content frame: {} > {CONTENT_BOTTOM}",
            THRESHOLD_EDIT.1 + THRESHOLD_EDIT.3
        );
    }

    /// The threshold is clamped on the write side too (#1345; the same table as `panel_editor`).
    ///
    /// `0` is not rounded up to the lower bound because it is the user's explicit "do not ask for
    /// confirmation".
    #[test]
    fn the_threshold_is_clamped_on_write() {
        assert_eq!(clamp_threshold(None), None, "a blank stays at the default");
        assert_eq!(clamp_threshold(Some(0)), Some(0), "0 means no confirmation");
        assert_eq!(clamp_threshold(Some(25)), Some(25));
        assert_eq!(
            clamp_threshold(Some(-5)),
            Some(0),
            "a negative value is pulled to 0 (no confirmation)"
        );
        assert_eq!(
            clamp_threshold(Some(MAX_LAUNCH_CONFIRM_THRESHOLD + 1)),
            Some(MAX_LAUNCH_CONFIRM_THRESHOLD)
        );
    }

    /// The input field's initial value shows the stored value as it is, and unset is blank (= left
    /// at the default).
    ///
    /// If the default (10) were written in and shown when unset, **merely opening it once and
    /// pressing OK would turn it into an explicit setting** — even if the default is changed
    /// next, only that environment would stay at the old value.
    #[test]
    fn an_unset_threshold_shows_as_an_empty_field() {
        assert_eq!(threshold_text(None), "");
        assert_eq!(threshold_text(Some(0)), "0");
        assert_eq!(threshold_text(Some(25)), "25");
    }
}
