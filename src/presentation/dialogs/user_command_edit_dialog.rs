//! The dialog for adding and editing one user-defined external command (#867).
//!
//! It is opened from the "User commands" panel ([`panel_user_commands`]) of the settings dialog.
//! What it edits is everything in one registration — the display name, the alias (#1344), the
//! executable, the argument template, the working directory, the file name pattern that narrows
//! where it is listed (#1358), the repeated run per checked item (#1345), and the scope of the
//! right-click menus (#1440 / #1735).
//!
//! The list of usable macros is built from [`CommandMacro::ALL`]. If it were copied here by hand,
//! then when a macro is added only the dialog's explanation would stay stale (for the user it
//! would be a state where "a macro that does not work is written down").
//!
//! [`panel_user_commands`]: crate::presentation::dialogs::settings_dialog::category::panel_user_commands

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, GetDlgItem,
    GetWindowTextLengthW, GetWindowTextW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::UserCommandConfig;
use crate::domain::user_command::{CommandMacro, ContextMenuScope};
use crate::presentation::command_registry::user_entries;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;

const ID_NAME_LABEL: i32 = 101;
const ID_NAME_EDIT: i32 = 102;
const ID_ALIAS_LABEL: i32 = 111;
const ID_ALIAS_EDIT: i32 = 112;
const ID_PROGRAM_LABEL: i32 = 103;
const ID_PROGRAM_EDIT: i32 = 104;
const ID_PROGRAM_BROWSE: i32 = 105;
const ID_ARGS_LABEL: i32 = 106;
const ID_ARGS_EDIT: i32 = 107;
const ID_WORKDIR_LABEL: i32 = 108;
const ID_WORKDIR_EDIT: i32 = 109;
/// The heading of the legend (one line, full width). The macro rows are placed in the two columns
/// below it (#1537).
const ID_MACRO_LEGEND: i32 = 110;
/// The left and right columns of the legend. Placed where they do not collide with the scope check
/// boxes (120 onward).
const ID_MACRO_LEGEND_LEFT: i32 = 130;
const ID_MACRO_LEGEND_RIGHT: i32 = 131;
/// The list of built-in commands (#1536). Written instead of the executable.
const ID_STEPS_LABEL: i32 = 132;
const ID_STEPS_EDIT: i32 = 133;
const ID_PATTERNS_LABEL: i32 = 114;
const ID_PATTERNS_EDIT: i32 = 115;
const ID_WHEN_LABEL: i32 = 117;
const ID_WHEN_EDIT: i32 = 118;
const ID_PER_ITEM_CHECK: i32 = 116;
const ID_SCOPE_LABEL: i32 = 113;
/// The first check box id of the right-click menu scopes (#1440).
///
/// Ids are assigned by adding the order index of [`ContextMenuScope::ALL`]. Even when a scope is
/// added, the ids do not need to be increased by hand (they are placed away from the serial
/// numbers above, so that they do not collide with the ids of the existing fields).
const ID_SCOPE_CHECK_FIRST: i32 = 120;
const ID_OK_BTN: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

/// The argument template and the macro legend are lined up, so the standard 400 is too narrow.
/// The legend was made two columns (#1537), so the width has to hold one column of
/// "spelling — description" without wrapping.
///
/// Wide enough for the longest label and, in two columns, the longest legend line of every catalog
/// on one line (#2988); pinned by `user_command_edit_text_fits_every_catalog`. The height could not
/// grow (the client height is capped, see `the_legend_area_grows_with_the_macro_count`), so the
/// width absorbs it.
const DIALOG_WIDTH: i32 = 1020;
const MARGIN: i32 = 20;
const FIELD_X: i32 = MARGIN;
const FIELD_W: i32 = DIALOG_WIDTH - MARGIN * 2;
const EDIT_H: i32 = 22;
const LABEL_H: i32 = 20;
const LABEL_EDIT_GAP: i32 = 2;
const FIELD_GAP: i32 = 12;
const BROWSE_W: i32 = 130;
/// Only the executable field is narrower, to make room for the "Browse..." button on its right.
const PROGRAM_EDIT_W: i32 = FIELD_W - BROWSE_W - 8;

const NAME_LABEL_Y: i32 = 12;
const NAME_EDIT_Y: i32 = NAME_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const ALIAS_LABEL_Y: i32 = NAME_EDIT_Y + EDIT_H + FIELD_GAP;
const ALIAS_EDIT_Y: i32 = ALIAS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const PROGRAM_LABEL_Y: i32 = ALIAS_EDIT_Y + EDIT_H + FIELD_GAP;
const PROGRAM_EDIT_Y: i32 = PROGRAM_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const STEPS_LABEL_Y: i32 = PROGRAM_EDIT_Y + EDIT_H + FIELD_GAP;
const STEPS_EDIT_Y: i32 = STEPS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const ARGS_LABEL_Y: i32 = STEPS_EDIT_Y + EDIT_H + FIELD_GAP;
const ARGS_EDIT_Y: i32 = ARGS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const WORKDIR_LABEL_Y: i32 = ARGS_EDIT_Y + EDIT_H + FIELD_GAP;
const WORKDIR_EDIT_Y: i32 = WORKDIR_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const PATTERNS_LABEL_Y: i32 = WORKDIR_EDIT_Y + EDIT_H + FIELD_GAP;
const PATTERNS_EDIT_Y: i32 = PATTERNS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const WHEN_LABEL_Y: i32 = PATTERNS_EDIT_Y + EDIT_H + FIELD_GAP;
const WHEN_EDIT_Y: i32 = WHEN_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const PER_ITEM_CHECK_Y: i32 = WHEN_EDIT_Y + EDIT_H + FIELD_GAP;
const SCOPE_LABEL_Y: i32 = PER_ITEM_CHECK_Y + CHECK_H + FIELD_GAP;
const SCOPE_FIRST_Y: i32 = SCOPE_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
/// The height of one check box row.
const CHECK_H: i32 = 20;
/// The check boxes are shifted a little inside the heading, to show which heading they belong to.
const CHECK_INDENT: i32 = 12;
/// The scope check boxes are lined up **vertically**. Side by side, the width would run short when
/// a scope is added, and it would take the same form as the legend ([`LEGEND_H`]), where "what was
/// added is silently cut off".
const SCOPE_BLOCK_H: i32 = CHECK_H * ContextMenuScope::ALL.len() as i32;
const LEGEND_Y: i32 = SCOPE_FIRST_Y + SCOPE_BLOCK_H + FIELD_GAP;
/// The number of entries lined up in the legend (all macros + one line for environment variables,
/// #1537).
const LEGEND_ENTRY_COUNT: usize = CommandMacro::ALL.len() + 1;
/// The number of rows per column of the legend. Entries fill the left column first, so the left
/// is the side with more.
const LEGEND_ROWS: i32 = LEGEND_ENTRY_COUNT.div_ceil(2) as i32;
const LEGEND_COLUMN_GAP: i32 = 16;
const LEGEND_COLUMN_W: i32 = (FIELD_W - LEGEND_COLUMN_GAP) / 2;
const LEGEND_BODY_Y: i32 = LEGEND_Y + LEGEND_LINE_H;
/// The legend is "one heading line + the macro rows split into 2 columns". The height is derived
/// from the number of rows, so it is not cut off even when a macro is added (held as a constant,
/// whatever was added would be silently hidden).
///
/// When it was a single column it was one line per macro, and when #1537 made the macros 11 it
/// grew to a height that did not fit in the work area of the primary monitor (150%), so it was
/// made 2 columns.
///
/// The row height is **measured** (30px measured at 144dpi with the dialog font = 20px converted
/// to 96dpi). Reusing [`LABEL_H`], one label line, and setting it at 16 to 18 makes the last line
/// drop below the frame and be silently cut off — in fact at 16 the `$O` row did not appear
/// (found in the in-app verification of #867).
const LEGEND_LINE_H: i32 = 20;
const LEGEND_H: i32 = LEGEND_LINE_H * (LEGEND_ROWS + 1);
const BUTTON_Y: i32 = LEGEND_Y + LEGEND_H + FIELD_GAP + BUTTON_AREA_TOP_MARGIN;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

/// The controls the font is applied to. They are **derived from the layout**, so even when a scope
/// check box (#1440) is added nothing needs to be added here (if one were missed, only that row
/// would be drawn with the system font).
fn all_control_ids() -> Vec<i32> {
    field_layout()
        .into_iter()
        .map(|(id, ..)| id)
        .chain([ID_OK_BTN, ID_CANCEL_BTN])
        .collect()
}

/// The complete layout in which the scope check boxes (#1440) follow the fixed fields.
///
/// The check box rows are built from [`ContextMenuScope::ALL`]. If they were copied here by hand,
/// then when a scope is added there would be one that "can be written in the settings but does
/// not appear in the dialog".
fn field_layout() -> Vec<(i32, i32, i32, i32, i32)> {
    let mut layout = FIELD_LAYOUT.to_vec();
    for index in 0..ContextMenuScope::ALL.len() {
        layout.push((
            ID_SCOPE_CHECK_FIRST + index as i32,
            FIELD_X + CHECK_INDENT,
            SCOPE_FIRST_Y + CHECK_H * index as i32,
            FIELD_W - CHECK_INDENT,
            CHECK_H,
        ));
    }
    layout
}

/// The layout of (id, x, y, w, h) based on 96 DPI. Shared by creation and the repositioning at a
/// DPI change (if they were written separately, fixing only one would give "the layout breaks
/// when the DPI changes").
///
/// The number of scope check boxes depends on [`ContextMenuScope::ALL`], so [`field_layout`] adds
/// them, not this constant.
const FIELD_LAYOUT: &[(i32, i32, i32, i32, i32)] = &[
    (ID_NAME_LABEL, FIELD_X, NAME_LABEL_Y, FIELD_W, LABEL_H),
    (ID_NAME_EDIT, FIELD_X, NAME_EDIT_Y, FIELD_W, EDIT_H),
    (ID_ALIAS_LABEL, FIELD_X, ALIAS_LABEL_Y, FIELD_W, LABEL_H),
    (ID_ALIAS_EDIT, FIELD_X, ALIAS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_PROGRAM_LABEL, FIELD_X, PROGRAM_LABEL_Y, FIELD_W, LABEL_H),
    (
        ID_PROGRAM_EDIT,
        FIELD_X,
        PROGRAM_EDIT_Y,
        PROGRAM_EDIT_W,
        EDIT_H,
    ),
    (
        ID_PROGRAM_BROWSE,
        FIELD_X + PROGRAM_EDIT_W + 8,
        PROGRAM_EDIT_Y,
        BROWSE_W,
        EDIT_H,
    ),
    (ID_STEPS_LABEL, FIELD_X, STEPS_LABEL_Y, FIELD_W, LABEL_H),
    (ID_STEPS_EDIT, FIELD_X, STEPS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_ARGS_LABEL, FIELD_X, ARGS_LABEL_Y, FIELD_W, LABEL_H),
    (ID_ARGS_EDIT, FIELD_X, ARGS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_WORKDIR_LABEL, FIELD_X, WORKDIR_LABEL_Y, FIELD_W, LABEL_H),
    (ID_WORKDIR_EDIT, FIELD_X, WORKDIR_EDIT_Y, FIELD_W, EDIT_H),
    (
        ID_PATTERNS_LABEL,
        FIELD_X,
        PATTERNS_LABEL_Y,
        FIELD_W,
        LABEL_H,
    ),
    (ID_PATTERNS_EDIT, FIELD_X, PATTERNS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_WHEN_LABEL, FIELD_X, WHEN_LABEL_Y, FIELD_W, LABEL_H),
    (ID_WHEN_EDIT, FIELD_X, WHEN_EDIT_Y, FIELD_W, EDIT_H),
    // The repeated run (#1345) is a stand-alone option with no heading, so unlike the scope check
    // boxes (which hang below a heading) it is not indented.
    (
        ID_PER_ITEM_CHECK,
        FIELD_X,
        PER_ITEM_CHECK_Y,
        FIELD_W,
        CHECK_H,
    ),
    (ID_SCOPE_LABEL, FIELD_X, SCOPE_LABEL_Y, FIELD_W, LABEL_H),
    (ID_MACRO_LEGEND, FIELD_X, LEGEND_Y, FIELD_W, LEGEND_LINE_H),
    (
        ID_MACRO_LEGEND_LEFT,
        FIELD_X,
        LEGEND_BODY_Y,
        LEGEND_COLUMN_W,
        LEGEND_LINE_H * LEGEND_ROWS,
    ),
    (
        ID_MACRO_LEGEND_RIGHT,
        FIELD_X + LEGEND_COLUMN_W + LEGEND_COLUMN_GAP,
        LEGEND_BODY_Y,
        LEGEND_COLUMN_W,
        LEGEND_LINE_H * LEGEND_ROWS,
    ),
];

/// If the control id is a scope check box (#1440), returns that scope.
///
/// Creation, the initial display and collection all pass through this one place, so the
/// correspondence between ids and scopes does not split into 3 places.
fn scope_at(ctrl_id: i32) -> Option<ContextMenuScope> {
    let index = usize::try_from(ctrl_id - ID_SCOPE_CHECK_FIRST).ok()?;
    ContextMenuScope::ALL.get(index).copied()
}

/// The entries of the legend (one line per entry). They are lined up in the declaration order of
/// [`CommandMacro::ALL`], and a line for environment variables (`%NAME%`, #1537) is added at the
/// end.
fn legend_entries() -> Vec<String> {
    CommandMacro::ALL
        .iter()
        .map(|command_macro| {
            format!(
                "{} — {}",
                command_macro.spelling(),
                crate::infrastructure::i18n::tr(command_macro.description_key())
            )
        })
        .chain([crate::fl!("user-command-edit-macro-legend-env")])
        .collect()
}

/// The body of the left and right columns of the legend. [`LEGEND_ROWS`] entries are packed into
/// the left column first, and the rest go to the right column.
fn legend_columns() -> (String, String) {
    let entries = legend_entries();
    let split = (LEGEND_ROWS as usize).min(entries.len());
    let (left, right) = entries.split_at(split);
    (left.join("\r\n"), right.join("\r\n"))
}

struct DialogState {
    result: Option<UserCommandConfig>,
    initial: UserCommandConfig,
    /// **All** registrations before the edit (#1344). Used to build "this is what it will be once
    /// saved" in the alias validation.
    ///
    /// Collecting only the aliases of the other rows is not enough — it would count rows that
    /// cannot be run, and when the first of a duplicate is edited it loses to itself (see the
    /// documentation of [`user_entries::validate_in_context`]).
    siblings: Vec<UserCommandConfig>,
    /// The position of the row being edited. `None` when adding.
    editing: Option<usize>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // Without ES_AUTOHSCROLL, a single-line EDIT discards key input at the right edge of the
        // display width (#985). Every field handles long paths and arguments, so all need it.
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);

        for (ctrl_id, x, y, w, h) in field_layout() {
            let text = match ctrl_id {
                ID_NAME_LABEL => crate::fl!("user-command-edit-label-name"),
                ID_ALIAS_LABEL => crate::fl!("user-command-edit-label-alias"),
                ID_PROGRAM_LABEL => crate::fl!("user-command-edit-label-program"),
                ID_PROGRAM_BROWSE => crate::fl!("settings-viewer-browse"),
                ID_STEPS_LABEL => crate::fl!("user-command-edit-label-steps"),
                ID_ARGS_LABEL => crate::fl!("user-command-edit-label-args"),
                ID_WORKDIR_LABEL => crate::fl!("user-command-edit-label-workdir"),
                ID_PATTERNS_LABEL => crate::fl!("user-command-edit-label-patterns"),
                ID_WHEN_LABEL => crate::fl!("user-command-edit-label-when"),
                ID_PER_ITEM_CHECK => crate::fl!("user-command-edit-label-per-item"),
                ID_SCOPE_LABEL => crate::fl!("user-command-edit-label-context-menus"),
                ID_MACRO_LEGEND => crate::fl!("user-command-edit-macro-legend"),
                ID_MACRO_LEGEND_LEFT => legend_columns().0,
                ID_MACRO_LEGEND_RIGHT => legend_columns().1,
                _ => scope_at(ctrl_id)
                    .map(|scope| crate::infrastructure::i18n::tr(scope.label_key()))
                    .unwrap_or_default(),
            };
            let mut builder = ControlBuilder::new(window, dpi)
                .text(&text)
                .rect(x, y, w, h)
                .id(ctrl_id);
            builder = match ctrl_id {
                ID_NAME_EDIT | ID_ALIAS_EDIT | ID_PROGRAM_EDIT | ID_STEPS_EDIT | ID_ARGS_EDIT
                | ID_WORKDIR_EDIT | ID_PATTERNS_EDIT | ID_WHEN_EDIT => builder
                    .class(w!("EDIT"))
                    .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                    .style(edit_style),
                ID_PROGRAM_BROWSE => builder.class(w!("BUTTON")).style(WS_CHILD | WS_VISIBLE),
                // The scope check boxes (#1440). They are independent of each other, so **they are
                // not made a radio group** — with `ControlBuilder`'s default (one control per
                // group), Tab stops on them one at a time and each can be toggled on its own.
                // The repeated run (#1345) is likewise a check box independent of the others.
                ID_PER_ITEM_CHECK => builder
                    .class(w!("BUTTON"))
                    .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32)),
                _ if scope_at(ctrl_id).is_some() => builder
                    .class(w!("BUTTON"))
                    .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32)),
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

    /// Sets the check state of a scope (#1440).
    fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                SendMessageW(
                    ctrl,
                    BM_SETCHECK,
                    Some(WPARAM(usize::from(checked))),
                    Some(LPARAM(0)),
                );
            }
        }
    }

    /// Reads the check state of a scope (#1440).
    fn is_checked(window: HWND, ctrl_id: i32) -> bool {
        unsafe {
            GetDlgItem(Some(window), ctrl_id)
                .is_ok_and(|ctrl| SendMessageW(ctrl, BM_GETCHECK, None, None).0 != 0)
        }
    }

    fn get_text(window: HWND, ctrl_id: i32) -> String {
        unsafe {
            let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
                return String::new();
            };
            let len = GetWindowTextLengthW(ctrl);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            GetWindowTextW(ctrl, &mut buf);
            String::from_utf16_lossy(&buf[..len as usize])
        }
    }

    /// Validates the input and gathers it into one registration. The display name is required, and
    /// exactly one of the executable and the steps (#1536) is required.
    ///
    /// If it were let through with a required field empty, that registration would not show up in
    /// the launcher (`user_commands()` drops it) — to avoid creating "I saved it but it does not
    /// appear", it is stopped here with the reason shown.
    ///
    /// The alias (#1344) is optional, but if one is written it is checked here for **whether it is
    /// in a usable form**. If its word form is outside the convention, collides with a built-in
    /// command, duplicates another registration or exceeds the band's limit,
    /// `user_entries::resolve` silently drops it, so if it could be saved, the screen would give
    /// no way to tell why "it appears in neither the palette nor the keys". The judgment is left to
    /// [`user_entries::validate_in_context`], which passes the whole with the candidate inserted
    /// through `resolve` (rebuilding it ourselves would drift from the effective list).
    fn validate_and_collect(&self, window: HWND) -> Option<UserCommandConfig> {
        let name = Self::get_text(window, ID_NAME_EDIT).trim().to_string();
        let program = Self::get_text(window, ID_PROGRAM_EDIT).trim().to_string();

        if name.is_empty() {
            self.reject(
                window,
                ID_NAME_EDIT,
                &crate::fl!("user-command-edit-error-required"),
            );
            return None;
        }

        // Exactly one of the executable and the steps (#1536). Both empty is a registration that
        // does nothing, and both present is a registration where it is not decided which one to run
        // (the same rule as `is_runnable`).
        let steps = parse_steps_input(&Self::get_text(window, ID_STEPS_EDIT));
        if program.is_empty() == steps.is_none() {
            self.reject(
                window,
                ID_PROGRAM_EDIT,
                &crate::fl!("user-command-edit-error-program-or-steps"),
            );
            return None;
        }
        if let Some(names) = &steps {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            if let Err(problem) = user_entries::resolve_steps(&names) {
                self.reject(
                    window,
                    ID_STEPS_EDIT,
                    &crate::infrastructure::i18n::tr_args(
                        problem.message_key(),
                        &[("name", problem.name().to_string())],
                    ),
                );
                return None;
            }
        }

        // The arguments are "separated by the whitespace in between", so only the ends are
        // dropped. An empty field becomes `None` and is not written to the config (it means the
        // same as the default, so the absent state is kept).
        let alias = Self::get_text(window, ID_ALIAS_EDIT).trim().to_string();
        let args = Self::get_text(window, ID_ARGS_EDIT).trim().to_string();
        let working_dir = Self::get_text(window, ID_WORKDIR_EDIT).trim().to_string();
        // A steps registration (#1536) does not start an external process, so the arguments, the
        // working directory and the per-item run are not used. If it were silently saved, the user
        // would assume they take effect.
        if steps.is_some()
            && (!args.is_empty()
                || !working_dir.is_empty()
                || Self::is_checked(window, ID_PER_ITEM_CHECK))
        {
            self.reject(
                window,
                ID_STEPS_EDIT,
                &crate::fl!("user-command-edit-error-steps-with-launch-options"),
            );
            return None;
        }
        // The pattern that narrows where it is listed (#1358). An empty field becomes `None` and is
        // not written to the config (unset = always listed, which means the same, so the absent
        // state is kept). **Whether it is readable is not refused here** — a spelling that cannot
        // be matched falls to the side of being treated as no narrowing (`matches_target`), and
        // stopping it here would split the interpretation of the convention into two places, the
        // input side and the execution side.
        let patterns = Self::get_text(window, ID_PATTERNS_EDIT).trim().to_string();

        // The condition that narrows where it is listed (#1736). An empty field becomes `None` and
        // is not written to the config (unset = always listed, which means the same, so the absent
        // state is kept). The confirmation about dropped tokens is done at the end.
        let when = Self::get_text(window, ID_WHEN_EDIT).trim().to_string();

        // The right-click menu scopes (#1440). If none is chosen, it becomes `None` and is not
        // written to the config (unset = shown nowhere, which means the same, so the absent state
        // is kept).
        let context_menus: Vec<String> = ContextMenuScope::ALL
            .iter()
            .enumerate()
            .filter(|(index, _)| Self::is_checked(window, ID_SCOPE_CHECK_FIRST + *index as i32))
            .map(|(_, scope)| scope.config_key().to_string())
            .collect();

        let candidate = UserCommandConfig {
            name: Some(name),
            alias: (!alias.is_empty()).then_some(alias),
            program: (!program.is_empty()).then_some(program),
            args: (!args.is_empty()).then_some(args),
            working_dir: (!working_dir.is_empty()).then_some(working_dir),
            patterns: (!patterns.is_empty()).then_some(patterns),
            when: (!when.is_empty()).then_some(when),
            context_menus: (!context_menus.is_empty()).then_some(context_menus),
            // If unchecked, it becomes `None` (= unset) and is not written to the config. Writing
            // `Some(false)` would only add a row meaning the same as the default to every
            // registration.
            per_item: Self::is_checked(window, ID_PER_ITEM_CHECK).then_some(true),
            steps,
        };

        if let Some(problem) =
            user_entries::validate_in_context(&self.siblings, self.editing, &candidate)
        {
            self.reject(
                window,
                ID_ALIAS_EDIT,
                &crate::infrastructure::i18n::tr(problem.message_key()),
            );
            return None;
        }

        // The `when` (#1736) check is done **after all the validations that refuse have passed** —
        // if the confirmation were shown first, it would be rejected for another reason right
        // after "Yes".
        //
        // The value saved is the string the user typed, as it is (the dropped tokens are not
        // removed and written back. The judgment at listing time goes through the same `parse`, so
        // writing back is unnecessary, and the user's text is not rewritten without asking).
        match check_when(candidate.when()) {
            WhenCheck::Ok => {}
            WhenCheck::Unreadable(tokens) => {
                self.reject(
                    window,
                    ID_WHEN_EDIT,
                    &crate::fl!("user-command-edit-unreadable-tokens", tokens = tokens),
                );
                return None;
            }
            WhenCheck::Dropped(tokens) => {
                if !DialogHelper::confirm_yes_no(
                    window,
                    &crate::fl!("user-command-edit-title-edit"),
                    &crate::fl!("user-command-edit-dropped-tokens", tokens = tokens),
                ) {
                    Self::focus(window, ID_WHEN_EDIT);
                    return None;
                }
            }
        }
        Some(candidate)
    }

    /// Returns focus to the relevant field.
    fn focus(window: HWND, ctrl_id: i32) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }

    /// Refuses the input, shows the reason and returns focus to the relevant field.
    fn reject(&self, window: HWND, ctrl_id: i32, message: &str) {
        DialogHelper::show_error_message(
            window,
            &crate::fl!("user-command-edit-title-edit"),
            message,
        );
        Self::focus(window, ctrl_id);
    }
}

/// Splits the input of the steps field (#1536) into a list of built-in command names. It is
/// whitespace-separated, and `None` if empty (= not written to the config; it means the same as
/// unset, so the absent state is kept).
fn parse_steps_input(text: &str) -> Option<Vec<String>> {
    let names: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    (!names.is_empty()).then_some(names)
}

/// The initial display of the steps field. The inverse of [`parse_steps_input`] (joined with one
/// space).
fn steps_input_text(entry: &UserCommandConfig) -> String {
    entry.steps().join(" ")
}

/// The result of the pre-save check of the `when` field (#1736).
#[derive(Debug, PartialEq, Eq)]
enum WhenCheck {
    /// May be saved as it is (including an empty field).
    Ok,
    /// Tokens whose value cannot be read (`size:big` / `after:tomorrow` / an empty `type:`, etc.).
    /// The search-token parser **silently discards** a value it cannot read, so saving it would
    /// list the item under a condition broader than the user intended. It is refused and the user
    /// is asked to fix it (the same net as the conditional transfer, #1451).
    Unreadable(String),
    /// Tokens that are dropped because they cannot be used for the listing judgment (`content:` /
    /// `empty:` / `tag:` / `in:` / `exclude:`). The value is readable, so saving is allowed after
    /// confirmation (the same as the tag auto-assignment rules).
    Dropped(String),
}

/// Checks the string of the `when` field. Unreadable values are looked at first — an unreadable
/// value does not remain as a condition, so it is not in `dropped` either, and the later stage
/// alone would let it through (the same reason as the PR#2239 re-review).
fn check_when(when: Option<&str>) -> WhenCheck {
    let Some(when) = when else {
        return WhenCheck::Ok;
    };
    let unreadable = crate::domain::virtual_path::SearchQuery::unreadable_condition_tokens(when);
    if !unreadable.is_empty() {
        return WhenCheck::Unreadable(unreadable.join(" "));
    }
    // Metadata conditions (`width:` etc.) are evaluated against values the list has already
    // scanned, so they are not dropped (#2578).
    let parsed = crate::application::item_condition::ItemCondition::parse_for_listing(when);
    if !parsed.dropped.is_empty() {
        return WhenCheck::Dropped(
            parsed
                .dropped
                .iter()
                .map(|k| format!("{k}:"))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    WhenCheck::Ok
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("UserCommandEditDialog: failed to create controls: {e}");
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        let initial = self.initial.clone();
        Self::set_text(window, ID_NAME_EDIT, initial.name.as_deref().unwrap_or(""));
        Self::set_text(
            window,
            ID_ALIAS_EDIT,
            initial.alias.as_deref().unwrap_or(""),
        );
        Self::set_text(
            window,
            ID_PROGRAM_EDIT,
            initial.program.as_deref().unwrap_or(""),
        );
        Self::set_text(window, ID_STEPS_EDIT, &steps_input_text(&initial));
        Self::set_text(window, ID_ARGS_EDIT, initial.args.as_deref().unwrap_or(""));
        Self::set_text(
            window,
            ID_PATTERNS_EDIT,
            initial.patterns.as_deref().unwrap_or(""),
        );
        Self::set_text(window, ID_WHEN_EDIT, initial.when.as_deref().unwrap_or(""));
        Self::set_text(
            window,
            ID_WORKDIR_EDIT,
            initial.working_dir.as_deref().unwrap_or(""),
        );
        // The initial display is taken from **the result of re-reading the settings**
        // (`context_menus()`). Looking at the raw list of strings, a misspelled value stays in
        // without a check mark and the user would not notice that it vanished on save — going
        // through the re-reading makes "a value that has no effect look excluded from the start".
        Self::set_checked(window, ID_PER_ITEM_CHECK, initial.per_item());
        let scopes = initial.context_menus();
        for (index, scope) in ContextMenuScope::ALL.iter().enumerate() {
            Self::set_checked(
                window,
                ID_SCOPE_CHECK_FIRST + index as i32,
                scopes.contains(scope),
            );
        }
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_NAME_EDIT) {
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
            ID_PROGRAM_BROWSE => {
                if let Some(path) = browse_executable(window) {
                    // The launching side (`user_command_launch`) does the quoting, so the chosen
                    // path is put in as it is (quoting it here would double-quote it).
                    Self::set_text(window, ID_PROGRAM_EDIT, &path);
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

            for (ctrl_id, x, y, w, h) in field_layout() {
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

    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }
}

/// The file-open dialog that picks an executable. Cancel is `None`.
///
/// `.bat` / `.cmd` are not put in the filter for the same reason as the viewer (#855) — what
/// `CreateProcessW` guarantees to run as a contract is only an executable image, and a batch file
/// running via `lpApplicationName = None` is merely an undocumented fallback. Writing one by hand
/// is not prevented.
fn browse_executable(parent: HWND) -> Option<String> {
    use crate::infrastructure::com_scope::ComScope;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};

    // `SetFileTypes` only borrows the strings, so keep them alive until `Show` returns.
    let exe_label: Vec<u16> = crate::fl!("settings-executable-browse-filter-exe")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let all_label: Vec<u16> = crate::fl!("settings-executable-browse-filter-all")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = crate::fl!("user-command-edit-browse-title")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: windows::core::PCWSTR(exe_label.as_ptr()),
                pszSpec: w!("*.exe;*.com"),
            },
            COMDLG_FILTERSPEC {
                pszName: windows::core::PCWSTR(all_label.as_ptr()),
                pszSpec: w!("*.*"),
            },
        ];

        let _com = ComScope::new();
        (|| -> Option<String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let _ = dialog.SetTitle(windows::core::PCWSTR(title.as_ptr()));
            let _ = dialog.SetFileTypes(&filters);
            dialog.Show(Some(parent)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let mut len = 0;
            while *pwstr.0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(pwstr.0, len);
            let path = String::from_utf16_lossy(slice);
            CoTaskMemFree(Some(pwstr.0 as *const _));
            Some(path)
        })()
    }
}

pub struct UserCommandEditDialog;

impl UserCommandEditDialog {
    /// Shows a modal dialog that adds or edits one registration.
    ///
    /// If `initial` is `Some`, it is edit mode (the values are shown initially). It returns the
    /// input on OK and `None` on Cancel.
    /// Pass **all registrations before the edit** as `siblings`, and the position of the row being
    /// edited (`None` when adding) as `editing` (#1344). They are used to build "this is what it
    /// will be once saved" in the alias validation.
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial: Option<&UserCommandConfig>,
        siblings: Vec<UserCommandConfig>,
        editing: Option<usize>,
    ) -> Option<UserCommandConfig> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let title = if initial.is_some() {
            crate::fl!("user-command-edit-title-edit")
        } else {
            crate::fl!("user-command-edit-title-add")
        };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            initial: initial.cloned().unwrap_or_default(),
            siblings,
            editing,
            h_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerUserCommandEditDialog"),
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
                log::error!("UserCommandEditDialog: failed to create window: {e}");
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

    /// Every caption fits the control that shows it, in every catalog (#2988). The legend lines
    /// are measured without their `$XX — ` prefix (about 48 px at 96 DPI), which is taken off the
    /// column width instead.
    #[test]
    fn user_command_edit_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_check_fits_in_every_catalog,
            assert_label_fits_in_every_catalog,
        };

        for key in [
            "user-command-edit-label-name",
            "user-command-edit-label-alias",
            "user-command-edit-label-program",
            "user-command-edit-label-steps",
            "user-command-edit-label-args",
            "user-command-edit-label-workdir",
            "user-command-edit-label-patterns",
            "user-command-edit-label-when",
            "user-command-edit-label-context-menus",
        ] {
            assert_label_fits_in_every_catalog(key, FIELD_W, LABEL_H);
        }
        assert_check_fits_in_every_catalog("user-command-edit-label-per-item", FIELD_W);
        for scope in ContextMenuScope::ALL {
            assert_check_fits_in_every_catalog(scope.label_key(), FIELD_W - CHECK_INDENT);
        }
        assert_button_fits_in_every_catalog("settings-viewer-browse", BROWSE_W);
        assert_button_fits_in_every_catalog("common-ok", 96);
        assert_button_fits_in_every_catalog("common-cancel", 96);

        assert_label_fits_in_every_catalog(
            "user-command-edit-macro-legend",
            FIELD_W,
            LEGEND_LINE_H,
        );
        assert_label_fits_in_every_catalog(
            "user-command-edit-macro-legend-env",
            LEGEND_COLUMN_W,
            LEGEND_LINE_H,
        );
        for command_macro in CommandMacro::ALL {
            assert_label_fits_in_every_catalog(
                command_macro.description_key(),
                LEGEND_COLUMN_W - 48,
                LEGEND_LINE_H,
            );
        }
    }

    /// The steps field (#1536) is split on whitespace, makes no empty elements, and is `None` if
    /// empty.
    #[test]
    fn parse_steps_input_splits_on_whitespace_and_drops_empty() {
        assert_eq!(
            parse_steps_input("  select-all   clipboard-copy "),
            Some(vec!["select-all".to_string(), "clipboard-copy".to_string()])
        );
        assert_eq!(parse_steps_input("   "), None);
        assert_eq!(parse_steps_input(""), None);
    }

    /// Re-interpreting the initial display string gives back the original list (merely editing and
    /// pressing OK does not change the list).
    #[test]
    fn steps_input_text_round_trips_through_parse() {
        let entry = UserCommandConfig {
            name: Some("copy all".to_string()),
            steps: Some(vec!["select-all".to_string(), "clipboard-copy".to_string()]),
            ..Default::default()
        };
        let text = steps_input_text(&entry);
        assert_eq!(text, "select-all clipboard-copy");
        assert_eq!(parse_steps_input(&text), entry.steps.clone(),);
        assert_eq!(steps_input_text(&UserCommandConfig::default()), "");
    }

    /// The pre-save check of the `when` field (#1736). An unreadable value is refused, a dropped
    /// token is confirmed, and anything else passes.
    ///
    /// Removing `unreadable_condition_tokens` makes `size:big type:image` `Ok`, and the saved
    /// condition silently widens to just `type:image`. Reversing the order makes
    /// `size:big content:x` stop at "confirm".
    #[test]
    fn check_when_rejects_unreadable_values_and_confirms_dropped_tokens() {
        assert_eq!(check_when(None), WhenCheck::Ok);
        assert_eq!(check_when(Some("type:image size:<10MB")), WhenCheck::Ok);
        assert_eq!(
            check_when(Some("size:big type:image")),
            WhenCheck::Unreadable("size:big".to_string())
        );
        assert_eq!(
            check_when(Some("size:big content:x")),
            WhenCheck::Unreadable("size:big".to_string())
        );
        assert_eq!(
            check_when(Some("type:image content:x tag:a")),
            WhenCheck::Dropped("content: tag:".to_string())
        );
    }

    /// Metadata conditions (`width:` etc.) are evaluated against values already scanned, so no
    /// "will be ignored" confirmation is shown at save time (#2578). Fails when: `check_when` goes
    /// back to `ItemCondition::parse` and puts `width:` into `Dropped`.
    #[test]
    fn check_when_accepts_metadata() {
        assert_eq!(check_when(Some("width:>1000 type:image")), WhenCheck::Ok);
        assert_eq!(
            check_when(Some("artist:foo content:x")),
            WhenCheck::Dropped("content:".to_string())
        );
    }

    /// The legend is built from the macro table (no hand-written copy is kept).
    ///
    /// If this does not follow when a macro is added, the state becomes "a macro that does not work
    /// is in the explanation" or "it can be used but is not in the explanation". Both the number of
    /// rows and the spelling are checked.
    #[test]
    fn the_legend_lists_every_macro() {
        crate::tests::i18n::init_i18n();

        // Concatenating the left and right columns in declaration order lines up all the macros +
        // the environment variable line, in that order.
        let (left, right) = legend_columns();
        let lines: Vec<&str> = left.lines().chain(right.lines()).collect();
        assert_eq!(
            lines.len(),
            LEGEND_ENTRY_COUNT,
            "one line per macro + one line for environment variables: {lines:#?}"
        );
        assert_eq!(
            left.lines().count(),
            LEGEND_ROWS as usize,
            "the left column is exactly the reserved number of rows"
        );
        assert!(
            right.lines().count() <= LEGEND_ROWS as usize,
            "the right column exceeds the reserved number of rows"
        );

        // A missing i18n key is returned as `No localization for id: "..."`, not as the ID itself
        // (the doc of `i18n::tr`). It used to look only for a mismatch with the key and let a
        // missing description slip through.
        let untranslated = |text: &str| text.contains("No localization");
        for (command_macro, line) in CommandMacro::ALL.iter().zip(&lines) {
            // Spellings overlap as prefixes, like `$O` and `$OF`, so look at the start of the line
            // instead of using `contains`.
            let prefix = format!("{} — ", command_macro.spelling());
            assert!(
                line.starts_with(&prefix),
                "the row of {} is not at its declaration-order position: {line}",
                command_macro.spelling()
            );
            assert!(
                !untranslated(line),
                "the description of {} is not in i18n: {line}",
                command_macro.spelling()
            );
        }
        let env_line = lines.last().expect("the environment variable line");
        assert!(
            env_line.contains('%'),
            "the last is the environment variable line: {env_line}"
        );
        assert!(
            !untranslated(env_line),
            "the environment variable line is not in i18n"
        );
        assert!(!untranslated(&crate::fl!("user-command-edit-macro-legend")));
    }

    /// The scope check boxes are built from [`ContextMenuScope::ALL`] (#1440).
    ///
    /// That the layout, the ids and the labels all come out of one table is checked by **a round
    /// trip that looks the scope up again from the id**. If it went back to being copied by hand,
    /// then when a scope is added there would be one that "can be written in the settings but
    /// cannot be chosen in the dialog".
    #[test]
    fn every_scope_gets_a_checkbox() {
        crate::tests::i18n::init_i18n();

        let layout = field_layout();
        for (index, scope) in ContextMenuScope::ALL.iter().enumerate() {
            let ctrl_id = ID_SCOPE_CHECK_FIRST + index as i32;
            assert_eq!(
                scope_at(ctrl_id),
                Some(*scope),
                "id {ctrl_id} points to a different scope"
            );
            let row = layout
                .iter()
                .find(|(id, ..)| *id == ctrl_id)
                .unwrap_or_else(|| panic!("{} has no row in the layout", scope.config_key()));
            assert!(
                row.2 >= SCOPE_FIRST_Y && row.2 + row.4 <= LEGEND_Y,
                "the row of {} does not fit between the heading and the legend",
                scope.config_key()
            );
            let label = crate::infrastructure::i18n::tr(scope.label_key());
            assert_ne!(
                label,
                scope.label_key(),
                "the label of {} is not in i18n (the key itself was returned)",
                scope.config_key()
            );
        }
        // Ids outside the band are not picked up (`scope_at` is not an unconditional `Some`).
        assert_eq!(scope_at(ID_SCOPE_CHECK_FIRST - 1), None);
        assert_eq!(
            scope_at(ID_SCOPE_CHECK_FIRST + ContextMenuScope::ALL.len() as i32),
            None
        );
        // They do not collide with the ids of the fixed fields (if they did, one of them would not
        // be created).
        for &(id, ..) in FIELD_LAYOUT {
            assert_eq!(
                scope_at(id),
                None,
                "fixed field {id} is inside the scope band"
            );
        }
    }

    /// The `when` field (#1736) and the repeated-run check box (#1345) line up in order between the
    /// patterns field and the scope heading, without overlapping.
    ///
    /// Inserting one field **moves everything below it** (everything from `SCOPE_LABEL_Y` onward
    /// is derived by addition). If positions are rewritten as constants or the insertion point is
    /// gotten wrong, it overlaps the neighboring field and one of them can no longer be pressed —
    /// at 96 DPI an overlap of 1 to 2px is invisible, so it is not noticed by eye.
    #[test]
    fn the_when_field_sits_between_the_patterns_field_and_the_per_item_checkbox() {
        let row = |wanted: i32| {
            *field_layout()
                .iter()
                .find(|(id, ..)| *id == wanted)
                .unwrap_or_else(|| panic!("id {wanted} has no row in the layout"))
        };

        let (_, _, patterns_y, _, patterns_h) = row(ID_PATTERNS_EDIT);
        let (_, _, when_label_y, _, when_label_h) = row(ID_WHEN_LABEL);
        let (_, _, when_edit_y, _, when_edit_h) = row(ID_WHEN_EDIT);
        let (_, _, per_item_y, _, per_item_h) = row(ID_PER_ITEM_CHECK);
        let (_, _, scope_label_y, ..) = row(ID_SCOPE_LABEL);
        assert!(
            patterns_y + patterns_h <= when_label_y,
            "the when heading overlaps the patterns field"
        );
        assert!(
            when_label_y + when_label_h <= when_edit_y,
            "the when field overlaps its heading"
        );
        assert!(
            when_edit_y + when_edit_h <= per_item_y,
            "the repeated-run check overlaps the when field"
        );
        assert!(
            per_item_y + per_item_h <= scope_label_y,
            "it overlaps the scope heading"
        );
        assert!(
            scope_label_y < SCOPE_FIRST_Y,
            "the scope check boxes come above the heading"
        );
    }

    /// The ids in the layout do not duplicate.
    ///
    /// If two rows have the same id, `GetDlgItem` returns only the one created first, and **the
    /// later row becomes a control that is created but cannot be touched** (the font is also
    /// applied to only one of them). Instead of checking by hand every time a field is added, they
    /// are counted here.
    #[test]
    fn every_control_id_in_the_layout_is_unique() {
        let ids: Vec<i32> = field_layout().into_iter().map(|(id, ..)| id).collect();
        let unique: std::collections::BTreeSet<i32> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len(), "the layout has duplicated ids");
        // They do not collide with the button band either.
        for button in [ID_OK_BTN, ID_CANCEL_BTN] {
            assert!(
                !unique.contains(&button),
                "id {button} collides with a button"
            );
        }
    }

    /// The height of the legend is derived from the number of rows (it grows automatically when a
    /// macro is added).
    ///
    /// Held as a constant, the row of an added macro would drop outside the frame and **silently
    /// become invisible**.
    ///
    /// **Whether the height per row is sufficient cannot be known here** (it depends on the real
    /// font's line pitch). When [`LEGEND_LINE_H`] was 16 this test stayed green while the `$O` row
    /// was cut off — that can be checked only by drawing on a real machine (measured in the
    /// verification of #867 and set to 20).
    #[test]
    fn the_legend_area_grows_with_the_macro_count() {
        assert_eq!(LEGEND_ENTRY_COUNT, CommandMacro::ALL.len() + 1);
        assert_eq!(
            LEGEND_H,
            LEGEND_LINE_H * ((CommandMacro::ALL.len() as i32 + 2) / 2 + 1)
        );
        // Both of the 2 columns fit in the reserved number of rows (the left column takes the
        // larger share).
        const { assert!(LEGEND_ROWS * 2 >= LEGEND_ENTRY_COUNT as i32) };
        // The columns do not overlap, and the right column fits inside the dialog.
        const { assert!(LEGEND_COLUMN_W * 2 + LEGEND_COLUMN_GAP <= FIELD_W) };
        // A height that fits, title bar included, in the primary monitor (2560x1440 @150% = 960
        // DIP; the work area excluding the taskbar is about 912). Adding the macros of #1537 to a
        // single column would make it 876, which stuck out of the work area with the title bar.
        const {
            assert!(
                DIALOG_CLIENT_HEIGHT <= 820,
                "it does not fit in the work area of the primary monitor"
            )
        };
        const {
            assert!(
                BUTTON_Y > LEGEND_Y + LEGEND_H,
                "the button overlaps the legend"
            )
        };
        const {
            assert!(
                DIALOG_CLIENT_HEIGHT > BUTTON_Y + 30,
                "the button sticks out of the dialog"
            )
        };
    }
}
