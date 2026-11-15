//! The edit dialog of the tag auto-assignment rules (#1455).
//!
//! A pair of a list (in evaluation order) and the edit fields on the right — the tag to assign,
//! the condition, the location, enabled. The manners are the same as
//! [`tag_manage_dialog`](super::tag_manage_dialog): it rewrites the in-memory [`TagManager`] and
//! returns "whether anything changed", and the caller (`TagController`) saves (`tags.toml`) all at
//! once after the dialog is closed.
//!
//! # The condition is verified here before it goes in
//!
//! The typed condition is not kept as is; it goes through [`parse_condition`] and then becomes a
//! [`TagRule`]. There are two gates so that something that has no effect is not silently held:
//!
//! - **Tokens whose evaluation needs I/O or a scan** (`content:` / `empty:` / `tag:`) are dropped.
//!   The user is told with a warning that they were dropped, and then it continues — silently
//!   removing them would give "I wrote it and it has no effect", and refusing them would make a
//!   condition copied from a search fail as a whole.
//! - **A rule with neither a condition nor a location is refused.** That is a specification that
//!   matches every item, and the moment it is pressed the list becomes one solid color. It can
//!   only look like an accident that merely saving a half-typed rule does this.
//!
//! # With 0 tags, nothing can be created
//!
//! A rule needs a tag to assign. When there is not even one tag, the edit fields are not shown and
//! the user is prompted to create a tag first (if an empty combo box were placed and only "Add"
//! could be pressed, pressing would do nothing).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL,
    CBS_DROPDOWNLIST, ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW,
    LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, LBN_SELCHANGE, MB_ICONWARNING,
    MB_OK, MB_OKCANCEL, MESSAGEBOX_RESULT, MessageBoxW, SendMessageW, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_KEYDOWN, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{HSTRING, w};

use crate::application::tag_manager::TagManager;
use crate::application::tag_rule::{TagRule, parse_condition};
use crate::domain::tag::{Tag, TagId, TagStore};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// The state value of a check box. The `windows` crate's `WindowsAndMessaging` has no constant
/// for it, so, as in `batch_rename_dialog`, the Win32 value is put in directly.
const BST_CHECKED: usize = 1;

const ID_LISTBOX: i32 = 101;
const ID_LABEL_TAG: i32 = 102;
const ID_COMBO_TAG: i32 = 103;
const ID_LABEL_CONDITION: i32 = 104;
const ID_EDIT_CONDITION: i32 = 105;
const ID_LABEL_UNDER: i32 = 106;
const ID_EDIT_UNDER: i32 = 107;
const ID_CHECK_ENABLED: i32 = 108;
const ID_LABEL_HINT: i32 = 109;
const ID_BTN_ADD: i32 = 110;
const ID_BTN_UPDATE: i32 = 111;
const ID_BTN_DELETE: i32 = 112;
const ID_BTN_CLOSE: i32 = 113;

const ALL_CONTROL_IDS: &[i32] = &[
    ID_LISTBOX,
    ID_LABEL_TAG,
    ID_COMBO_TAG,
    ID_LABEL_CONDITION,
    ID_EDIT_CONDITION,
    ID_LABEL_UNDER,
    ID_EDIT_UNDER,
    ID_CHECK_ENABLED,
    ID_LABEL_HINT,
    ID_BTN_ADD,
    ID_BTN_UPDATE,
    ID_BTN_DELETE,
    ID_BTN_CLOSE,
];

// Layout constants (based on 96 DPI)
const MARGIN: i32 = 12;
const LIST_X: i32 = MARGIN;
const LIST_Y: i32 = MARGIN;
const LIST_W: i32 = 300;
const LIST_H: i32 = 346;
const FIELD_X: i32 = LIST_X + LIST_W + MARGIN; // 324
/// Wide enough for the small buttons and the labels in every catalog (#2988); pinned by
/// `tag_rules_text_fits_every_catalog`.
const FIELD_W: i32 = 340;
const LABEL_H: i32 = 20;
const EDIT_H: i32 = 24;
const TAG_LABEL_Y: i32 = LIST_Y; // 12
const TAG_COMBO_Y: i32 = TAG_LABEL_Y + LABEL_H + 2; // 34
/// A specification that includes the height when the drop-down is open (the COMBOBOX creation
/// convention).
const TAG_COMBO_DROPPED_H: i32 = 200;
const CONDITION_LABEL_Y: i32 = TAG_COMBO_Y + EDIT_H + 8; // 66
const CONDITION_EDIT_Y: i32 = CONDITION_LABEL_Y + LABEL_H + 2; // 88
const UNDER_LABEL_Y: i32 = CONDITION_EDIT_Y + EDIT_H + 8; // 120
const UNDER_EDIT_Y: i32 = UNDER_LABEL_Y + LABEL_H + 2; // 142
const CHECK_Y: i32 = UNDER_EDIT_Y + EDIT_H + 8; // 174
const CHECK_H: i32 = 20;
/// The guide to the usable tokens. **It takes the height of 6 lines** (#2988: de wraps to 6 lines
/// in `Meiryo UI`; pinned by `tag_rules_text_fits_every_catalog`).
///
/// A `STATIC` wraps with `SS_LEFT` (#967) but has no `SS_ENDELLIPSIS`, so lines that do not fit
/// **silently disappear** without even an ellipsis (the same trap as #1384). Counting on a real
/// machine, what fits in [`FIELD_W`] = 240 logical px is **about 18 full-width characters**, and
/// this text comes to around 3 lines. When only 2 lines were reserved, the latter half, "`content:`
/// / `empty:` / `tag:` cannot be used", vanished from the screen entirely — the constraint the
/// dialog should tell in advance was the one thing that could not be read. Instead of estimating
/// the number of lines, **piling on double the room** is the only form in which the sentence does
/// not disappear even if the estimate of the character width is wrong (the label side, conversely,
/// had its text compressed to a length that fits on one line).
const HINT_Y: i32 = CHECK_Y + CHECK_H + 8; // 202
const HINT_H: i32 = LABEL_H * 6;
const SMALL_BTN_GAP: i32 = 4;
const SMALL_BTN_W: i32 = (FIELD_W - SMALL_BTN_GAP * 2) / 3; // 110
const SMALL_BTN_H: i32 = 28;
const SMALL_BTN_Y: i32 = HINT_Y + HINT_H + 8; // 330
const DIALOG_CLIENT_W: i32 = FIELD_X + FIELD_W + MARGIN; // 676
const BUTTON_AREA_TOP: i32 = LIST_Y + LIST_H + MARGIN; // 370
const BTN_W: i32 = 96;
const BTN_H: i32 = 30;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + MARGIN; // 382
const BTN_CLOSE_X: i32 = DIALOG_CLIENT_W - MARGIN - BTN_W; // 568
const DIALOG_CLIENT_H: i32 = BUTTON_Y + BTN_H + MARGIN; // 424

/// The edit fields on the right do not stick out below the button band. This relationship breaks
/// silently if even one layout constant is moved, so it is pinned on the constant side.
const _: () = assert!(SMALL_BTN_Y + SMALL_BTN_H <= LIST_Y + LIST_H);

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

/// Opens the edit dialog of the auto-assignment rules. The return value is "whether the rules were
/// changed" (the caller uses it to decide whether to save).
pub fn show(parent: HWND, store: &Arc<TagManager>, h_font: HFONT) -> bool {
    let dpi = unsafe {
        let d = GetDpiForWindow(parent);
        if d == 0 { 96 } else { d }
    };

    let state = Rc::new(RefCell::new(DialogState {
        changed: false,
        rules: store.rules(),
        tags: store.tags(),
        store: store.clone(),
        h_font,
        dpi,
    }));
    let state_ptr = Rc::into_raw(state.clone());

    let title = crate::fl!("dialog-tag-rules-title");
    let handle = DialogHelper::register_and_create_window(
        crate::presentation::dialogs::dialog_helper::WindowCreateParams {
            parent,
            class_name: w!("NextFilerTagRulesDialog"),
            title: &title,
            width: s(DIALOG_CLIENT_W, dpi),
            height: s(DIALOG_CLIENT_H, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        },
    )
    .inspect_err(|_e| unsafe {
        let _ = Rc::from_raw(state_ptr);
    });

    let handle = match handle {
        Ok(h) => h,
        Err(e) => {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return false;
        }
    };

    DialogHelper::run_modal_loop(parent, handle);

    // Take ownership back with `Rc::from_raw` before reading (otherwise the creator's one
    // reference leaks).
    let state = unsafe { Rc::from_raw(state_ptr) };
    state.borrow().changed
}

struct DialogState {
    changed: bool,
    /// The rules being edited. They are **not held back from the store until the dialog closes**;
    /// each change is reflected with [`TagManager::set_rules`] — that is the only place that
    /// rebuilds the preprocessing, and keeping two copies would create a state where "it appears
    /// in the list but has no effect". They are held here for drawing the list and for reading and
    /// writing the edit fields.
    rules: Vec<TagRule>,
    /// The tag definitions (the order of the combo box). They do not change while the dialog is
    /// open.
    tags: Vec<Tag>,
    store: Arc<TagManager>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    unsafe fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        ControlBuilder::new(window, dpi)
            .class(w!("LISTBOX"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
            .rect(LIST_X, LIST_Y, LIST_W, LIST_H)
            .id(ID_LISTBOX)
            .build()?;

        let label = |text: &str, y: i32, h: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("STATIC"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(FIELD_X, y, FIELD_W, h)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };
        let edit = |y: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("EDIT"))
                .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                // Neither the condition nor the location often fits on one line. Without a
                // horizontal scroll, the input caret stops at the right edge and the user cannot
                // type any further (#985).
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
                .rect(FIELD_X, y, FIELD_W, EDIT_H)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };

        label(
            &crate::fl!("dialog-tag-rules-label-tag"),
            TAG_LABEL_Y,
            LABEL_H,
            ID_LABEL_TAG,
        )?;
        let combo = ControlBuilder::new(window, dpi)
            .class(w!("COMBOBOX"))
            .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32))
            .rect(FIELD_X, TAG_COMBO_Y, FIELD_W, TAG_COMBO_DROPPED_H)
            .id(ID_COMBO_TAG)
            .build()?;
        for tag in &self.tags {
            add_string(
                combo,
                CB_ADDSTRING,
                &crate::infrastructure::tag_aggregate_filesystem::tag_label(tag),
            );
        }
        if !self.tags.is_empty() {
            unsafe {
                let _ = SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(0)), None);
            }
        }

        label(
            &crate::fl!("dialog-tag-rules-label-condition"),
            CONDITION_LABEL_Y,
            LABEL_H,
            ID_LABEL_CONDITION,
        )?;
        edit(CONDITION_EDIT_Y, ID_EDIT_CONDITION)?;
        label(
            &crate::fl!("dialog-tag-rules-label-under"),
            UNDER_LABEL_Y,
            LABEL_H,
            ID_LABEL_UNDER,
        )?;
        edit(UNDER_EDIT_Y, ID_EDIT_UNDER)?;

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("dialog-tag-rules-check-enabled"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | BS_AUTOCHECKBOX as u32,
            ))
            .rect(FIELD_X, CHECK_Y, FIELD_W, CHECK_H)
            .id(ID_CHECK_ENABLED)
            .build()?;
        set_checked(window, ID_CHECK_ENABLED, true);

        label(
            &crate::fl!("dialog-tag-rules-hint"),
            HINT_Y,
            HINT_H,
            ID_LABEL_HINT,
        )?;

        for (index, (ctrl_id, label_key, x)) in [
            (ID_BTN_ADD, "dialog-tag-rules-btn-add", FIELD_X),
            (
                ID_BTN_UPDATE,
                "dialog-tag-rules-btn-update",
                FIELD_X + SMALL_BTN_W + SMALL_BTN_GAP,
            ),
            (
                ID_BTN_DELETE,
                "dialog-tag-rules-btn-delete",
                FIELD_X + (SMALL_BTN_W + SMALL_BTN_GAP) * 2,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&crate::infrastructure::i18n::tr(label_key))
                .style(WS_CHILD | WS_VISIBLE)
                .rect(x, SMALL_BTN_Y, SMALL_BTN_W, SMALL_BTN_H)
                .id(ctrl_id);
            // From the second one on, the buttons of the band go in the same group so that the
            // arrow keys move to the neighbor (#1697).
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("dialog-tag-rules-btn-close"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(BTN_CLOSE_X, BUTTON_Y, BTN_W, BTN_H)
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    /// Rebuilds the list from the current rules and selects the position `select` again.
    fn populate(&self, window: HWND, select: Option<usize>) {
        let Ok(listbox) = (unsafe { GetDlgItem(Some(window), ID_LISTBOX) }) else {
            return;
        };
        unsafe {
            let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
        }
        for rule in &self.rules {
            add_string(listbox, LB_ADDSTRING, &self.rule_label(rule));
        }
        // If a deletion removed the last entry, move to the one before it. Passing an out-of-range
        // index leaves nothing selected, and then even if "Update" is pressed, nothing happens and
        // the screen gives no way to tell why.
        let index = select.map(|i| i.min(self.rules.len().saturating_sub(1)));
        if let Some(index) = index
            && !self.rules.is_empty()
        {
            unsafe {
                let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(index)), None);
            }
            self.load_fields(window, index);
        }
    }

    /// One row of the list. Arranged in an order that reads "which tag is attached to what".
    ///
    /// A disabled rule gets a mark. Without it, looking only at the condition would be misread as
    /// "it is in effect but does not match" (the check box shows only the one selected rule).
    fn rule_label(&self, rule: &TagRule) -> String {
        let name = self
            .tags
            .iter()
            .find(|t| t.id == rule.tag)
            .map(crate::infrastructure::tag_aggregate_filesystem::tag_label)
            .unwrap_or_default();
        let mut condition = rule.condition_text();
        if let Some(under) = &rule.under {
            if !condition.is_empty() {
                condition.push(' ');
            }
            condition.push_str(&crate::fl!("dialog-tag-rules-under-suffix", under = under));
        }
        let line = crate::fl!(
            "dialog-tag-rules-list-item",
            tag = name,
            condition = condition
        );
        if rule.enabled {
            line
        } else {
            crate::fl!("dialog-tag-rules-list-item-disabled", rule = line)
        }
    }

    /// Copies the selected rule into the input fields on the right.
    fn load_fields(&self, window: HWND, index: usize) {
        let Some(rule) = self.rules.get(index) else {
            return;
        };
        if let Some(pos) = self.tags.iter().position(|t| t.id == rule.tag)
            && let Ok(combo) = unsafe { GetDlgItem(Some(window), ID_COMBO_TAG) }
        {
            unsafe {
                let _ = SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(pos)), None);
            }
        }
        set_text(window, ID_EDIT_CONDITION, &rule.condition_text());
        set_text(
            window,
            ID_EDIT_UNDER,
            rule.under.as_deref().unwrap_or_default(),
        );
        set_checked(window, ID_CHECK_ENABLED, rule.enabled);
    }

    fn selected_index(window: HWND) -> Option<usize> {
        let listbox = unsafe { GetDlgItem(Some(window), ID_LISTBOX) }.ok()?;
        let idx = unsafe { SendMessageW(listbox, LB_GETCURSEL, None, None).0 };
        (idx >= 0).then_some(idx as usize)
    }

    fn selected_tag(&self, window: HWND) -> Option<TagId> {
        let combo = unsafe { GetDlgItem(Some(window), ID_COMBO_TAG) }.ok()?;
        let idx = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None).0 };
        let idx = usize::try_from(idx).ok()?;
        self.tags.get(idx).map(|t| t.id.clone())
    }

    /// Builds one rule from the input fields. When it cannot be built, or has no effect even if
    /// built, it shows the reason and returns `None`.
    ///
    /// Both "Add" and "Update" go through here. If the verification were written in two places, a
    /// loophole would open that only one of them passes.
    fn rule_from_fields(&self, window: HWND) -> Option<TagRule> {
        let Some(tag) = self.selected_tag(window) else {
            // There is not even one tag (the combo is empty). Have the user create one first.
            warn(window, &crate::fl!("dialog-tag-rules-need-a-tag"));
            return None;
        };
        let condition = text_of(window, ID_EDIT_CONDITION);
        let under = text_of(window, ID_EDIT_UNDER);

        let parsed = parse_condition(&condition);
        if !parsed.dropped.is_empty()
            && !confirm(
                window,
                &crate::fl!(
                    "dialog-tag-rules-dropped-tokens",
                    tokens = parsed
                        .dropped
                        .iter()
                        .map(|k| format!("{k}:"))
                        .collect::<Vec<_>>()
                        .join(" ")
                ),
            )
        {
            return None;
        }

        let rule = TagRule::new(
            tag,
            &condition,
            &under,
            is_checked(window, ID_CHECK_ENABLED),
        );
        if rule.is_unbounded() {
            // A rule with neither a condition nor a location matches every item. Letting it be
            // saved would turn the list one solid color.
            warn(window, &crate::fl!("dialog-tag-rules-needs-a-condition"));
            return None;
        }
        Some(rule)
    }

    /// Reflects the edit result in the store and rebuilds the list.
    ///
    /// **Handing it to the store is the only way to reflect it** ([`TagManager::set_rules`]). If
    /// only `self.rules` were rewritten without going through it, the preprocessed rules would not
    /// be rebuilt, and a state would arise where a rule appears in the list but has no effect on
    /// the rows.
    fn commit(&mut self, window: HWND, select: Option<usize>) {
        self.store.set_rules(self.rules.clone());
        // `set_rules` drops a rule that points to a tag missing from the definitions, so re-fetch
        // to align.
        self.rules = self.store.rules();
        self.changed = true;
        self.populate(window, select);
    }
}

impl DialogHandler for DialogState {
    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = unsafe { self.create_controls(window) } {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return LRESULT(-1);
        }
        self.populate(window, Some(0));
        if let Ok(listbox) = unsafe { GetDlgItem(Some(window), ID_LISTBOX) } {
            unsafe {
                let _ = SetFocus(Some(listbox));
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_KEYDOWN && wparam.0 == VK_ESCAPE.0 as usize {
            DialogHelper::restore_parent_and_close(window);
            return Some(LRESULT(0));
        }
        None
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        match id {
            ID_LISTBOX => {
                // Pick up only the selection change. Unless this is narrowed, even `LBN_KILLFOCUS`
                // writes the fields back, and even after typing values into the input fields,
                // pressing "Add" registers the selected rule's values (#1946).
                if code == LBN_SELCHANGE
                    && let Some(index) = Self::selected_index(window)
                {
                    self.load_fields(window, index);
                }
            }
            ID_BTN_ADD => {
                if let Some(rule) = self.rule_from_fields(window) {
                    self.rules.push(rule);
                    let last = self.rules.len().saturating_sub(1);
                    self.commit(window, Some(last));
                }
            }
            ID_BTN_UPDATE => {
                if let Some(index) = Self::selected_index(window)
                    && index < self.rules.len()
                    && let Some(rule) = self.rule_from_fields(window)
                {
                    self.rules[index] = rule;
                    self.commit(window, Some(index));
                }
            }
            ID_BTN_DELETE => {
                // Deletion gets no confirmation. A rule is not an assignment itself, so deleting it
                // loses none of the tags attached by hand (this differs from tag deletion, which
                // does ask for confirmation).
                if let Some(index) = Self::selected_index(window)
                    && index < self.rules.len()
                {
                    self.rules.remove(index);
                    self.commit(window, Some(index));
                }
            }
            // 2 = IDCANCEL (when `IsDialogMessageW` converts VK_ESCAPE and sends it)
            ID_BTN_CLOSE | 2 => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }
}

fn add_string(control: HWND, message: u32, text: &str) {
    let wide = HSTRING::from(text);
    unsafe {
        let _ = SendMessageW(control, message, None, Some(LPARAM(wide.as_ptr() as isize)));
    }
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(control) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        unsafe {
            let _ = SetWindowTextW(control, &HSTRING::from(text));
        }
    }
}

/// The content of an input field (leading and trailing whitespace is dropped).
fn text_of(window: HWND, ctrl_id: i32) -> String {
    let Ok(control) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
        return String::new();
    };
    let len = unsafe { GetWindowTextLengthW(control) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let read = unsafe { GetWindowTextW(control, &mut buf) };
    String::from_utf16_lossy(&buf[..read as usize])
        .trim()
        .to_string()
}

fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
    if let Ok(control) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        unsafe {
            let _ = SendMessageW(
                control,
                BM_SETCHECK,
                Some(WPARAM(if checked { BST_CHECKED } else { 0 })),
                None,
            );
        }
    }
}

fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    let Ok(control) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
        return false;
    };
    unsafe { SendMessageW(control, BM_GETCHECK, None, None).0 as usize == BST_CHECKED }
}

fn warn(window: HWND, text: &str) {
    unsafe {
        MessageBoxW(
            Some(window),
            &HSTRING::from(text),
            &HSTRING::from(crate::fl!("dialog-tag-rules-title")),
            MB_OK | MB_ICONWARNING,
        );
    }
}

/// Asks whether to continue. The default is not "OK"; it is left to the user's explicit action
/// (`MB_OKCANCEL`).
fn confirm(window: HWND, text: &str) -> bool {
    let result = unsafe {
        MessageBoxW(
            Some(window),
            &HSTRING::from(text),
            &HSTRING::from(crate::fl!("dialog-tag-rules-title")),
            MB_OKCANCEL | MB_ICONWARNING,
        )
    };
    result == MESSAGEBOX_RESULT(1) // IDOK
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::layout_constants::{
        assert_button_fits_in_every_catalog, assert_check_fits_in_every_catalog,
        assert_controls_do_not_overlap, assert_label_fits_in_every_catalog,
    };

    /// The captions fit the controls that show them, in every catalog (#2988). The guide below the
    /// fields lost its last lines in de, and the small buttons were cut off.
    #[test]
    fn tag_rules_text_fits_every_catalog() {
        for key in [
            "dialog-tag-rules-label-tag",
            "dialog-tag-rules-label-condition",
            "dialog-tag-rules-label-under",
        ] {
            assert_label_fits_in_every_catalog(key, FIELD_W, LABEL_H);
        }
        assert_check_fits_in_every_catalog("dialog-tag-rules-check-enabled", FIELD_W);
        assert_label_fits_in_every_catalog("dialog-tag-rules-hint", FIELD_W, HINT_H);
        for key in [
            "dialog-tag-rules-btn-add",
            "dialog-tag-rules-btn-update",
            "dialog-tag-rules-btn-delete",
        ] {
            assert_button_fits_in_every_catalog(key, SMALL_BTN_W);
        }
        assert_button_fits_in_every_catalog("dialog-tag-rules-btn-close", BTN_W);
    }

    /// The example in the condition caption is one a user can type as shown and see match
    /// something (#3033). The earlier `*.bak type:txt` matched nothing: `txt` is not a group name,
    /// so `type:txt` became an exact `.txt` extension that can never hold together with `*.bak`.
    ///
    /// The example is the same text in every catalog — it is search syntax, not prose — so it is
    /// taken from each catalog and compared with the one in en, and the en one is evaluated.
    #[test]
    fn the_condition_example_matches_a_real_item() {
        use crate::application::tag_rule::TagRuleSet;
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::dialogs::layout_constants::{catalog_locales, ftl_message};

        const KEY: &str = "dialog-tag-rules-label-condition";
        let example_of = |locale: &str| {
            let caption = ftl_message(locale, KEY);
            let start = caption
                .find("*.bak")
                .unwrap_or_else(|| panic!("{KEY} in {locale} has no `*.bak` example: {caption}"));
            let rest = &caption[start..];
            let end = rest.find([')', '）']).unwrap_or_else(|| {
                panic!("{KEY} in {locale} does not close the example: {caption}")
            });
            rest[..end].trim().to_string()
        };

        let example = example_of("en");
        for locale in catalog_locales() {
            assert_eq!(
                example_of(&locale),
                example,
                "the example in {locale} differs from en"
            );
        }

        let parsed = parse_condition(&example);
        assert!(
            parsed.dropped.is_empty(),
            "{example} loses {:?}",
            parsed.dropped
        );
        let rules = [TagRule::new(TagId::new("t1"), &example, "", true)];
        let set = TagRuleSet::compile(&rules);
        let applied = |name: &str, size: u64| {
            let path = format!(r"C:\work\{name}");
            let item = FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(&path),
                FileType::File,
                size,
                None,
                0,
            );
            let key = VirtualPath::from_string(&path).to_canonical_url();
            set.tags_for(Some(&key), &item, &|| None)
        };
        let big = 2 * 1024 * 1024;
        assert_eq!(
            applied("old.bak", big),
            vec![TagId::new("t1")],
            "{example} matches nothing"
        );
        assert!(
            applied("notes.txt", big).is_empty(),
            "{example} does not narrow by name"
        );
        assert!(
            applied("small.bak", 100).is_empty(),
            "{example} does not narrow by the second token"
        );
    }

    /// The fields on the right do not overlap one another (#2988: the labels got taller).
    #[test]
    fn the_fields_on_the_right_do_not_overlap() {
        assert_controls_do_not_overlap(&[
            (FIELD_X, TAG_LABEL_Y, FIELD_W, LABEL_H),
            (FIELD_X, TAG_COMBO_Y, FIELD_W, EDIT_H),
            (FIELD_X, CONDITION_LABEL_Y, FIELD_W, LABEL_H),
            (FIELD_X, CONDITION_EDIT_Y, FIELD_W, EDIT_H),
            (FIELD_X, UNDER_LABEL_Y, FIELD_W, LABEL_H),
            (FIELD_X, UNDER_EDIT_Y, FIELD_W, EDIT_H),
            (FIELD_X, CHECK_Y, FIELD_W, CHECK_H),
            (FIELD_X, HINT_Y, FIELD_W, HINT_H),
            (FIELD_X, SMALL_BTN_Y, FIELD_W, SMALL_BTN_H),
        ]);
    }
}
