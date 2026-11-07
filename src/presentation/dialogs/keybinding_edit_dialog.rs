//! The dialog for adding one key binding (#1409).
//!
//! It is opened from the "Key bindings" panel of the settings dialog ([`panel_keybindings`]). It
//! has the user pick fields that take the pressed key as is (the first stroke and the second
//! stroke) and where it applies (both the list and the tree / the list only / the tree only), and
//! tells **on the spot** about bindings that would be reserved keys or replacements. All the
//! judgment is left to [`KeymapDraft::check`], and this module holds only the display and the
//! receiver of the input.
//!
//! # The capture field
//!
//! A read-only EDIT is subclassed; it turns the pressed key into a chord, puts it in a window
//! property, and notifies the parent with [`CAPTURE_CHANGED`]. The modal loop's
//! `IsDialogMessageW` handles `Tab` / `Esc` / `Enter` and `Alt`+letter (mnemonics) without handing
//! them to the input field, so only what should be captured is received by returning
//! `DLGC_WANTMESSAGE` from `WM_GETDLGCODE` (the same form as #2317).
//!
//! - **The first-stroke field does not want `Tab` / `Esc` / `Enter`.** All three are reserved keys
//!   that cannot be assigned as a first stroke, so capturing them would only show "reserved" while
//!   losing the dialog's own operations (moving focus, canceling, OK).
//! - **The second-stroke field does not want `Esc`, and only `Esc`.** `Tab` / `Enter` can be
//!   assigned after a prefix (`key_sequence_allowed` of
//!   [`merge`](crate::presentation::keyboard::binding::merge)), but `Esc` is used for canceling, so
//!   it cannot be assigned.
//! - **`Alt+F4` / `Alt+Space` are not captured** (both are reserved keys, and capturing them would
//!   leave no way to close the dialog or open the system menu).
//!
//! [`panel_keybindings`]: crate::presentation::dialogs::settings_dialog::category::panel_keybindings

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE, VK_F4, VK_LCONTROL, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, CallWindowProcW, DLGC_WANTMESSAGE, ES_READONLY, GWLP_WNDPROC, GetDlgItem,
    GetParent, GetPropW, MSG, PM_REMOVE, PeekMessageW, RemovePropW, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetPropW, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CHAR, WM_COMMAND, WM_GETDLGCODE, WM_KEYDOWN, WM_KEYUP, WM_NCDESTROY,
    WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use crate::presentation::command_registry;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{BUTTON_AREA_TOP_MARGIN, LABEL_LINE_H};
use crate::presentation::keyboard::binding::keymap_draft::{
    AssignCheck, KeySeq, KeymapDraft, Rejection, ScopeChoice, Target,
};
use crate::presentation::keyboard::binding::{Chord, Scope, parse};

const ID_COMMAND_LABEL: i32 = 101;
const ID_FIRST_LABEL: i32 = 102;
const ID_FIRST_EDIT: i32 = 103;
const ID_SECOND_LABEL: i32 = 104;
const ID_SECOND_EDIT: i32 = 105;
const ID_SECOND_CLEAR: i32 = 106;
const ID_SCOPE_LABEL: i32 = 107;
const ID_SCOPE_COMBO: i32 = 108;
const ID_STATUS: i32 = 109;
const ID_OK_BTN: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

/// The notification code of the `WM_COMMAND` the capture field sends to its parent (the HIWORD of
/// `wParam`).
///
/// It is a value that does not overlap the EDIT's own notifications (`EN_*` are 0x0100 to 0x0800).
const CAPTURE_CHANGED: u32 = 0x4000;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;
const CBN_SELCHANGE: u32 = 1;
const BN_CLICKED: u32 = 0;

/// Derived from the label column and the Clear button, so a wider caption widens the dialog and not
/// the key field (#2988).
const DIALOG_WIDTH: i32 = FIELD_X + FIELD_W + 8 + CLEAR_W + MARGIN; // 512
const MARGIN: i32 = 20;
/// Wide enough for the second-key caption of every catalog on one line (#2988); pinned by
/// `keybinding_edit_text_fits_every_catalog`.
const LABEL_W: i32 = 184;
const FIELD_X: i32 = MARGIN + LABEL_W;
const FIELD_W: i32 = 200;
const CLEAR_W: i32 = 80;
const ROW_H: i32 = 22;
const LABEL_H: i32 = 20;
const STATUS_W: i32 = DIALOG_WIDTH - MARGIN * 2;
/// The number of lines of the status display. The replacement warning lists the names of the
/// target commands, so it can get long (pinned by `the_status_messages_fit_in_every_catalog`).
const STATUS_LINES: i32 = 4;

const COMMAND_Y: i32 = 12;
const FIRST_Y: i32 = COMMAND_Y + LABEL_H + 12;
const SECOND_Y: i32 = FIRST_Y + ROW_H + 10;
const SCOPE_Y: i32 = SECOND_Y + ROW_H + 10;
const STATUS_Y: i32 = SCOPE_Y + ROW_H + 14;
const STATUS_H: i32 = LABEL_LINE_H * STATUS_LINES;
const BUTTON_Y: i32 = STATUS_Y + STATUS_H + 12 + BUTTON_AREA_TOP_MARGIN;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

/// The layout of (id, x, y, w, h) based on 96 DPI. Shared by creation and the repositioning at a
/// DPI change. The height of the combo includes the drop-down (the `CBS_DROPDOWNLIST` convention).
const FIELD_LAYOUT: &[(i32, i32, i32, i32, i32)] = &[
    (ID_COMMAND_LABEL, MARGIN, COMMAND_Y, STATUS_W, LABEL_H),
    (ID_FIRST_LABEL, MARGIN, FIRST_Y + 3, LABEL_W, LABEL_H),
    (ID_FIRST_EDIT, FIELD_X, FIRST_Y, FIELD_W, ROW_H),
    (ID_SECOND_LABEL, MARGIN, SECOND_Y + 3, LABEL_W, LABEL_H),
    (ID_SECOND_EDIT, FIELD_X, SECOND_Y, FIELD_W, ROW_H),
    (
        ID_SECOND_CLEAR,
        FIELD_X + FIELD_W + 8,
        SECOND_Y - 1,
        CLEAR_W,
        ROW_H + 2,
    ),
    (ID_SCOPE_LABEL, MARGIN, SCOPE_Y + 3, LABEL_W, LABEL_H),
    (
        ID_SCOPE_COMBO,
        FIELD_X,
        SCOPE_Y,
        STATUS_W - LABEL_W,
        ROW_H + 120,
    ),
    (ID_STATUS, MARGIN, STATUS_Y, STATUS_W, STATUS_H),
];

fn all_control_ids() -> Vec<i32> {
    FIELD_LAYOUT
        .iter()
        .map(|(id, ..)| *id)
        .chain([ID_OK_BTN, ID_CANCEL_BTN])
        .collect()
}

/// How a captured key is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Captured {
    /// Modifiers only (still waiting for the main key).
    ModifierOnly,
    /// A key that cannot be written to the settings file (`,`, the numeric keypad, etc.;
    /// [`parse::parse_chord`] does not accept it).
    Unsupported,
    Chord(Chord),
}

/// Turns the pressed key into a chord (the judging part of the capture field; a pure function that
/// does not touch Win32).
///
/// **Only a chord that can be written to the settings file and read back is accepted.** If a key
/// that cannot be written were captured, the saved `[keybindings]` would be warned about as
/// "cannot be parsed" the next time it is read and silently disappear. Whether it round-trips is
/// checked with [`parse::format_chord`] → [`parse::parse_chord`] (the table of acceptable keys is
/// not copied here — if it were, then when a key is added to the parser only this place would be
/// left behind).
pub fn captured_chord(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Captured {
    let modifiers = [
        VK_SHIFT,
        VK_CONTROL,
        VK_MENU,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ];
    if modifiers.iter().any(|m| m.0 == vk) {
        return Captured::ModifierOnly;
    }
    let chord = Chord {
        key: vk,
        ctrl,
        shift,
        alt,
    };
    match parse::parse_chord(&parse::format_chord(chord)) {
        Ok(back) if back == chord => Captured::Chord(chord),
        _ => Captured::Unsupported,
    }
}

/// Whether this is a key the capture field should receive (the judging part of
/// `WM_GETDLGCODE`). `second` is the second-stroke field.
fn capture_wants(vk: u16, alt: bool, second: bool) -> bool {
    // The OS's window operations (reserved key C) are left to the dialog.
    if alt && (vk == VK_F4.0 || vk == VK_SPACE.0) {
        return false;
    }
    if vk == VK_ESCAPE.0 {
        return false;
    }
    if vk == VK_TAB.0 || vk == VK_RETURN.0 {
        return second;
    }
    true
}

/// The display name of the binding target. For a built-in it is the registry's display name,
/// and for a user-defined one the alias (written the same way as the F1 list).
///
/// [`command_registry::display_name`] is not used. That one is for menus and appends a tab and
/// the key notation (`shortcut_label`, derived from the effective binding table) after the name —
/// the screen for re-assigning keys would then show the keys from before the edit, and the filter
/// would match that notation too.
pub fn target_label(target: &Target) -> String {
    match target {
        Target::Builtin(id) => command_registry::by_id(*id)
            .map(|c| crate::infrastructure::i18n::tr(c.name_key))
            .unwrap_or_default(),
        Target::User(alias) => crate::infrastructure::i18n::tr_args(
            "shortcut-user-command",
            &[("alias", alias.clone())],
        ),
    }
}

/// The display name of the option for where it applies. `ScopeChoice::Both` is worded differently
/// by the command's own scope (writing "both" for a list-only command would read as if it also
/// worked in the tree).
pub fn scope_choice_label(choice: ScopeChoice, intrinsic: Scope) -> String {
    let key = match (choice, intrinsic) {
        (ScopeChoice::Both, Scope::Any) => "keybinding-scope-both",
        (ScopeChoice::Both, Scope::List) => "keybinding-scope-list-intrinsic",
        (ScopeChoice::Both, Scope::Tree) => "keybinding-scope-tree-intrinsic",
        (ScopeChoice::List, _) => "keybinding-scope-list-only",
        (ScopeChoice::Tree, _) => "keybinding-scope-tree-only",
    };
    crate::infrastructure::i18n::tr(key)
}

/// Decides the status text and whether OK is available from the state of the input (a pure
/// function that does not touch Win32).
fn status_for(
    draft: &KeymapDraft,
    target: &Target,
    first: Option<Captured>,
    second: Option<Captured>,
    choice: ScopeChoice,
) -> (String, Option<KeySeq>) {
    use crate::infrastructure::i18n::{tr, tr_args};

    let first = match first {
        Some(Captured::Chord(c)) => c,
        Some(Captured::Unsupported) => return (tr("keybinding-edit-unsupported"), None),
        _ => return (tr("keybinding-edit-prompt"), None),
    };
    let then = match second {
        Some(Captured::Chord(c)) => Some(c),
        Some(Captured::Unsupported) => return (tr("keybinding-edit-unsupported"), None),
        _ => None,
    };
    let seq = KeySeq { first, then };
    let AssignCheck {
        rejection,
        displaced,
    } = draft.check(seq, choice, target);
    match rejection {
        Some(Rejection::Reserved) => return (tr("keybinding-edit-reserved"), None),
        Some(Rejection::EscapeAsSecond) => return (tr("keybinding-edit-escape-second"), None),
        Some(Rejection::ScopeNotAllowed) => return (tr("keybinding-edit-unsupported"), None),
        None => {}
    }

    let mut names: Vec<String> = Vec::new();
    for b in displaced.iter().filter(|b| &b.target != target) {
        let label = tr_args(
            "keybinding-edit-replaces-item",
            &[("name", target_label(&b.target)), ("keys", b.seq.display())],
        );
        if !names.contains(&label) {
            names.push(label);
        }
    }
    if !names.is_empty() {
        let separator = tr("keybinding-edit-replaces-separator");
        return (
            tr_args(
                "keybinding-edit-replaces",
                &[("names", names.join(&separator))],
            ),
            Some(seq),
        );
    }
    // Nothing needs to be moved only when a binding with the same key and the same place where
    // it applies already exists.
    let scope = match choice {
        ScopeChoice::Both => target.intrinsic_scope(),
        ScopeChoice::List => Scope::List,
        ScopeChoice::Tree => Scope::Tree,
    };
    let already = displaced.is_empty()
        && draft
            .bindings_for(target)
            .iter()
            .any(|b| b.seq == seq && b.scope == scope);
    if already {
        (tr("keybinding-edit-already"), Some(seq))
    } else {
        (tr("keybinding-edit-free"), Some(seq))
    }
}

/// Fetches the chord placed in the capture field (`None` if nothing has been captured).
fn captured_of(edit: HWND) -> Option<Captured> {
    let raw = unsafe { GetPropW(edit, w!("nf_captured")) }.0 as usize;
    decode_captured(raw)
}

/// Packs a [`Captured`] into a window property (a pointer-width integer). 0 means "not captured".
fn encode_captured(c: Captured) -> usize {
    match c {
        Captured::ModifierOnly => 0,
        Captured::Unsupported => 1,
        Captured::Chord(ch) => {
            2 | (usize::from(ch.key) << 8)
                | (usize::from(ch.ctrl) << 4)
                | (usize::from(ch.shift) << 5)
                | (usize::from(ch.alt) << 6)
        }
    }
}

fn decode_captured(raw: usize) -> Option<Captured> {
    match raw & 0x3 {
        1 => Some(Captured::Unsupported),
        2 => Some(Captured::Chord(Chord {
            key: (raw >> 8) as u16,
            ctrl: raw & (1 << 4) != 0,
            shift: raw & (1 << 5) != 0,
            alt: raw & (1 << 6) != 0,
        })),
        _ => None,
    }
}

fn set_text(ctrl: HWND, text: &str) {
    let encoded: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(ctrl, PCWSTR(encoded.as_ptr()));
    }
}

/// Replaces the content of the capture field, updates the display and notifies the parent.
fn store_capture(edit: HWND, captured: Option<Captured>) {
    let raw = captured.map_or(0, encode_captured);
    unsafe {
        let _ = SetPropW(edit, w!("nf_captured"), Some(HANDLE(raw as *mut _)));
    }
    let text = match captured {
        Some(Captured::Chord(c)) => parse::display_chord(c),
        Some(Captured::Unsupported) => "?".to_string(),
        _ => String::new(),
    };
    set_text(edit, &text);
}

fn notify_parent(edit: HWND, ctrl_id: i32) {
    unsafe {
        if let Ok(parent) = GetParent(edit) {
            let wparam = (ctrl_id as usize & 0xFFFF) | ((CAPTURE_CHANGED as usize) << 16);
            let _ = SendMessageW(
                parent,
                WM_COMMAND,
                Some(WPARAM(wparam)),
                Some(LPARAM(edit.0 as isize)),
            );
        }
    }
}

/// Whether `Alt` is pressed.
///
/// It is not judged by the kind of message (`WM_SYSKEYDOWN`) or bit 29 of `lParam`. An `Alt`
/// pressed together with `Ctrl` (the AltGr equivalent) arrives as `WM_KEYDOWN`, and bit 29 is not
/// set either — judging by that would capture `Ctrl+Alt+F5` as `Ctrl+F5`, replacing another
/// binding, and pressing the key would do nothing. As in the real judgment at key press time
/// (`key_event_filter` / each view's handler), it is read with `GetKeyState(VK_MENU)`.
fn alt_pressed() -> bool {
    unsafe { GetKeyState(VK_MENU.0 as i32) < 0 }
}

/// The capture field's subclass. It turns the pressed key into a chord, places it, and sends
/// [`CAPTURE_CHANGED`] to the parent.
unsafe extern "system" fn capture_subclass_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let old_proc = unsafe { GetPropW(window, w!("nf_old_proc")).0 as isize };
    let second = unsafe { GetPropW(window, w!("nf_second")).0 as usize } != 0;
    let call_old = |message: u32, wparam: WPARAM, lparam: LPARAM| unsafe {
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
    };

    match message {
        WM_GETDLGCODE => {
            let code = call_old(message, wparam, lparam);
            let msg = lparam.0 as *const MSG;
            let wants = !msg.is_null() && {
                let msg = unsafe { &*msg };
                let alt = alt_pressed();
                (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN)
                    && capture_wants(msg.wParam.0 as u16, alt, second)
            };
            if wants {
                LRESULT(code.0 | DLGC_WANTMESSAGE as isize)
            } else {
                code
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u16;
            let alt = alt_pressed();
            if !capture_wants(vk, alt, second) {
                return call_old(message, wparam, lparam);
            }
            // The paired character message is no longer needed. Reaching a read-only EDIT it would
            // sound a beep, and `WM_SYSCHAR` would be handled as a mnemonic.
            let mut pending = MSG::default();
            unsafe {
                let _ = PeekMessageW(&mut pending, Some(window), WM_CHAR, WM_CHAR, PM_REMOVE);
                let _ = PeekMessageW(
                    &mut pending,
                    Some(window),
                    WM_SYSCHAR,
                    WM_SYSCHAR,
                    PM_REMOVE,
                );
            }
            // Auto-repeat from holding the key is not captured again (it is the same chord, so the
            // display would only blink).
            let repeat = (lparam.0 >> 30) & 1 != 0;
            let captured = captured_chord(
                vk,
                unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0,
                unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0,
                alt,
            );
            if !repeat && captured != Captured::ModifierOnly {
                store_capture(window, Some(captured));
                let ctrl_id =
                    unsafe { windows::Win32::UI::WindowsAndMessaging::GetDlgCtrlID(window) };
                notify_parent(window, ctrl_id);
            }
            LRESULT(0)
        }
        // Handing the release of `F10` or `Alt` to the default handling would start the menu
        // (`SC_KEYMENU`).
        WM_SYSKEYUP | WM_KEYUP => LRESULT(0),
        WM_CHAR | WM_SYSCHAR => LRESULT(0),
        WM_NCDESTROY => {
            unsafe {
                SetWindowLongPtrW(window, GWLP_WNDPROC, old_proc);
                let _ = RemovePropW(window, w!("nf_old_proc"));
                let _ = RemovePropW(window, w!("nf_second"));
                let _ = RemovePropW(window, w!("nf_captured"));
            }
            call_old(message, wparam, lparam)
        }
        _ => call_old(message, wparam, lparam),
    }
}

fn install_capture(edit: HWND, second: bool) {
    unsafe {
        let old = SetWindowLongPtrW(
            edit,
            GWLP_WNDPROC,
            capture_subclass_proc as *const () as usize as isize,
        );
        let _ = SetPropW(edit, w!("nf_old_proc"), Some(HANDLE(old as *mut _)));
        let _ = SetPropW(
            edit,
            w!("nf_second"),
            Some(HANDLE(usize::from(second) as *mut _)),
        );
    }
}

struct DialogState {
    draft: KeymapDraft,
    target: Target,
    choices: Vec<ScopeChoice>,
    result: Option<(KeySeq, ScopeChoice)>,
    /// The key sequence to assign if OK is pressed with the current input (`None` if it cannot be
    /// assigned).
    pending: Option<KeySeq>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_READONLY as u32);
        let intrinsic = self.target.intrinsic_scope();

        for (ctrl_id, x, y, w, h) in FIELD_LAYOUT.iter().copied() {
            let text = match ctrl_id {
                ID_COMMAND_LABEL => crate::infrastructure::i18n::tr_args(
                    "keybinding-edit-command",
                    &[("name", target_label(&self.target))],
                ),
                ID_FIRST_LABEL => crate::fl!("keybinding-edit-first"),
                ID_SECOND_LABEL => crate::fl!("keybinding-edit-second"),
                ID_SECOND_CLEAR => crate::fl!("keybinding-edit-clear"),
                ID_SCOPE_LABEL => crate::fl!("keybinding-edit-scope"),
                _ => String::new(),
            };
            let mut builder = ControlBuilder::new(window, dpi_of(self.dpi))
                .text(&text)
                .rect(x, y, w, h)
                .id(ctrl_id);
            builder = match ctrl_id {
                ID_FIRST_EDIT | ID_SECOND_EDIT => builder
                    .class(w!("EDIT"))
                    .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                    .style(edit_style),
                ID_SECOND_CLEAR => builder.class(w!("BUTTON")).style(WS_CHILD | WS_VISIBLE),
                ID_SCOPE_COMBO => builder
                    .class(w!("COMBOBOX"))
                    .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST)),
                _ => builder,
            };
            let hwnd = builder.build()?;
            match ctrl_id {
                ID_FIRST_EDIT => install_capture(hwnd, false),
                ID_SECOND_EDIT => install_capture(hwnd, true),
                ID_SCOPE_COMBO => {
                    for choice in &self.choices {
                        let label: Vec<u16> = scope_choice_label(*choice, intrinsic)
                            .encode_utf16()
                            .chain(std::iter::once(0))
                            .collect();
                        unsafe {
                            SendMessageW(
                                hwnd,
                                CB_ADDSTRING,
                                None,
                                Some(LPARAM(label.as_ptr() as isize)),
                            );
                        }
                    }
                    unsafe {
                        SendMessageW(hwnd, CB_SETCURSEL, Some(WPARAM(0)), None);
                        // If only one can be chosen, there is no point in making it operable (only
                        // the display remains).
                        let _ = EnableWindow(hwnd, self.choices.len() > 1);
                    }
                }
                _ => {}
            }
        }

        let dpi = self.dpi;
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
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(btn_xs[1], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CANCEL_BTN)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &all_control_ids(), self.h_font);
        Ok(())
    }

    fn selected_choice(&self, window: HWND) -> ScopeChoice {
        let index = unsafe {
            GetDlgItem(Some(window), ID_SCOPE_COMBO)
                .map(|combo| SendMessageW(combo, CB_GETCURSEL, None, None).0)
                .unwrap_or(0)
        };
        usize::try_from(index)
            .ok()
            .and_then(|i| self.choices.get(i).copied())
            .unwrap_or(ScopeChoice::Both)
    }

    /// Re-derives the status display and whether OK is available from the input.
    fn refresh(&mut self, window: HWND) {
        let item = |ctrl_id| unsafe { GetDlgItem(Some(window), ctrl_id) }.ok();
        let first = item(ID_FIRST_EDIT).and_then(captured_of);
        let second = item(ID_SECOND_EDIT).and_then(captured_of);
        let (text, pending) = status_for(
            &self.draft,
            &self.target,
            first,
            second,
            self.selected_choice(window),
        );
        self.pending = pending;
        if let Some(status) = item(ID_STATUS) {
            set_text(status, &text);
        }
        if let Some(ok) = item(ID_OK_BTN) {
            unsafe {
                let _ = EnableWindow(ok, pending.is_some());
            }
        }
    }
}

/// The DPI handed to `ControlBuilder` (0 is treated as 96).
fn dpi_of(dpi: u32) -> u32 {
    if dpi == 0 { 96 } else { dpi }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("KeybindingEditDialog: failed to create controls: {e}");
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        self.refresh(window);
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_FIRST_EDIT) {
                let _ = SetFocus(Some(ctrl));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        match id {
            ID_OK_BTN => {
                // The default button is also pressed by `Enter`. If it is disabled, do nothing
                // (`EnableWindow` alone is not enough; the default-button handling of
                // `IsDialogMessageW` still sends `WM_COMMAND`).
                if let Some(seq) = self.pending {
                    self.result = Some((seq, self.selected_choice(window)));
                    DialogHelper::restore_parent_and_close(window);
                }
            }
            ID_CANCEL_BTN => DialogHelper::restore_parent_and_close(window),
            ID_FIRST_EDIT | ID_SECOND_EDIT if code == CAPTURE_CHANGED => self.refresh(window),
            ID_SECOND_CLEAR if code == BN_CLICKED => {
                if let Ok(edit) = unsafe { GetDlgItem(Some(window), ID_SECOND_EDIT) } {
                    store_capture(edit, None);
                }
                self.refresh(window);
            }
            ID_SCOPE_COMBO if code == CBN_SELCHANGE => self.refresh(window),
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

pub struct KeybindingEditDialog;

impl KeybindingEditDialog {
    /// Shows a modal dialog that assigns one key to `target`. On OK it returns (key sequence, where
    /// it applies), and `None` on Cancel.
    ///
    /// `draft` **takes a copy**. If the modal loop were entered while the panel's `RefCell` was
    /// still borrowed, another message arriving during the loop and coming to borrow the panel
    /// would fail with a double borrow.
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        draft: KeymapDraft,
        target: Target,
    ) -> Option<(KeySeq, ScopeChoice)> {
        let dpi = dpi_of(unsafe { GetDpiForWindow(parent) });
        let title = crate::fl!("keybinding-edit-title");
        let choices = KeymapDraft::allowed_choices(&target).to_vec();

        let state = Rc::new(RefCell::new(DialogState {
            draft,
            target,
            choices,
            result: None,
            pending: None,
            h_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerKeybindingEditDialog"),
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
                log::error!("KeybindingEditDialog: failed to create window: {e}");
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
    use crate::domain::config::AppConfig;
    use crate::presentation::components::menu;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_DELETE, VK_F2, VK_F9, VK_LEFT, VK_NUMPAD1, VK_OEM_COMMA,
    };

    /// Only keys that can be written to the settings file and read back are accepted.
    ///
    /// Fails when a key the parser does not accept (`,` / the numeric keypad) gets captured — the
    /// saved `[keybindings]` would be warned about as "cannot be parsed" on the next load and
    /// silently disappear.
    #[test]
    fn captured_chord_must_round_trip() {
        assert_eq!(
            captured_chord(VK_F9.0, true, false, false),
            Captured::Chord(Chord {
                key: VK_F9.0,
                ctrl: true,
                shift: false,
                alt: false
            })
        );
        for vk in [VK_DELETE.0, VK_LEFT.0, VK_SPACE.0, b'X' as u16, b'7' as u16] {
            assert!(
                matches!(captured_chord(vk, false, true, true), Captured::Chord(_)),
                "{vk:#x} should be accepted"
            );
        }
        for vk in [VK_OEM_COMMA.0, VK_NUMPAD1.0] {
            assert_eq!(
                captured_chord(vk, false, false, false),
                Captured::Unsupported
            );
        }
        for vk in [VK_SHIFT.0, VK_LCONTROL.0, VK_RMENU.0, VK_LWIN.0] {
            assert_eq!(
                captured_chord(vk, true, false, false),
                Captured::ModifierOnly
            );
        }
    }

    /// The capture field does not steal the dialog's operations.
    ///
    /// Fails when the first-stroke field takes `Tab` / `Enter` / `Esc` and loses moving focus, OK
    /// and Cancel, when the second-stroke field takes `Esc` and the dialog can no longer be
    /// closed, or when `Alt+F4` gets captured.
    #[test]
    fn capture_leaves_dialog_navigation_alone() {
        for vk in [VK_TAB.0, VK_RETURN.0, VK_ESCAPE.0] {
            assert!(!capture_wants(vk, false, false), "first stroke: {vk:#x}");
        }
        assert!(capture_wants(VK_TAB.0, false, true));
        assert!(capture_wants(VK_RETURN.0, false, true));
        assert!(!capture_wants(VK_ESCAPE.0, false, true));
        assert!(!capture_wants(VK_F4.0, true, false));
        assert!(!capture_wants(VK_SPACE.0, true, true));
        assert!(capture_wants(VK_F4.0, false, false));
        assert!(capture_wants(b'X' as u16, true, false));
    }

    /// A value packed into a window property comes back unchanged.
    #[test]
    fn captured_values_survive_the_property_encoding() {
        let chord = Chord {
            key: VK_F2.0,
            ctrl: true,
            shift: false,
            alt: true,
        };
        for c in [Captured::Unsupported, Captured::Chord(chord)] {
            assert_eq!(decode_captured(encode_captured(c)), Some(c));
        }
        assert_eq!(decode_captured(0), None);
    }

    /// The judgment of the status display. OK is impossible with a reserved key or a key that
    /// cannot be written, and a replacement can be confirmed with OK while naming what is replaced.
    #[test]
    fn the_status_decides_whether_ok_is_possible() {
        let draft = KeymapDraft::from_config(&AppConfig::default());
        let target = Target::Builtin(menu::IDM_DIR_NEW);
        let chord = |key, shift| {
            Some(Captured::Chord(Chord {
                key,
                ctrl: false,
                shift,
                alt: false,
            }))
        };

        let (_, none) = status_for(&draft, &target, None, None, ScopeChoice::Both);
        assert_eq!(none, None, "OK is impossible with no input");
        let (_, reserved) = status_for(
            &draft,
            &target,
            chord(b'K' as u16, true),
            None,
            ScopeChoice::Both,
        );
        assert_eq!(reserved, None, "Shift+K is reserved (incremental search)");
        let (_, unsupported) = status_for(
            &draft,
            &target,
            Some(Captured::Unsupported),
            None,
            ScopeChoice::Both,
        );
        assert_eq!(unsupported, None);
        let (_, replaced) = status_for(
            &draft,
            &target,
            chord(VK_F2.0, false),
            None,
            ScopeChoice::Both,
        );
        assert!(replaced.is_some(), "F2 can be assigned by replacing");
    }

    /// The captions of the fields and buttons fit, in every catalog (#2988). The second-key caption
    /// wrapped to a second line the row did not have. (The status texts are pinned by
    /// `the_status_messages_fit_in_every_catalog`.)
    #[test]
    fn keybinding_edit_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_label_fits_in_every_catalog,
            assert_label_with_samples_fits_in_every_catalog,
        };

        for key in [
            "keybinding-edit-first",
            "keybinding-edit-second",
            "keybinding-edit-scope",
        ] {
            assert_label_fits_in_every_catalog(key, LABEL_W, LABEL_H);
        }
        assert_label_with_samples_fits_in_every_catalog(
            "keybinding-edit-command",
            &[("name", "Create a new folder in the other pane and open it")],
            STATUS_W,
            LABEL_H,
        );
        assert_button_fits_in_every_catalog("keybinding-edit-clear", CLEAR_W);
        assert_button_fits_in_every_catalog("common-ok", 96);
        assert_button_fits_in_every_catalog("common-cancel", 96);
    }

    /// The status texts fit in the reserved height, in every catalog, at every common DPI and with
    /// every font the dialog uses. The replacement warning is measured at the length with two
    /// names lined up.
    #[test]
    fn the_status_messages_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants::assert_label_with_samples_fits_in_every_catalog;

        for key in [
            "keybinding-edit-prompt",
            "keybinding-edit-reserved",
            "keybinding-edit-escape-second",
            "keybinding-edit-unsupported",
            "keybinding-edit-replaces",
            "keybinding-edit-already",
            "keybinding-edit-free",
        ] {
            assert_label_with_samples_fits_in_every_catalog(
                key,
                &[(
                    "names",
                    "Rename in place (F2), Create a new folder (Ctrl+Shift+F12)",
                )],
                STATUS_W,
                STATUS_H,
            );
        }
    }

    /// The display name of the binding target carries no menu key notation.
    ///
    /// Fails when the menu's `display_name` (name + tab + the key notation **of the default
    /// table**) is used — the screen for re-assigning keys would list the old keys, and the
    /// filter would match that notation (self-review high).
    #[test]
    fn target_labels_carry_no_menu_accelerator() {
        crate::tests::i18n::init_i18n();
        for c in command_registry::COMMANDS {
            let label = target_label(&Target::Builtin(c.id));
            assert!(!label.is_empty(), "the display name of {} is empty", c.name);
            assert!(
                !label.contains('\t'),
                "the display name of {} has a tab: {label:?}",
                c.name
            );
        }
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
