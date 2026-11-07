//! The dialog for adding and editing one launch dispatch rule (#1384 / #1358).
//!
//! It is opened from the "Viewer" panel ([`panel_viewer`]) and the "Open with" panel
//! ([`panel_open`]) of the settings dialog. It edits two values — the file name pattern to match,
//! and the prefix of the command line to launch.
//!
//! **The wording is the same whichever panel opens it.** This dialog deals only with the single
//! line "open this name with this application", and which command's table it belongs to (`V` or
//! `X`) is said by the heading on the panel side. If the wording were split per command, the same
//! input field would read as if it had a different convention.
//!
//! The quoting of the path chosen with "Browse..." and the reading of the input fields borrow
//! [`executable_prefix`](crate::presentation::dialogs::settings_dialog::category::executable_prefix).
//! If this module kept its own copy, it would create a difference that cannot be explained to the
//! user — **the same notation works in the fallback field but not in a dispatch row** (the same
//! convention as #855 / #1490).
//!
//! [`panel_viewer`]: crate::presentation::dialogs::settings_dialog::category::panel_viewer
//! [`panel_open`]: crate::presentation::dialogs::settings_dialog::category::panel_open

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{EM_SCROLLCARET, EM_SETSEL};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_MULTILINE, ES_WANTRETURN, GetDlgItem, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::w;

use crate::domain::config::LaunchRuleConfig;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{BUTTON_AREA_TOP_MARGIN, LABEL_LINE_H};
use crate::presentation::dialogs::settings_dialog::category::executable_prefix::{
    browse_executable, quote_if_needed, read_edit,
};

const ID_PATTERNS_LABEL: i32 = 101;
const ID_PATTERNS_EDIT: i32 = 102;
const ID_COMMAND_LABEL: i32 = 103;
const ID_COMMAND_EDIT: i32 = 104;
const ID_COMMAND_BROWSE: i32 = 105;
const ID_HINT: i32 = 106;
const ID_OK_BTN: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

/// The prefix is "the path of the executable + arguments", so the standard 400 is too narrow.
const DIALOG_WIDTH: i32 = 480;
const MARGIN: i32 = 20;
const FIELD_X: i32 = MARGIN;
const FIELD_W: i32 = DIALOG_WIDTH - MARGIN * 2;
const EDIT_H: i32 = 22;
const LABEL_H: i32 = 20;
const LABEL_EDIT_GAP: i32 = 2;
const FIELD_GAP: i32 = 12;
const BROWSE_W: i32 = 130;
/// Only the prefix field is narrower, to make room for the "Browse..." button on its right.
const COMMAND_EDIT_W: i32 = FIELD_W - BROWSE_W - 8;
/// The number of lines visible in the prefix field (#1919).
///
/// One prefix is written per line, and when two or more are written a selection menu appears at
/// open time. **If only one line were visible, the screen would not show that "several can be
/// written"**, so a height of several lines is taken by default.
const COMMAND_EDIT_LINES: i32 = 4;
const COMMAND_EDIT_H: i32 = EDIT_H * COMMAND_EDIT_LINES;

const PATTERNS_LABEL_Y: i32 = 12;
const PATTERNS_EDIT_Y: i32 = PATTERNS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const COMMAND_LABEL_Y: i32 = PATTERNS_EDIT_Y + EDIT_H + FIELD_GAP;
const COMMAND_EDIT_Y: i32 = COMMAND_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const HINT_Y: i32 = COMMAND_EDIT_Y + COMMAND_EDIT_H + FIELD_GAP;
/// The number of logical lines of the hint. It must be **the same number** as the lines that
/// [`hint_text`] joins with `\r\n`.
const HINT_LINES: i32 = 4;
/// The maximum number of lines one logical line can occupy by wrapping.
///
/// **Counting the explicit line breaks is not enough.** If one line does not fit in [`FIELD_W`],
/// it wraps and occupies 2 lines, and if the reservation falls short the bottom edge is silently
/// cut off outside the frame (the legend of #867 held only by accident, because each of its lines
/// was short). There are lines that take 3 lines in German, so 3 is taken, and that they
/// fit is pinned by `the_hint_fits_the_reserved_height_in_every_catalog`, which measures the text.
const HINT_MAX_ROWS_PER_LINE: i32 = 3;
const HINT_H: i32 = LABEL_LINE_H * HINT_LINES * HINT_MAX_ROWS_PER_LINE;
const BUTTON_Y: i32 = HINT_Y + HINT_H + FIELD_GAP + BUTTON_AREA_TOP_MARGIN;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

/// The layout of (id, x, y, w, h) based on 96 DPI. Shared by creation and the repositioning at a
/// DPI change (if they were written separately, fixing only one would give "the layout breaks
/// when the DPI changes").
const FIELD_LAYOUT: &[(i32, i32, i32, i32, i32)] = &[
    (
        ID_PATTERNS_LABEL,
        FIELD_X,
        PATTERNS_LABEL_Y,
        FIELD_W,
        LABEL_H,
    ),
    (ID_PATTERNS_EDIT, FIELD_X, PATTERNS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_COMMAND_LABEL, FIELD_X, COMMAND_LABEL_Y, FIELD_W, LABEL_H),
    (
        ID_COMMAND_EDIT,
        FIELD_X,
        COMMAND_EDIT_Y,
        COMMAND_EDIT_W,
        COMMAND_EDIT_H,
    ),
    (
        ID_COMMAND_BROWSE,
        FIELD_X + COMMAND_EDIT_W + 8,
        COMMAND_EDIT_Y,
        BROWSE_W,
        EDIT_H,
    ),
    (ID_HINT, FIELD_X, HINT_Y, FIELD_W, HINT_H),
];

fn all_control_ids() -> Vec<i32> {
    FIELD_LAYOUT
        .iter()
        .map(|(id, ..)| *id)
        .chain([ID_OK_BTN, ID_CANCEL_BTN])
        .collect()
}

/// The i18n keys that make up the hint ([`HINT_LINES`] lines).
///
/// The way of reading is identical to the instant filter (`/`), so no separate explanation is
/// written here and it just says "same notation". The order is kept here so that the test pinning
/// the height estimate can look up the same table.
const HINT_KEYS: [&str; HINT_LINES as usize] = [
    "launch-rule-edit-hint-example",
    "launch-rule-edit-hint-mask",
    "launch-rule-edit-hint-substring",
    "launch-rule-edit-hint-multiple",
];

/// The explanation of how to write a pattern ([`HINT_LINES`] lines joined with line breaks).
fn hint_text() -> String {
    HINT_KEYS
        .iter()
        .map(|key| crate::infrastructure::i18n::tr(key))
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// Splits the text of the prefix field into a list of one entry per line (#1919). Empty lines and
/// lines of only whitespace are dropped.
///
/// The way of reading is aligned with the same convention as the auto-refresh exclusions and the
/// icon extension specification (`panel_watch` / `panel_icons`) — **a multi-line field is "one
/// entry per line, empty lines ignored"**. If only this place split differently, fields that look
/// the same would mean different things in different places.
fn commands_from_text(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Turns one dispatch rule into the string shown in the prefix field (#1919). The inverse of
/// [`commands_from_text`].
///
/// It is handed to an EDIT, so the line break is `\r\n`. Passing only `\n` is displayed collapsed
/// into one line.
fn text_from_commands(rule: &LaunchRuleConfig) -> String {
    rule.commands().join("\r\n")
}

/// Builds one dispatch rule from the two values of the input fields. If it cannot be built, it
/// returns **the id of the missing field**.
///
/// Both fields are required. If it were saved with either one missing, that row would be dropped
/// at run time by `AppConfig::viewer_rules()` and **the dispatch would have no effect** — to avoid
/// creating "it saved but has no effect", it is stopped here and the reason is shown. The prefix
/// field is treated the same as empty **when it has no usable line at all**.
///
/// **Whitespace only is treated as "empty", and the value to be saved is trimmed too.** The value
/// has been trimmed by [`read_edit`] before it gets here, but if that guarantee were left with
/// another module, the moment that module stopped trimming this place would silently start saving
/// whitespace-only rows (= the "row with no effect" above would be back). If the judgment and the
/// saved value are aligned in this one place, it holds regardless of the implementation of
/// `read_edit`. Whitespace in between separates the arguments, so it is kept.
///
/// The second and later lines go into `commands` (#1919). **When only one line was written,
/// `commands` is `None`** — writing `Some(vec![])` would make the TOML of a row that registers
/// only one entry differ from what it was at #1358.
///
/// It is a pure function that takes no `HWND`, so that it can be verified without creating
/// controls.
fn rule_from_inputs(patterns: &str, commands_text: &str) -> Result<LaunchRuleConfig, i32> {
    if patterns.trim().is_empty() {
        return Err(ID_PATTERNS_EDIT);
    }
    let mut commands = commands_from_text(commands_text).into_iter();
    let Some(first) = commands.next() else {
        return Err(ID_COMMAND_EDIT);
    };
    let rest: Vec<String> = commands.collect();
    Ok(LaunchRuleConfig {
        patterns: Some(patterns.trim().to_string()),
        command: Some(first),
        commands: (!rest.is_empty()).then_some(rest),
    })
}

struct DialogState {
    result: Option<LaunchRuleConfig>,
    initial: LaunchRuleConfig,
    /// The title of this window (add / edit). **The same one** is used for the modal when input is
    /// refused.
    ///
    /// The value that `show()` selected is held here because if `reject()` hard-coded one of the
    /// keys, an error titled "Edit rule" would appear while adding (confirmed on a real machine).
    title: String,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // Without ES_AUTOHSCROLL, a single-line EDIT discards key input at the right edge of the
        // display width (#985). Both fields handle long paths and arguments, so both need it.
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        // The prefix field is multi-line, one entry per line (#1919). **Without ES_WANTRETURN,
        // Enter goes to the default button (OK) and a line break cannot be entered** (the same as
        // the extension field of `panel_icons`).
        let command_edit_style = edit_style
            | WS_VSCROLL
            | WINDOW_STYLE(ES_MULTILINE as u32)
            | WINDOW_STYLE(ES_WANTRETURN as u32);

        for (ctrl_id, x, y, w, h) in FIELD_LAYOUT.iter().copied() {
            let text = match ctrl_id {
                ID_PATTERNS_LABEL => crate::fl!("launch-rule-edit-label-patterns"),
                ID_COMMAND_LABEL => crate::fl!("launch-rule-edit-label-command"),
                ID_COMMAND_BROWSE => crate::fl!("settings-viewer-browse"),
                ID_HINT => hint_text(),
                _ => String::new(),
            };
            let mut builder = ControlBuilder::new(window, dpi)
                .text(&text)
                .rect(x, y, w, h)
                .id(ctrl_id);
            builder = match ctrl_id {
                ID_PATTERNS_EDIT => builder
                    .class(w!("EDIT"))
                    .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                    .style(edit_style),
                ID_COMMAND_EDIT => builder
                    .class(w!("EDIT"))
                    .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                    .style(command_edit_style),
                ID_COMMAND_BROWSE => builder.class(w!("BUTTON")).style(WS_CHILD | WS_VISIBLE),
                _ => builder,
            };
            builder.build()?;
        }

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-ok"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(btn_xs[0], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_OK_BTN)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            // The second of the button band. Keep the Win32 convention that the arrow keys move to
            // the neighboring button (#1697).
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(btn_xs[1], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CANCEL_BTN)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &all_control_ids(), h_font);
        Ok(())
    }

    fn set_text(window: HWND, ctrl_id: i32, text: &str) {
        let encoded: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(encoded.as_ptr()));
            }
        }
    }

    /// Scrolls the multi-line field to a position where **its end is visible** (#1919).
    ///
    /// `SetWindowTextW` returns the scroll position to the top, so pressing "Browse..." in a state
    /// beyond [`COMMAND_EDIT_LINES`] lines would hide the added line outside the frame and **look
    /// as if nothing happened**. Place the caret at the end and then scroll it into view.
    fn scroll_to_end(window: HWND, ctrl_id: i32) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                // `EM_SETSEL` with (-1, -1) means "to the end with no selection".
                let _ = SendMessageW(ctrl, EM_SETSEL, Some(WPARAM(usize::MAX)), Some(LPARAM(-1)));
                let _ = SendMessageW(ctrl, EM_SCROLLCARET, None, None);
            }
        }
    }

    fn get_text(window: HWND, ctrl_id: i32) -> String {
        unsafe {
            GetDlgItem(Some(window), ctrl_id)
                .map(read_edit)
                .unwrap_or_default()
        }
    }

    /// Validates the input and gathers it into one dispatch rule. Both fields are required.
    ///
    /// The body of the judgment is [`rule_from_inputs`] (a form that can be verified without
    /// creating controls).
    fn validate_and_collect(&self, window: HWND) -> Option<LaunchRuleConfig> {
        let patterns = Self::get_text(window, ID_PATTERNS_EDIT);
        let command = Self::get_text(window, ID_COMMAND_EDIT);

        match rule_from_inputs(&patterns, &command) {
            Ok(rule) => Some(rule),
            Err(ctrl_id) => {
                self.reject(window, ctrl_id);
                None
            }
        }
    }

    /// Refuses the input, shows the reason and returns focus to the relevant field.
    fn reject(&self, window: HWND, ctrl_id: i32) {
        DialogHelper::show_error_message(
            window,
            &self.title,
            &crate::fl!("launch-rule-edit-error-required"),
        );
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("LaunchRuleEditDialog: failed to create controls: {e}");
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        let initial = self.initial.clone();
        Self::set_text(
            window,
            ID_PATTERNS_EDIT,
            initial.patterns.as_deref().unwrap_or(""),
        );
        // Show the prefix one entry per line (#1919). If only `command` were shown, opening a row
        // that has a second or later entry and pressing OK would make those disappear.
        Self::set_text(window, ID_COMMAND_EDIT, &text_from_commands(&initial));
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_PATTERNS_EDIT) {
                let _ = SetFocus(Some(ctrl));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_OK_BTN => {
                if let Some(result) = self.validate_and_collect(window) {
                    self.result = Some(result);
                    DialogHelper::restore_parent_and_close(window);
                }
            }
            ID_CANCEL_BTN => DialogHelper::restore_parent_and_close(window),
            ID_COMMAND_BROWSE => {
                if let Some(path) =
                    browse_executable(window, &crate::fl!("launch-rule-edit-browse-title"))
                {
                    // The prefix is placed as is at the head at launch time, so a path that
                    // contains whitespace is quoted here (the same treatment as the fallback
                    // field).
                    //
                    // **Existing lines are not erased; one line is appended at the end** (#1919).
                    // If the whole field were replaced, "Browse..." pressed to choose a second
                    // application would erase the first. If the field is empty, the one line added
                    // becomes the whole, so the use of registering only one entry is unchanged.
                    let mut commands = commands_from_text(&Self::get_text(window, ID_COMMAND_EDIT));
                    commands.push(quote_if_needed(&path));
                    Self::set_text(window, ID_COMMAND_EDIT, &commands.join("\r\n"));
                    Self::scroll_to_end(window, ID_COMMAND_EDIT);
                }
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &all_control_ids(), new_font);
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

            for (ctrl_id, x, y, w, h) in FIELD_LAYOUT.iter().copied() {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, new_dpi),
                        s(y, new_dpi),
                        s(w, new_dpi),
                        s(h, new_dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }

            let btn_xs =
                DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, new_dpi), 2, new_dpi);
            for (ctrl_id, x) in [(ID_OK_BTN, btn_xs[0]), (ID_CANCEL_BTN, btn_xs[1])] {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, new_dpi),
                        s(96, new_dpi),
                        s(30, new_dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

pub struct LaunchRuleEditDialog;

impl LaunchRuleEditDialog {
    /// Shows a modal dialog that adds or edits one dispatch rule.
    ///
    /// If `initial` is `Some`, it is edit mode (the values are shown initially). It returns the
    /// input on OK and `None` on Cancel.
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial: Option<&LaunchRuleConfig>,
    ) -> Option<LaunchRuleConfig> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let title = if initial.is_some() {
            crate::fl!("launch-rule-edit-title-edit")
        } else {
            crate::fl!("launch-rule-edit-title-add")
        };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            initial: initial.cloned().unwrap_or_default(),
            title: title.clone(),
            h_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerLaunchRuleEditDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                DialogHelper::run_modal_loop(parent, hwnd);
                let state = unsafe { Rc::from_raw(state_ptr) };
                state.borrow_mut().result.take()
            }
            Err(e) => {
                log::error!("LaunchRuleEditDialog: failed to create window: {e}");
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The labels, the Browse button and the OK / Cancel buttons fit, in every catalog (#2988).
    /// (The hint lines are pinned by `the_hint_fits_the_reserved_height_in_every_catalog`.)
    #[test]
    fn launch_rule_edit_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_label_fits_in_every_catalog,
        };

        for key in [
            "launch-rule-edit-label-patterns",
            "launch-rule-edit-label-command",
        ] {
            assert_label_fits_in_every_catalog(key, FIELD_W, LABEL_H);
        }
        assert_button_fits_in_every_catalog("settings-viewer-browse", BROWSE_W);
        assert_button_fits_in_every_catalog("common-ok", 96);
        assert_button_fits_in_every_catalog("common-cancel", 96);
    }

    /// The number of logical lines of the hint matches [`HINT_LINES`], and every text comes from
    /// i18n.
    #[test]
    fn the_hint_is_built_from_every_key_it_declares() {
        crate::tests::i18n::init_i18n();

        let hint = hint_text();
        assert_eq!(
            hint.lines().count(),
            HINT_LINES as usize,
            "the number of logical lines of the hint disagrees with the declaration: {hint}"
        );
        for key in HINT_KEYS {
            let text = crate::infrastructure::i18n::tr(key);
            assert_ne!(
                text, key,
                "{key} is not in i18n (the key itself was returned)"
            );
            assert!(
                hint.contains(&text),
                "the text of {key} is not in the hint: {hint}"
            );
        }
    }

    /// The hint fits in the reserved height **including wrapping**, in every catalog, at every
    /// common DPI and with every font the dialog uses.
    ///
    /// Counting only the explicit line breaks is meaningless — if one line exceeds [`FIELD_W`] it
    /// wraps and occupies 2 lines, and if the reservation falls short the bottom edge is silently
    /// cut off outside the frame. What would really hurt if cut off is the line "a notation
    /// without wildcards is a substring match", **the line most likely to cause a
    /// misunderstanding**, so it is made to fail here when the text is lengthened.
    ///
    /// Each line may take [`HINT_MAX_ROWS_PER_LINE`] rows, and the reservation holds that many for
    /// every line, so measuring the lines one by one covers the whole label.
    #[test]
    fn the_hint_fits_the_reserved_height_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants::assert_label_fits_in_every_catalog;

        for key in HINT_KEYS {
            assert_label_fits_in_every_catalog(key, FIELD_W, LABEL_LINE_H * HINT_MAX_ROWS_PER_LINE);
        }
    }

    /// **Whitespace-only input is refused as "empty"** (PR #1905 review P2).
    ///
    /// If it were let through, that row would be dropped at run time by
    /// `AppConfig::viewer_rules()` and become "it saved but the dispatch has no effect" — exactly
    /// what this dialog prevents. The id of the refused field is checked as well because, if the
    /// field focus returns to differed, the user would not know which one to fix.
    #[test]
    fn blank_and_whitespace_only_inputs_are_rejected() {
        // (pattern, prefix, the field focus returns to, description)
        let cases = [
            ("", "v.exe", ID_PATTERNS_EDIT, "the pattern is empty"),
            ("   ", "v.exe", ID_PATTERNS_EDIT, "whitespace-only pattern"),
            (
                "\t \u{3000}",
                "v.exe",
                ID_PATTERNS_EDIT,
                "full-width whitespace and tabs are empty too",
            ),
            ("*.log", "", ID_COMMAND_EDIT, "the prefix is empty"),
            ("*.log", "  ", ID_COMMAND_EDIT, "whitespace-only prefix"),
            // When both are missing, return to the pattern field, which is looked at first.
            ("  ", "  ", ID_PATTERNS_EDIT, "both are whitespace only"),
        ];

        for (patterns, command, expected_ctrl, desc) in cases {
            assert_eq!(
                rule_from_inputs(patterns, command),
                Err(expected_ctrl),
                "{desc}: should be rejected"
            );
        }
    }

    /// If both are present it passes, and is saved with **leading and trailing whitespace dropped**
    /// (whitespace in between separates the arguments, so it is kept).
    #[test]
    fn a_complete_rule_is_accepted_with_its_edges_trimmed() {
        assert_eq!(
            rule_from_inputs("  *.log;*.txt  ", r#"  "C:\a b\v.exe" -readonly  "#),
            Ok(LaunchRuleConfig {
                patterns: Some("*.log;*.txt".to_string()),
                command: Some(r#""C:\a b\v.exe" -readonly"#.to_string()),
                commands: None,
            })
        );
    }

    /// The prefix field is one entry per line (#1919). The second and later lines go into
    /// `commands`.
    ///
    /// Leading and trailing whitespace of each line is dropped, and empty lines are skipped. **If
    /// only one line is written, `commands` is `None`** — writing `Some(vec![])` would make the
    /// TOML of a row that registers only one entry differ from what it was at #1358.
    #[test]
    fn several_lines_become_the_second_and_later_commands() {
        assert_eq!(
            rule_from_inputs("*.md", "  md.exe  \r\n\r\n  code.exe\r\nnotepad.exe  "),
            Ok(LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some("md.exe".to_string()),
                commands: Some(vec!["code.exe".to_string(), "notepad.exe".to_string()]),
            })
        );

        assert_eq!(
            rule_from_inputs("*.md", "md.exe"),
            Ok(LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some("md.exe".to_string()),
                commands: None,
            }),
            "`commands` is not written for a single line"
        );
    }

    /// A prefix field with only blank lines is treated the same as an "empty field" (#1919).
    ///
    /// Because of the line breaks it does not become empty with `trim`, so it has to be **split
    /// into lines and then counted**. If this is gotten wrong, a field of only line breaks passes
    /// as "one entry is written" and becomes a row that is dropped at run time.
    #[test]
    fn a_command_field_of_blank_lines_is_rejected() {
        for text in ["\r\n\r\n", "  \r\n\t\r\n\u{3000}"] {
            assert_eq!(
                rule_from_inputs("*.md", text),
                Err(ID_COMMAND_EDIT),
                "{text:?} is the same as an empty field"
            );
        }
    }

    /// A row opened for editing is shown in the field **with its second and later entries kept**
    /// and round-trips (#1919).
    ///
    /// If only `command` were shown, opening a row with several registered entries and pressing OK
    /// would make the second and later entries disappear (`rule_from_inputs` can only build what
    /// is visible in the field).
    #[test]
    fn editing_a_multi_command_rule_round_trips_through_the_field() {
        let rule = LaunchRuleConfig {
            patterns: Some("*.md".to_string()),
            command: Some("md.exe".to_string()),
            commands: Some(vec!["code.exe".to_string()]),
        };

        let text = text_from_commands(&rule);
        assert_eq!(text, "md.exe\r\ncode.exe");
        assert_eq!(rule_from_inputs("*.md", &text), Ok(rule));
    }

    /// "Browse..." does not replace the field; it appends one line at the end (#1919).
    ///
    /// If the whole field were replaced, "Browse..." pressed to choose a second application would
    /// erase the first. Only the rule for how to append is pinned here (the file selection itself
    /// is modal, so it is a matter for in-app verification).
    #[test]
    fn browsing_appends_a_line_instead_of_replacing_the_field() {
        let mut commands = commands_from_text("md.exe\r\ncode.exe");
        commands.push(quote_if_needed(r"C:\a b\notepad.exe"));

        assert_eq!(
            commands.join("\r\n"),
            "md.exe\r\ncode.exe\r\n\"C:\\a b\\notepad.exe\""
        );

        // If the field is empty, the one line added becomes the whole (the use of registering
        // only one entry is unchanged).
        let mut from_empty = commands_from_text("");
        from_empty.push(quote_if_needed(r"C:\tools\v.exe"));
        assert_eq!(from_empty.join("\r\n"), r"C:\tools\v.exe");
    }

    /// The dialog's control ids do not duplicate each other (because applying the font and
    /// repositioning look controls up by id).
    #[test]
    fn control_ids_are_unique() {
        let ids = all_control_ids();
        let unique: std::collections::BTreeSet<i32> = ids.iter().copied().collect();
        assert_eq!(ids.len(), unique.len(), "ids are duplicated: {ids:?}");
    }
}
