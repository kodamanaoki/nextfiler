//! Batch rename dialog (#935, parent #43).
//!
//! The upper part edits the name template, the replacement, the counter defaults, the padding and
//! the case conversion; the ListView below previews "Current Name / New Name / Status" in real
//! time. Building the rule and computing the plan are delegated to
//! [`crate::application::batch_rename`]; this dialog only collects the input and draws the
//! result.
//!
//! Rows in conflict (duplicate within the batch, existing file, invalid name) are drawn in red.
//! While even one conflict exists, or while there are 0 items to change, the execute button is
//! disabled. On OK the computed [`RenamePlan`] is returned as it is, and the caller
//! (`FileOperationController`) uses it for job submission and the Undo record.
//!
//! The stages are not exclusive "operations"; they are applied **together in a fixed order**
//! (#1386): name template → replacement → padding → case conversion. Every stage does nothing by
//! default, so using only one stage gives the same result as the former exclusive operation. All
//! rows are always shown and nothing is shown selectively (only while the padding stage is
//! disabled are its dependent controls disabled). The counter row holds the default values of the
//! `{counter}` token, which affect both the name template and the replacement string. The search
//! mode (plain text/wildcard/regular expression, #936) and "Ignore case" are parameters of the
//! replacement stage, while whether the extension is included is handled by a check box shared by
//! all stages. The insert button (#2573) puts the token into **the field of its own row** (the
//! name field for the name row, the replacement field for the replacement row).
//!
//! An invalid regular expression or token format shows a message in the summary field at the
//! preview stage and suppresses execution.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_GRAYTEXT, GetSysColor, HFONT};
use windows::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NEWFONT, CDRF_NOTIFYITEMDRAW,
    EM_REPLACESEL, ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT,
    LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, NM_CUSTOMDRAW, NMHDR, NMLVCUSTOMDRAW,
    WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::GetParent;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON,
    CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CBN_EDITCHANGE, CBN_SELCHANGE,
    CBN_SELENDOK, CBS_DROPDOWN, CreatePopupMenu, DestroyMenu, EN_CHANGE, ES_AUTOHSCROLL, ES_NUMBER,
    GetDlgItem, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsWindow, MF_STRING,
    PostMessageW, SendMessageW, SetWindowTextW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN,
    TrackPopupMenu, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_NOTIFY, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::application::batch_rename::{
    CaseMode, ComposeError, ComposeSpec, ComposedRule, ConflictKind, DEFAULT_NAME_TEMPLATE,
    EntryStatus, ExtensionScope, FolderRules, NumberTarget, PadSpec, PadWidth, RenamePlan,
    RenameRule, ReplaceSpec, SearchMode, build_plan,
};
use crate::application::rename_tokens::{
    CounterDefaults, ItemFacts, PathNames, RenameTemplate, Scanned, TemplateError, TokenLookup,
    folder_names,
};
use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::FileSystem;
use crate::domain::config::BatchRenamePresetConfig;
use crate::domain::file_system::FileType;
// The conventions of a named list (an empty name is not registered, the same name overwrites,
// the order is the saved order) are held by `domain::named_presets` (extracted in #1487, when the
// pattern-mark presets became its second user). Here only the names are aligned.
use crate::domain::file_system::NameEquivalence;
use crate::domain::fs_boundary_path::{boundary_name, has_encoded_name};
use crate::domain::named_presets::{
    button_states as preset_button_states, find as find_preset,
    normalize_name as normalize_preset_name, sanitize as sanitize_presets, upsert as upsert_preset,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::windows::window_state::roles_controller::resolves_as_virtual;

/// `BS_AUTORADIOBUTTON`. The `windows` crate has no constant for it in `WindowsAndMessaging`, so
/// the Win32 value is placed directly, as in `panel_theme`.
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BST_CHECKED: usize = 1;

// Named presets (#1452)
const ID_PRESET_LABEL: i32 = 90;
const ID_PRESET_COMBO: i32 = 91;
const ID_PRESET_SAVE: i32 = 92;
const ID_PRESET_DELETE: i32 = 93;

// Name template (stage 1 of the composition, #1386)
const ID_NAME_LABEL: i32 = 100;
const ID_NAME_EDIT: i32 = 101;
/// The button that inserts a token into the name template (#2573 / #1386). It is a different
/// control from [`ID_REPLACE_META_BUTTON`] of the replacement row; each puts the token into the
/// field of its own row.
const ID_NAME_META_BUTTON: i32 = 102;

// Replacement (stage 2 of the composition. Find/replace of #935 + the search mode and case
// sensitivity of #936)
const ID_SEARCH_LABEL: i32 = 110;
const ID_SEARCH_EDIT: i32 = 111;
const ID_REPLACE_LABEL: i32 = 112;
const ID_REPLACE_EDIT: i32 = 113;
const ID_MODE_LABEL: i32 = 114;
const ID_MODE_FIXED: i32 = 115;
const ID_MODE_WILDCARD: i32 = 116;
const ID_MODE_REGEX: i32 = 117;
const ID_CASE_CHECK: i32 = 118;
/// The button that inserts a token into the replacement string (#2573).
const ID_REPLACE_META_BUTTON: i32 = 119;

// Counter defaults (the omitted values of `{counter}`, #937 / #1386)
const ID_COUNTER_LABEL: i32 = 120;
const ID_SEQ_START_LABEL: i32 = 124;
const ID_SEQ_START_EDIT: i32 = 125;
const ID_SEQ_STEP_LABEL: i32 = 126;
const ID_SEQ_STEP_EDIT: i32 = 127;
const ID_SEQ_WIDTH_LABEL: i32 = 128;
const ID_SEQ_WIDTH_EDIT: i32 = 129;

// Padding (stage 3 of the composition, #937 / #1386)
const ID_PAD_LABEL: i32 = 140;
const ID_PAD_AUTO_CHECK: i32 = 141;
const ID_PAD_WIDTH_EDIT: i32 = 142;
const ID_PAD_TARGET_LABEL: i32 = 143;
const ID_PAD_TARGET_ALL: i32 = 144;
const ID_PAD_TARGET_FIRST: i32 = 145;
const ID_PAD_TARGET_LAST: i32 = 146;
const ID_PAD_TARGET_NTH: i32 = 147;
const ID_PAD_NTH_EDIT: i32 = 148;
/// Whether to apply the padding stage (#1386). While it is cleared, the other padding controls are
/// disabled.
const ID_PAD_ENABLE_CHECK: i32 = 149;

// Case conversion (stage 4 of the composition, #938 / #1386). It is a different thing from
// `ID_CASE_CHECK` ("Ignore case" of the replacement), so these use `CASE_MODE` as a prefix to
// prevent mix-ups.
const ID_CASE_MODE_LABEL: i32 = 150;
const ID_CASE_MODE_UPPER: i32 = 151;
const ID_CASE_MODE_LOWER: i32 = 152;
const ID_CASE_MODE_TITLE: i32 = 153;
/// "Unchanged" (#1386). The default of the case conversion stage.
const ID_CASE_MODE_NONE: i32 = 154;

// Shared by all stages
const ID_EXT_CHECK: i32 = 160;
const ID_LISTVIEW: i32 = 161;
const ID_SUMMARY: i32 = 162;

/// The controls usable only while the padding stage is enabled (#1386). The stage's own enable
/// check box ([`ID_PAD_ENABLE_CHECK`]) is not included — if it were, it could not be turned back
/// on once cleared. Whether each control is enabled is decided by [`pad_control_enabled`].
const PAD_STAGE_IDS: &[i32] = &[
    ID_PAD_AUTO_CHECK,
    ID_PAD_WIDTH_EDIT,
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
    ID_PAD_NTH_EDIT,
];

/// The token insert buttons (#2573 / #1386). Pressing one shows a popup of the token list.
/// The field it inserts into is [`meta_button_target`].
const META_BUTTON_IDS: &[i32] = &[ID_NAME_META_BUTTON, ID_REPLACE_META_BUTTON];

/// The text input fields. They catch `EN_CHANGE` and update the preview.
const EDIT_IDS: &[i32] = &[
    ID_NAME_EDIT,
    ID_SEARCH_EDIT,
    ID_REPLACE_EDIT,
    ID_SEQ_START_EDIT,
    ID_SEQ_STEP_EDIT,
    ID_SEQ_WIDTH_EDIT,
    ID_PAD_WIDTH_EDIT,
    ID_PAD_NTH_EDIT,
];

/// The radio buttons/check boxes whose click updates the preview.
const TOGGLE_IDS: &[i32] = &[
    ID_CASE_MODE_NONE,
    ID_CASE_MODE_UPPER,
    ID_CASE_MODE_LOWER,
    ID_CASE_MODE_TITLE,
    ID_MODE_FIXED,
    ID_MODE_WILDCARD,
    ID_MODE_REGEX,
    ID_CASE_CHECK,
    ID_EXT_CHECK,
    ID_PAD_ENABLE_CHECK,
    ID_PAD_AUTO_CHECK,
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
];

/// The named preset row (#1452). It exists only so that `all_control_ids_cover_every_group`
/// can check that nothing was left off `ALL_CONTROL_IDS` (treated the same as `LIST_CHROME_W`).
#[cfg(test)]
const PRESET_IDS: &[i32] = &[
    ID_PRESET_LABEL,
    ID_PRESET_COMBO,
    ID_PRESET_SAVE,
    ID_PRESET_DELETE,
];

/// The radio group of the search mode (#936). It is used to clear the others when a preset call
/// reselects one of them (an auto radio button is exclusive only for **the user's click**; just
/// sending `BM_SETCHECK` leaves the previous selection).
const MODE_RADIO_IDS: &[i32] = &[ID_MODE_FIXED, ID_MODE_WILDCARD, ID_MODE_REGEX];

/// The radio group of the case conversion (#938 / #1386). Its purpose is the same as
/// [`MODE_RADIO_IDS`].
const CASE_MODE_RADIO_IDS: &[i32] = &[
    ID_CASE_MODE_NONE,
    ID_CASE_MODE_UPPER,
    ID_CASE_MODE_LOWER,
    ID_CASE_MODE_TITLE,
];

/// The radio group of the padding target (#937). Its purpose is the same as [`MODE_RADIO_IDS`].
const PAD_TARGET_RADIO_IDS: &[i32] = &[
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
];

/// The targets of font application. Every control goes here (one that is left out is the only
/// one drawn in the system font).
const ALL_CONTROL_IDS: &[i32] = &[
    ID_PRESET_LABEL,
    ID_PRESET_COMBO,
    ID_PRESET_SAVE,
    ID_PRESET_DELETE,
    ID_NAME_LABEL,
    ID_NAME_EDIT,
    ID_NAME_META_BUTTON,
    ID_SEARCH_LABEL,
    ID_SEARCH_EDIT,
    ID_REPLACE_LABEL,
    ID_REPLACE_EDIT,
    ID_REPLACE_META_BUTTON,
    ID_MODE_LABEL,
    ID_MODE_FIXED,
    ID_MODE_WILDCARD,
    ID_MODE_REGEX,
    ID_CASE_CHECK,
    ID_COUNTER_LABEL,
    ID_SEQ_START_LABEL,
    ID_SEQ_START_EDIT,
    ID_SEQ_STEP_LABEL,
    ID_SEQ_STEP_EDIT,
    ID_SEQ_WIDTH_LABEL,
    ID_SEQ_WIDTH_EDIT,
    ID_PAD_LABEL,
    ID_PAD_ENABLE_CHECK,
    ID_PAD_AUTO_CHECK,
    ID_PAD_WIDTH_EDIT,
    ID_PAD_TARGET_LABEL,
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
    ID_PAD_NTH_EDIT,
    ID_CASE_MODE_LABEL,
    ID_CASE_MODE_NONE,
    ID_CASE_MODE_UPPER,
    ID_CASE_MODE_LOWER,
    ID_CASE_MODE_TITLE,
    ID_EXT_CHECK,
    ID_LISTVIEW,
    ID_SUMMARY,
    id::ID_OK,
    id::ID_CANCEL,
];

/// The client width. With #938 there are 4 operations, and at 560 each operation radio button got
/// only 108px, so the Japanese `大文字小文字` (about 111px including the check glyph) no longer
/// fit; the width was widened. The row slots are relative to `FIELD_X`, so the existing rows are
/// left alone and only the margin grows.
///
/// #967 widened it further, 600 → 620. It was increased by the amount [`LABEL_W`] was widened, to
/// keep [`FIELD_W`] at 484 (every row-slot table uses up all of `FIELD_W`, so a narrower width
/// would require repacking every row).
///
/// #2988 widened it again, 620 → 759, and [`LABEL_W`] 104 → 137: with the 5 catalogs the longest
/// captions (de / zh-CN) needed 114 px for the labels and up to 586 px for the case row, so
/// [`FIELD_W`] went 484 → 590 and the row slot tables below were repacked.
/// `batch_rename_text_fits_every_catalog` pins that every caption fits its slot.
const DIALOG_CLIENT_WIDTH: i32 = 759;
const MARGIN_H: i32 = 12;
/// The width of the left label column.
///
/// It was 84 originally, but that left only 5px of headroom for the English `Replace with:`
/// (79px measured at 96 DPI), and on a real machine (150%, frame 126px /
/// measured 123px) it wrapped and got cut off (#967). The label's STATIC is by default `SS_LEFT`,
/// i.e. **it word-wraps**, so when the width is exceeded the end is not cut off; the whole word is
/// sent to the second line, disappears outside the frame of height 20, and only `Replace` is left.
/// Moreover, the wrapping decision of a STATIC is stricter than the measured width (at 150% on a
/// real machine it wrapped even with a 126px frame and 123px measured; `DrawText(DT_WORDBREAK)`
/// alone under the same conditions does not wrap, so a difference of a few percent in the
/// measurement cannot tell which side is safe).
/// `label_column_has_headroom_for_longest_label` makes a 20% margin an invariant.
const LABEL_W: i32 = 137;
const FIELD_X: i32 = MARGIN_H + LABEL_W + 8; // 157
const FIELD_W: i32 = DIALOG_CLIENT_WIDTH - FIELD_X - MARGIN_H;
const ROW_H: i32 = 24;
/// The named preset row (#1452). It sits above every stage of the composition — a preset is the
/// row that decides "what to do from now" in one move, and the fields of the stages are filled in
/// as its result.
const PRESET_Y: i32 = 14;
/// The name template row (stage 1 of the composition, #1386). All the following rows are always
/// shown and are lined up at 32px intervals in the order they are applied, from the top.
const NAME_Y: i32 = PRESET_Y + 32;
/// The find row (the replacement stage).
const SEARCH_Y: i32 = NAME_Y + 32;
/// The replacement string row.
const REPLACE_Y: i32 = SEARCH_Y + 32;
/// The search mode row.
const MODE_Y: i32 = REPLACE_Y + 32;
/// The counter defaults row (the omitted values of `{counter}`).
const COUNTER_Y: i32 = MODE_Y + 32;
/// The first padding row (stage enable / auto / fixed digits).
const PAD_Y: i32 = COUNTER_Y + 32;
/// The second padding row (target).
const PAD_TARGET_Y: i32 = PAD_Y + 32;
/// The case conversion row.
const CASE_Y: i32 = PAD_TARGET_Y + 32;
const CHECK_Y: i32 = CASE_Y + 28;
const LIST_Y: i32 = CHECK_Y + 30;

/// The in-row slots, `(x offset, width)`. All are relative to `FIELD_X`.
///
/// The width is decided by the actual drawn width of the label string, so **do not tighten it by
/// looking at Japanese only**. In #936 the 3rd column was 120, and the English
/// `Regular expression(&E)` was cut off at `Regular express`, mnemonic and all. Keep the wording
/// short, and give all of the remainder to the column widths.
/// `added_rows_fit_within_dialog_width` verifies the fit and the overlap.
///
/// Preset row (#1452): name combo / Save button / Delete button.
///
/// The combo gets more than half of the width because what goes in it is an arbitrary name given
/// by the user (the button text is only `Save` / `Delete` and the Japanese `保存` / `削除`, which
/// leaves room to spare at 100px).
const PRESET_SLOTS: [(i32, i32); 3] = [(0, 370), (382, 100), (490, 100)];
/// The height handed to the preset combo. For a COMBOBOX only, the height of `CreateWindowExW` is
/// interpreted as **the height when the drop-down is open** (the height while closed is decided
/// by the font, so [`ROW_H`] has no effect). The value is 20px per row for 8 entries plus the
/// frame.
const PRESET_COMBO_DROP_H: i32 = ROW_H + 20 * 8;
/// The 3 radio buttons of the search mode (#936).
const MODE_RADIOS: [(i32, i32); 3] = [(0, 140), (144, 160), (308, 136)];
/// The 4 radio buttons of the case conversion (#938 / #1386). The actual drawn widths in Japanese
/// (including the check glyph, approximate) are 91 for `変更しない`, 105 for `すべて大文字` and
/// `すべて小文字`, and 119px for `タイトルケース`; the free width is distributed among the columns.
const CASE_MODE_RADIOS: [(i32, i32); 4] = [(0, 110), (114, 170), (288, 136), (428, 158)];
/// The 2 shared check boxes (extension scope / case sensitivity).
///
/// Measured (Segoe UI Variable Text / Yu Gothic UI 14px, including the 21px check glyph):
/// the longest is `Include file extension` in the 1st column and the Japanese
/// `大文字小文字を区別しない` in the 2nd column at 185px (the English `Ignore case` is 92px).
/// Originally 190/248 left only 10px of headroom in the 1st column, so some was lent from the
/// spare 2nd column to give both at least 30px of headroom.
const CHECK_COLUMNS: [(i32, i32); 2] = [(0, 278), (284, 260)];
/// The rightmost slot of the insert button (#2573). The name row and the replacement row share
/// it. The width is a value that fits the English `Metadata(&M)...` of the time of #2573 (about
/// 100px); in #1370, which added the date and folder names, the label was shortened to
/// `Macros(&M)...` / the Japanese `差し込み(&M)...`.
const META_BUTTON_SLOT: (i32, i32) = (FIELD_W - 116, 116);
/// Name row and replacement row: input field / insert button. The field extends to just before
/// the button (leaving 4px).
const META_ROW_SLOTS: [(i32, i32); 2] = [(0, META_BUTTON_SLOT.0 - 4), META_BUTTON_SLOT];
/// Counter row: start label / start field / step label / step field / digits label / digits
/// field. The label column at the head of the row holds "Counter:", so each item's label is
/// inside the row.
const COUNTER_SLOTS: [(i32, i32); 6] = [
    (0, 96),
    (100, 64),
    (168, 96),
    (268, 64),
    (336, 96),
    (436, 64),
];
/// Padding row 1: stage enable check / auto check / fixed digits field.
const PAD_ROW1_SLOTS: [(i32, i32); 3] = [(0, 160), (164, 274), (442, 68)];
/// Padding row 2: 4 target radio buttons / the field for the value of "Nth". "First" is 78 for
/// pt-BR (#3019).
const PAD_ROW2_SLOTS: [(i32, i32); 5] = [(0, 84), (88, 78), (170, 76), (250, 88), (344, 68)];

const LIST_H: i32 = 200;
const LIST_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_H: i32 = 30;
/// The widths of the OK (execute) and Cancel buttons (#2988): the execute caption of de needs 132.
const BUTTON_WIDTHS: [i32; 2] = [136, 96];
const BUTTON_Y: i32 = SUMMARY_Y + 20 + 12;
/// The height. With #1386 all stages are always shown (the per-exclusive-operation selective
/// display was abolished), so it went from 502 to about 610 logical px (about 641 with the
/// caption). On an environment whose work area is only about 576 logical px (125% of 1366x768,
/// etc.) the bottom edge can be cut off, but that is accepted as the price of abolishing the
/// selective display.
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;
const LIST_COL_WIDTHS: [i32; 3] = [260, 260, 160];
/// The part of the ListView width that cannot be used for columns. The frame (1px on each of the
/// left and right of `WS_BORDER`) and the vertical scroll bar (`SM_CXVSCROLL` = 17px at 96dpi).
/// Both the column widths and this margin scale at the same rate with DPI, so logical coordinates
/// are enough.
///
/// If the sum of the column widths eats into it, then the moment the number of selected items
/// exceeds the visible area and the vertical scroll bar appears, even a **horizontal** scroll bar
/// appears, and the preview loses one row. It is an invariant not used at run time (the column
/// widths are still handed over as [`LIST_COL_WIDTHS`]), so it exists only for
/// `list_columns_leave_room_for_scrollbar`.
#[cfg(test)]
const LIST_CHROME_W: i32 = 2 + 17;

/// The measured maximum width of the text placed in the left label column (96 DPI, Segoe UI
/// Variable Text 14px, `GetTextExtentPoint32W`). The English `Replace with:` is the longest at
/// 79px; the Japanese ones, such as `検索:`, are around 42px.
///
/// It is kept as the basis for when [`LABEL_W`] is tightened. When the text is added or changed,
/// measure again here too (`label_column_has_headroom_for_longest_label` checks the difference
/// from [`LABEL_W`]).
#[cfg(test)]
const WIDEST_LABEL_PX: i32 = 114;

/// The upper limit of the counter start value and step. It prevents the name from becoming
/// unrealistically long.
const MAX_SEQ_VALUE: u64 = 999_999_999_999;
/// The upper limit of the zero-padding digit count (shared by the counter and the padding). The
/// application side also has [`crate::application::batch_rename::MAX_ZERO_PAD_WIDTH`] as a last
/// line of defense; this one rounds the input before that.
const MAX_DIGIT_WIDTH: u64 = 12;
/// The largest n that "Nth" can specify.
const MAX_NTH: u64 = 99;

const DEFAULT_SEQ_START: u64 = 1;
const DEFAULT_SEQ_STEP: u64 = 1;
const DEFAULT_SEQ_WIDTH: u64 = 3;
const DEFAULT_PAD_WIDTH: u64 = 2;
const DEFAULT_NTH: u64 = 1;

/// The text color of a conflict row (red). `COLORREF` is 0x00BBGGRR.
const CONFLICT_COLOR: COLORREF = COLORREF(0x0000_00C0);

/// The reason the rule could not be built (invalid mid-input; it is shown in the summary field and
/// suppresses execution).
///
/// The search pattern (a regular expression syntax error), the format error of `{taken:<format>}`
/// in the name template and replacement string (#2573), and the specification error of
/// `{name:<range>}` / `{counter:<spec>}` (#1386) are kept by kind because the text shown for each
/// differs. The text is looked up through i18n at display time.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RuleError {
    /// The search pattern is invalid (one line of the `regex` explanation).
    Pattern(String),
    /// The format of `{taken:<format>}` is invalid (the invalid format itself).
    InvalidDateFormat(String),
    /// The specification of `{name:<range>}` / `{counter:<spec>}` is invalid (the token itself,
    /// including `{` and `}`).
    InvalidToken(String),
}

impl From<TemplateError> for RuleError {
    fn from(err: TemplateError) -> Self {
        match err {
            TemplateError::InvalidDateFormat(format) => RuleError::InvalidDateFormat(format),
            TemplateError::InvalidToken(token) => RuleError::InvalidToken(token),
        }
    }
}

impl From<ComposeError> for RuleError {
    fn from(err: ComposeError) -> Self {
        match err {
            ComposeError::Template(e) => RuleError::from(e),
            ComposeError::Pattern(message) => RuleError::Pattern(message),
        }
    }
}

impl RuleError {
    /// The one line shown in the summary field.
    fn summary(&self) -> String {
        match self {
            RuleError::Pattern(detail) => {
                crate::fl!("batch-rename-invalid-pattern", detail = detail.as_str())
            }
            RuleError::InvalidDateFormat(format) => {
                crate::fl!("batch-rename-invalid-date-format", format = format.as_str())
            }
            RuleError::InvalidToken(token) => {
                crate::fl!("batch-rename-invalid-token", token = token.as_str())
            }
        }
    }
}

/// Only the input values needed to build the rule, gathered together.
///
/// It holds no HWND or font, so it can be tested on its own, and reading the controls
/// ([`read_inputs`](DialogState::read_inputs)) is separated from assembling the rule.
/// Each field corresponds to one stage of the composition (or a default that spans stages)
/// (#1386).
#[derive(Debug, PartialEq, Eq)]
struct RuleInputs {
    /// The name template (stage 1). The default is [`DEFAULT_NAME_TEMPLATE`] (changes nothing).
    template: String,
    /// The find string of the replacement (stage 2). If empty, nothing is replaced.
    search: String,
    replace: String,
    /// How the find string is interpreted (#936).
    mode: SearchMode,
    /// Ignore case (#936).
    ignore_case: bool,
    /// The omitted values of `{counter}` (the counter row). They affect both the name template
    /// and the replacement string.
    seq_start: u64,
    seq_step: u64,
    seq_width: usize,
    /// Whether to apply the padding stage (stage 3). While false, the `pad_*` below have no
    /// effect.
    pad_enabled: bool,
    /// Whether the padding width automatically follows "the largest digit count in the batch".
    pad_auto: bool,
    /// The fixed digit count used when `pad_auto` is false.
    pad_width: usize,
    pad_target: NumberTarget,
    /// Case conversion (stage 4, #938). `None` leaves it unchanged.
    case_mode: Option<CaseMode>,
}

impl Default for RuleInputs {
    fn default() -> Self {
        Self {
            template: DEFAULT_NAME_TEMPLATE.to_string(),
            search: String::new(),
            replace: String::new(),
            mode: SearchMode::Fixed,
            ignore_case: false,
            seq_start: DEFAULT_SEQ_START,
            seq_step: DEFAULT_SEQ_STEP,
            seq_width: DEFAULT_SEQ_WIDTH as usize,
            pad_enabled: false,
            pad_auto: true,
            pad_width: DEFAULT_PAD_WIDTH as usize,
            pad_target: NumberTarget::All,
            case_mode: None,
        }
    }
}

impl RuleInputs {
    /// Builds the rule to apply from the current input. If the pattern or a token is invalid, it
    /// returns a reason for display.
    ///
    /// The padding "Auto" cannot decide the width without looking at the whole batch, so
    /// [`ComposedRule::build`] fixes it from the result of applying the name template and the
    /// replacement to all items. It looks up the intermediate names at that point, so `lookup` and
    /// `scope` must be the same ones handed to [`build_plan`].
    fn build_rule<'m>(
        &self,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
        lookup: &dyn Fn(usize) -> TokenLookup<'m>,
    ) -> Result<ComposedRule, RuleError> {
        let spec = ComposeSpec {
            template: self.template.clone(),
            replace: ReplaceSpec {
                mode: self.mode,
                search: self.search.clone(),
                replace: self.replace.clone(),
                case_insensitive: self.ignore_case,
                ..ReplaceSpec::default()
            },
            counter: CounterDefaults {
                start: self.seq_start,
                step: self.seq_step,
                width: self.seq_width,
            },
            pad: self.pad_enabled.then_some(PadSpec {
                target: self.pad_target,
                width: if self.pad_auto {
                    PadWidth::Auto
                } else {
                    PadWidth::Fixed(self.pad_width)
                },
            }),
            case: self.case_mode,
        };
        ComposedRule::build(&spec, items, scope, lookup).map_err(RuleError::from)
    }
}

// ---- Named presets (#1452) ----
//
// The choices written to the settings are strings, not enums, and the conversion and the
// fallback to the default are held here (see the description of [`BatchRenamePresetConfig`]).
// **The spellings are paired with the documentation on the domain side**, so change both when
// changing one. `preset_config_keys_round_trip` checks that all of them are covered.

/// Search mode ⇄ settings key (#936).
fn search_mode_config_key(mode: SearchMode) -> &'static str {
    match mode {
        SearchMode::Fixed => "fixed",
        SearchMode::Wildcard => "wildcard",
        SearchMode::Regex => "regex",
    }
}

fn search_mode_from_config_key(key: &str) -> Option<SearchMode> {
    ALL_SEARCH_MODES
        .into_iter()
        .find(|&m| search_mode_config_key(m) == key)
}

/// Case conversion choice ⇄ settings key (#938 / #1386). `None` (unchanged) is `"none"`.
fn case_mode_config_key(mode: Option<CaseMode>) -> &'static str {
    match mode {
        None => "none",
        Some(CaseMode::Upper) => "upper",
        Some(CaseMode::Lower) => "lower",
        Some(CaseMode::Title) => "title",
    }
}

/// Settings key ⇄ case conversion choice. An unknown spelling gives `None` on the outside (the
/// caller falls back to the default). The inner `None` is "unchanged" (`"none"`).
fn case_mode_from_config_key(key: &str) -> Option<Option<CaseMode>> {
    ALL_CASE_CHOICES
        .into_iter()
        .find(|&m| case_mode_config_key(m) == key)
}

/// Padding target ⇄ settings key (#937).
///
/// Only [`NumberTarget::Nth`] carries a value, and **it is not put in the key but written to a
/// separate field (`pad_nth`)**. With a composite key such as `"nth:3"`, misreading n would drop
/// the whole target into an unknown spelling, and the gentle restoration "the target stays Nth
/// and only n goes back to the default" would not be possible.
fn pad_target_config_key(target: NumberTarget) -> &'static str {
    match target {
        NumberTarget::All => "all",
        NumberTarget::First => "first",
        NumberTarget::Last => "last",
        NumberTarget::Nth(_) => "nth",
    }
}

/// Builds the padding target from a settings key and n. `nth` is used only for `"nth"`.
fn pad_target_from_config_key(key: &str, nth: u64) -> Option<NumberTarget> {
    match key {
        "all" => Some(NumberTarget::All),
        "first" => Some(NumberTarget::First),
        "last" => Some(NumberTarget::Last),
        "nth" => Some(NumberTarget::Nth(nth.clamp(1, MAX_NTH) as usize)),
        _ => None,
    }
}

/// Extension handling ⇄ settings key.
fn scope_config_key(scope: ExtensionScope) -> &'static str {
    match scope {
        ExtensionScope::Stem => "stem",
        ExtensionScope::FullName => "full-name",
    }
}

fn scope_from_config_key(key: &str) -> Option<ExtensionScope> {
    ALL_SCOPES.into_iter().find(|&s| scope_config_key(s) == key)
}

/// All the variants, used for the coverage test of the settings keys and for looking up an
/// unknown spelling.
const ALL_SEARCH_MODES: [SearchMode; 3] =
    [SearchMode::Fixed, SearchMode::Wildcard, SearchMode::Regex];
/// The choices of the case conversion (#1386). `None` is "unchanged".
const ALL_CASE_CHOICES: [Option<CaseMode>; 4] = [
    None,
    Some(CaseMode::Upper),
    Some(CaseMode::Lower),
    Some(CaseMode::Title),
];
const ALL_SCOPES: [ExtensionScope; 2] = [ExtensionScope::Stem, ExtensionScope::FullName];
/// The representative value of [`NumberTarget::Nth`] is 1 (only the key is looked at, so any n
/// will do). The reverse lookup ([`pad_target_from_config_key`]) takes n and so cannot be used
/// for searching; this is for the coverage test only.
#[cfg(test)]
const ALL_PAD_TARGETS: [NumberTarget; 4] = [
    NumberTarget::All,
    NumberTarget::First,
    NumberTarget::Last,
    NumberTarget::Nth(1),
];

impl RuleInputs {
    /// Turns the whole current input into a form that can be written to the settings
    /// ([`BatchRenamePresetConfig`]).
    ///
    /// **It writes all the fields instead of writing only the ones relevant to each stage.** Every
    /// value the user filled in while switching between stages is part of the contents of that
    /// preset, and it is as expected that all of them come back when it is called (see
    /// [`BatchRenamePresetConfig`] for details). Writing `name_template` is the mark of the new
    /// format (#1386); the `operation` / `seq_prefix` / `seq_suffix` of the old format are not
    /// written.
    fn to_preset(&self, name: &str, scope: ExtensionScope) -> BatchRenamePresetConfig {
        // **Receive `self` destructured.** If the fields are read as `self.foo`, adding a field
        // to [`RuleInputs`] passes here silently, and only that field does not ride on the preset
        // (it looks saved, but does not come back when called). With destructuring, the build
        // fails and we notice.
        let RuleInputs {
            template,
            search,
            replace,
            mode,
            ignore_case,
            seq_start,
            seq_step,
            seq_width,
            pad_enabled,
            pad_auto,
            pad_width,
            pad_target,
            case_mode,
        } = self;
        BatchRenamePresetConfig {
            name: Some(name.to_string()),
            name_template: Some(template.clone()),
            operation: None,
            extension_scope: Some(scope_config_key(scope).to_string()),
            search: Some(search.clone()),
            replace: Some(replace.clone()),
            search_mode: Some(search_mode_config_key(*mode).to_string()),
            ignore_case: Some(*ignore_case),
            seq_prefix: None,
            seq_suffix: None,
            seq_start: Some(*seq_start),
            seq_step: Some(*seq_step),
            seq_width: Some(*seq_width as u64),
            pad_enabled: Some(*pad_enabled),
            pad_auto: Some(*pad_auto),
            pad_width: Some(*pad_width as u64),
            pad_target: Some(pad_target_config_key(*pad_target).to_string()),
            pad_nth: Some(pad_nth_value(*pad_target)),
            case_mode: Some(case_mode_config_key(*case_mode).to_string()),
        }
    }

    /// Restores the whole input from the settings. A missing item or an unknown spelling falls
    /// back to the default for **that item only**.
    ///
    /// If `name_template` is present, it is read as is as the new format (#1386). If absent, it is
    /// converted as the old format (from when the operations were exclusive) by
    /// [`apply_legacy_operation`](Self::apply_legacy_operation).
    ///
    /// Numbers are rounded to the controls' upper limits ([`MAX_SEQ_VALUE`], etc.). The settings
    /// can be written by hand, so if a restored value is outside the range that can be read back
    /// from the controls, the preview and the saved value disagree.
    fn from_preset(preset: &BatchRenamePresetConfig) -> (Self, ExtensionScope) {
        let d = RuleInputs::default();
        let key = |v: &Option<String>| v.clone().unwrap_or_default();
        let bounded = |v: Option<u64>, default: u64, max: u64| v.unwrap_or(default).min(max);
        let mut inputs = RuleInputs {
            template: preset.name_template.clone().unwrap_or(d.template),
            search: preset.search.clone().unwrap_or(d.search),
            replace: preset.replace.clone().unwrap_or(d.replace),
            mode: search_mode_from_config_key(&key(&preset.search_mode)).unwrap_or(d.mode),
            ignore_case: preset.ignore_case.unwrap_or(d.ignore_case),
            seq_start: bounded(preset.seq_start, d.seq_start, MAX_SEQ_VALUE),
            seq_step: bounded(preset.seq_step, d.seq_step, MAX_SEQ_VALUE),
            seq_width: bounded(preset.seq_width, d.seq_width as u64, MAX_DIGIT_WIDTH) as usize,
            pad_enabled: preset.pad_enabled.unwrap_or(d.pad_enabled),
            pad_auto: preset.pad_auto.unwrap_or(d.pad_auto),
            pad_width: bounded(preset.pad_width, d.pad_width as u64, MAX_DIGIT_WIDTH) as usize,
            pad_target: pad_target_from_config_key(
                &key(&preset.pad_target),
                preset.pad_nth.unwrap_or(DEFAULT_NTH),
            )
            .unwrap_or(d.pad_target),
            case_mode: case_mode_from_config_key(&key(&preset.case_mode)).unwrap_or(d.case_mode),
        };
        if preset.name_template.is_none() {
            inputs.apply_legacy_operation(preset);
        }
        let scope =
            scope_from_config_key(&key(&preset.extension_scope)).unwrap_or(ExtensionScope::Stem);
        (inputs, scope)
    }

    /// Converts a preset of the old format (the exclusive operations before #1386) into input of
    /// the composition model.
    ///
    /// In the old format only the one operation chosen by `operation` took effect, so **only the
    /// stage of that operation** is enabled. If the values saved for the other operations (the
    /// find string of the replacement, the kind of case conversion, etc.) were put on their stages
    /// as they are, stages that originally had no effect would take effect at the same time and
    /// change the name. The values themselves, such as the counter, the search mode, and the width
    /// and target of the padding, are left as the saved values the caller read.
    fn apply_legacy_operation(&mut self, preset: &BatchRenamePresetConfig) {
        self.template = DEFAULT_NAME_TEMPLATE.to_string();
        self.pad_enabled = false;
        self.case_mode = None;
        match preset.operation.as_deref().unwrap_or_default() {
            "sequence" => {
                // The counter discarded the original name and composed `prefix + number + suffix`.
                self.template = format!(
                    "{}{{counter}}{}",
                    preset.seq_prefix.as_deref().unwrap_or_default(),
                    preset.seq_suffix.as_deref().unwrap_or_default()
                );
                self.search.clear();
            }
            "pad" => {
                self.search.clear();
                self.pad_enabled = true;
            }
            "case" => {
                self.search.clear();
                // The default of the old format is "UPPERCASE".
                self.case_mode =
                    case_mode_from_config_key(preset.case_mode.as_deref().unwrap_or_default())
                        .unwrap_or(Some(CaseMode::Upper));
            }
            // "replace", unset and unknown mean replacement.
            _ => {}
        }
    }
}

/// Gets the current text of an edit control.
fn edit_text(window: HWND, ctrl_id: i32) -> String {
    unsafe {
        let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
            return String::new();
        };
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

/// Replaces the display text of a control.
fn set_control_text(window: HWND, ctrl_id: i32, text: &str) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

/// Converts the text of a numeric input field to a value. An empty field gives `default`, and a
/// value above `max` is rounded to `max`.
///
/// A field becoming empty or growing too many digits mid-input happens every day, so it is not an
/// error and a value is always returned (so that the preview does not stop and no dialog appears
/// midway).
fn parse_bounded(text: &str, default: u64, max: u64) -> u64 {
    let t = text.trim();
    if t.is_empty() {
        return default;
    }
    match t.parse::<u64>() {
        Ok(v) => v.min(max),
        // If all digits, the input exceeded `u64`, so go to the upper limit. Otherwise it is
        // unexpected, so use the default.
        Err(_) if t.chars().all(|c| c.is_ascii_digit()) => max,
        Err(_) => default,
    }
}

/// Reads a numeric input field and turns it into a value.
fn edit_number(window: HWND, ctrl_id: i32, default: u64, max: u64) -> u64 {
    parse_bounded(&edit_text(window, ctrl_id), default, max)
}

/// Whether a check box/radio button is selected. By the time the notification of an auto check
/// box arrives, the state has already been flipped, so the control's real state is read instead
/// of flipping an internal flag (the result does not drift even if the notification is
/// duplicated).
fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        GetDlgItem(Some(window), ctrl_id)
            .map(|c| SendMessageW(c, BM_GETCHECK, None, None).0 as usize == BST_CHECKED)
            .unwrap_or(false)
    }
}

/// Sets the check state of a button (radio/check).
fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
    unsafe {
        if let Ok(c) = GetDlgItem(Some(window), ctrl_id) {
            SendMessageW(
                c,
                BM_SETCHECK,
                Some(WPARAM(if checked { BST_CHECKED } else { 0 })),
                None,
            );
        }
    }
}

/// Selects only one of a radio group.
///
/// **`BM_SETCHECK` is not exclusive** — an auto radio button clears the others only for the
/// user's click, so it is sent explicitly to every member of the group. On a route that "switches
/// the whole operation", such as a preset call, neglecting this leaves the previous selection in
/// place and two radio buttons stay lit.
fn select_radio(window: HWND, ids: &[i32], selected: i32) {
    for &ctrl_id in ids {
        set_checked(window, ctrl_id, ctrl_id == selected);
    }
}

/// Rebuilds the candidates of the preset combo.
///
/// **`CB_RESETCONTENT` empties the edit field as well as the list.** The caller must always write
/// the name back (`CB_SETCURSEL` or [`set_control_text`]) — unless this is made a contract, the
/// name would first disappear at the point where a call that "rebuilds only the candidates in the
/// middle of typing" is added.
///
/// The order of the candidates is exactly the order of `presets`, which makes it possible to
/// index `presets` directly with the index returned by [`preset_combo_selection`]. If an entry
/// with an empty name got in, this 1:1 correspondence would break (the moment one entry is
/// skipped, a different preset gets called), but only entries that went through
/// [`sanitize_presets`] and [`upsert_preset`] get in, so no skipping branch is placed and it is
/// bound with `debug_assert!`.
fn fill_preset_combo(window: HWND, presets: &[BatchRenamePresetConfig]) {
    unsafe {
        let Ok(combo) = GetDlgItem(Some(window), ID_PRESET_COMBO) else {
            return;
        };
        SendMessageW(combo, CB_RESETCONTENT, None, None);
        for preset in presets {
            debug_assert!(
                preset.name.as_deref().is_some_and(|n| !n.is_empty()),
                "a preset without a name is in the list (sanitize_presets was not applied)"
            );
            let name = preset.name.as_deref().unwrap_or_default();
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            SendMessageW(
                combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
}

/// The position of the candidate selected in the preset combo. Unselected (`CB_ERR`) is `None`.
fn preset_combo_selection(window: HWND) -> Option<usize> {
    unsafe {
        let combo = GetDlgItem(Some(window), ID_PRESET_COMBO).ok()?;
        let sel = SendMessageW(combo, CB_GETCURSEL, None, None).0;
        (sel >= 0).then_some(sel as usize)
    }
}

/// Realigns the candidate selection of the preset combo by name match. If there is no match, the
/// selection is cleared.
fn set_preset_combo_selection(window: HWND, index: Option<usize>) {
    unsafe {
        if let Ok(combo) = GetDlgItem(Some(window), ID_PRESET_COMBO) {
            // Passing `usize::MAX` (= the unsigned representation of `-1`) to `CB_SETCURSEL`
            // clears the selection.
            let wparam = index.unwrap_or(usize::MAX);
            SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(wparam)), Some(LPARAM(0)));
        }
    }
}

/// Whether the control with the given ID **or one of its descendants** has the keyboard focus.
///
/// **A COMBOBOX cannot be judged with `GetFocus() == GetDlgItem(window, ctrl_id)`.**
/// A `CBS_DROPDOWN` combo hands `WM_SETFOCUS` to the inner EDIT (a child window the combo creates
/// itself), so `GetFocus()` never returns the combo's own HWND. The first implementation, written
/// with an equality, **was never true** on a real machine, and pressing Enter in the name field
/// executed the batch rename right away (measured: `GetFocus()` returns `cls=Edit` / child id
/// 1001 of the combo). The judgment walks up the parents.
fn is_focus_within(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
            return false;
        };
        let mut cur = GetFocus();
        while !cur.0.is_null() {
            if cur == ctrl {
                return true;
            }
            // Once the top level is reached, `GetParent` fails (i.e. the walk ends here).
            cur = GetParent(cur).unwrap_or_default();
        }
        false
    }
}

/// Switches the control with the given ID between enabled and disabled.
fn enable_control(window: HWND, ctrl_id: i32, enabled: bool) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
            let _ = EnableWindow(ctrl, enabled);
        }
    }
}

/// Whether a dependent padding control ([`PAD_STAGE_IDS`]) is usable now (#1386).
///
/// While the stage is disabled, none of them is usable. Even when enabled, the fixed digits field
/// is not used while Auto is on, and the n field is not used while the target is not "Nth" (the
/// rule since #937).
fn pad_control_enabled(inputs: &RuleInputs, ctrl_id: i32) -> bool {
    match ctrl_id {
        ID_PAD_WIDTH_EDIT => inputs.pad_enabled && !inputs.pad_auto,
        ID_PAD_NTH_EDIT => inputs.pad_enabled && matches!(inputs.pad_target, NumberTarget::Nth(_)),
        _ => inputs.pad_enabled,
    }
}

/// The text of the "Include file extension" check box (#937 / #1386).
///
/// If the name template uses neither the original name nor the extension (only `{counter}`,
/// etc.), the original name is discarded and rebuilt, so **the extension disappears**. The
/// generated name is valid and not caught by conflict detection, which makes it a route that
/// loses the extensions in bulk, so only in that case the text becomes "Replace file extension
/// too" to make the intent explicit. An empty template, the default (`{name}`) and a template
/// that cannot be parsed keep the original name (or are unknown), so they get the normal text.
fn ext_check_label(inputs: &RuleInputs) -> String {
    let drops_name = !inputs.template.is_empty()
        && inputs.template != DEFAULT_NAME_TEMPLATE
        && RenameTemplate::parse(&inputs.template).is_ok_and(|t| !t.refers_to_original());
    if drops_name {
        crate::fl!("batch-rename-replace-extension")
    } else {
        crate::fl!("batch-rename-include-extension")
    }
}

/// The field the insert button puts the token into. **A button puts it into the field of its own
/// row** (the name field for the name row, the replacement field for the replacement row).
fn meta_button_target(button_id: i32) -> Option<i32> {
    match button_id {
        ID_NAME_META_BUTTON => Some(ID_NAME_EDIT),
        ID_REPLACE_META_BUTTON => Some(ID_REPLACE_EDIT),
        _ => None,
    }
}

/// Builds the token lookup for item `index` from `{parent}` / `{grandparent}` and the scan
/// results. The same one is used for [`build_plan`] and [`ComposedRule::build`] (the auto padding
/// looks up the intermediate names).
fn lookup_at<'a>(
    names: &'a [(Option<String>, Option<String>)],
    scan: &'a ScanState,
    needs_times: bool,
    index: usize,
) -> TokenLookup<'a> {
    TokenLookup {
        names: names
            .get(index)
            .map(|(parent, grandparent)| PathNames {
                parent: parent.as_deref(),
                grandparent: grandparent.as_deref(),
            })
            .unwrap_or_default(),
        scanned: scan_lookup(scan, index, needs_times),
        item: None,
    }
}

/// The control ID of the radio button for the case conversion choice (#938 / #1386).
fn case_mode_ctrl_id(mode: Option<CaseMode>) -> i32 {
    match mode {
        None => ID_CASE_MODE_NONE,
        Some(CaseMode::Upper) => ID_CASE_MODE_UPPER,
        Some(CaseMode::Lower) => ID_CASE_MODE_LOWER,
        Some(CaseMode::Title) => ID_CASE_MODE_TITLE,
    }
}

/// The control ID of the radio button for the search mode.
fn mode_ctrl_id(mode: SearchMode) -> i32 {
    match mode {
        SearchMode::Fixed => ID_MODE_FIXED,
        SearchMode::Wildcard => ID_MODE_WILDCARD,
        SearchMode::Regex => ID_MODE_REGEX,
    }
}

/// The control ID of the radio button for the padding target.
fn pad_target_ctrl_id(target: NumberTarget) -> i32 {
    match target {
        NumberTarget::All => ID_PAD_TARGET_ALL,
        NumberTarget::First => ID_PAD_TARGET_FIRST,
        NumberTarget::Last => ID_PAD_TARGET_LAST,
        NumberTarget::Nth(_) => ID_PAD_TARGET_NTH,
    }
}

/// The value to put in the "Nth" field. If the target is `Nth`, that n; otherwise the default.
fn pad_nth_value(target: NumberTarget) -> u64 {
    match target {
        NumberTarget::Nth(n) => n as u64,
        _ => DEFAULT_NTH,
    }
}

/// Reads the selected kind of conversion from the real state of the radio buttons. If none is
/// set, it is "Unchanged" (#1386).
fn read_case_mode(window: HWND) -> Option<CaseMode> {
    [CaseMode::Upper, CaseMode::Lower, CaseMode::Title]
        .into_iter()
        .find(|&m| is_checked(window, case_mode_ctrl_id(Some(m))))
}

/// Reads the selected search mode from the real state of the radio buttons. If none is set, it is
/// the default, plain text.
fn read_mode(window: HWND) -> SearchMode {
    [SearchMode::Wildcard, SearchMode::Regex]
        .into_iter()
        .find(|&m| is_checked(window, mode_ctrl_id(m)))
        .unwrap_or(SearchMode::Fixed)
}

/// Reads the padding target radio buttons (plus the value of "Nth").
fn read_pad_target(window: HWND) -> NumberTarget {
    if is_checked(window, ID_PAD_TARGET_FIRST) {
        NumberTarget::First
    } else if is_checked(window, ID_PAD_TARGET_LAST) {
        NumberTarget::Last
    } else if is_checked(window, ID_PAD_TARGET_NTH) {
        NumberTarget::Nth(edit_number(window, ID_PAD_NTH_EDIT, DEFAULT_NTH, MAX_NTH) as usize)
    } else {
        NumberTarget::All
    }
}

/// What is known about one parent folder of the targets.
struct ParentSnapshot {
    /// The name rule of this folder (#3386). A selection can span folders, and a case-sensitive
    /// attribute belongs to a single folder, so it is held per parent.
    case: NameEquivalence,
    /// The set of existing paths ([`existing_key`], normalized by `case`). `None` when the
    /// enumeration failed.
    existing: Option<HashSet<String>>,
    /// The identity key of this folder (#3394), compared by [`build_plan`] instead of the folded
    /// path. Spellings that differ only in case and whose file identities are all known share a
    /// key exactly when the identities are equal; otherwise it is the path under `case`, as before.
    folder_key: String,
}

/// The state of the parent folders of the targets, used to judge conflicts with existing files.
///
/// [`collect_existing`] builds it. Only for a parent that could not be enumerated does
/// [`exists`](Self::exists) query `fs.exists` one item at a time.
struct ExistingSnapshot(HashMap<PathBuf, ParentSnapshot>);

impl ExistingSnapshot {
    fn parent_of(&self, path: &Path) -> Option<&ParentSnapshot> {
        path.parent().and_then(|parent| self.0.get(parent))
    }

    /// The name rule of the folder that holds `path`. The conflict judgment of [`build_plan`] must
    /// normalize with the same rule as the set below, so both take it from here.
    fn rule_at(&self, fs: &dyn FileSystem, path: &Path) -> NameEquivalence {
        self.parent_of(path)
            .map_or_else(|| fs.name_equivalence(), |parent| parent.case)
    }

    /// Whether `path` exists. A path whose parent is not in the snapshot (including a path with no
    /// parent) cannot be in the set, so it falls to `fs.exists`.
    fn exists(&self, fs: &dyn FileSystem, path: &Path) -> bool {
        match (path.parent(), self.parent_of(path)) {
            (
                Some(dir),
                Some(ParentSnapshot {
                    case,
                    existing: Some(set),
                    ..
                }),
            ) => set.contains(&existing_key(*case, dir, path, &boundary_name(path))),
            _ => fs.exists(path),
        }
    }
}

/// The key of an existing item of the folder `dir`, for the set of [`ParentSnapshot`]. `name` is the
/// name the user sees.
///
/// In an `https://` path the last segment is percent-encoded, and folding the case of the encoded text
/// would not fold `É` and `é`, so the name takes its place (#3483). The listing gives the name itself:
/// a shared link can list its items under a path that the service made up.
fn existing_key(case: NameEquivalence, dir: &Path, path: &Path, name: &str) -> String {
    if has_encoded_name(path) {
        format!("{}/{}", case.key(dir), case.name_key(name))
    } else {
        case.key(path)
    }
}

/// [`FolderRules`] over a snapshot. A parent that is not in the snapshot falls to the rule of the
/// whole file system and to its folded path.
struct SnapshotRules<'a> {
    snapshot: &'a ExistingSnapshot,
    fs: &'a dyn FileSystem,
}

impl FolderRules for SnapshotRules<'_> {
    fn rule_at(&self, path: &Path) -> NameEquivalence {
        self.snapshot.rule_at(self.fs, path)
    }

    fn folder_key(&self, parent: &Path) -> String {
        self.snapshot.0.get(parent).map_or_else(
            || self.fs.name_equivalence().key(parent),
            |p| p.folder_key.clone(),
        )
    }
}

/// Enumerates the parent folders of the targets **once each**, and builds the set of existing
/// paths per parent (normalized by the name rule of that folder, [`FileSystem::name_equivalence_in`]).
///
/// The parents are the deduplicated set of the `parent()` of `items`. A parent whose enumeration
/// failed has no set, and the caller falls to sequential `fs.exists` queries for that parent only
/// ([`ExistingSnapshot::exists`]).
///
/// Parents whose paths differ only in case are told apart by [`FileSystem::file_identity`]
/// (#3394). In a case-sensitive folder `DIR` and `dir` can be different folders whose listings are
/// identical, so the listing cannot tell them apart; the identity is the only way. When every
/// spelling of such a group has an identity, equal identities share one folder key and different
/// ones get different keys, whatever the rule of each folder. When any identity is `None`, the
/// group keeps the key of the earlier behavior, the path under the rule of each folder: `None`
/// does not mean "different", so the identity neither joins nor splits anything then. An ordinary
/// folder stays folded (the safe side); a case-sensitive one stays compared as spelled, as before.
///
/// `file_identity` opens a handle, and its contract says not to call it on the UI thread, where
/// this runs. So it is asked only for a group of two or more spellings (the usual case costs no
/// extra I/O), only for a folder whose enumeration just succeeded on this thread, and never for a
/// folder that is on the network or that a link leads there (`query::stays_on_local_volumes`,
/// which reads only the links on the local volumes, as the case-sensitivity query does), where a
/// share that drops after the enumeration would block the UI for tens of seconds (#1198). The
/// cheap enumeration test comes first, so a folder of another file system (not a local path) is
/// usually not looked at. Such a folder counts as
/// one without an identity: its group keeps the earlier key, so a share keeps the earlier, safe
/// false duplicate rather than a new wait.
///
/// The identity key is the group key and the index joined by a NUL, which no path key contains, so
/// it never equals the key of a folder that keeps its path (a folder named `dir#0` next to the
/// group of `DIR` and `dir`).
///
/// It used to enumerate only when "all items are under the same folder", and otherwise fell back
/// to `fs.exists` for every item. The premise was "the targets of this UI are the selected files
/// in the current folder, so they are usually the same folder", but through the entry points from
/// search results (`search://`) and the cross-FS aggregated listing (`tag://{id}`, #2114) the
/// rows are almost always in different folders, and it always fell to sequential queries. If rows
/// of a NAS (`Path::exists()` blocks for tens of seconds on SMB, #881) or a connection file
/// system are mixed in, the UI stalls at every character typed (#2130).
///
/// The set is a snapshot from the time the dialog was opened, and does not follow files being
/// added or removed externally while it is displayed. The conflict display of the preview can
/// drift from the real state, but the `rename` at execution time fails and goes on the ordinary
/// error route, so the result is never irreversible.
///
/// When the rule is [`NameEquivalence::Exact`], the set is looked up by **an exact match of the
/// real spelling the server returned** (#970). So even against a case-insensitive real entity (a
/// WebDAV/FTP server hosted on Windows, etc.), if only `readme.txt` was enumerated, a rename to
/// `README.TXT` is not a conflict and can be executed as before. A false detection when the
/// declaration and the real entity diverge arises only on the fallback side that falls to
/// [`fs.exists`](FileSystem::exists), and that side follows the server's own interpretation of
/// case.
///
/// Trade-off (a record of the judgment): the "number of selected items × `exists`" at every input
/// is moved to a single "full enumeration per parent folder" at open time. The cost at open time
/// is proportional to the number of parents, and when a few items are selected in a huge folder
/// that single enumeration becomes heavier instead, but everything is handled uniformly by full
/// enumeration for two reasons: (1) in the ordinary listing, that folder has just been
/// enumerated equivalently for the list display, and (2) the heavy side is a one-time cost at
/// open time and does not ride on the input operation. The idea of switching the route by the
/// number of items is not adopted because it adds branches for a small gain.
fn collect_existing(fs: &Arc<dyn FileSystem>, items: &[(PathBuf, String)]) -> ExistingSnapshot {
    collect_existing_with(fs, items, &|dir: &Path| {
        !crate::infrastructure::local_filesystem::query::stays_on_local_volumes(dir)
    })
}

/// [`collect_existing`] with the network test (on the network, or led there by a link) injected:
/// the tests have no network folder.
fn collect_existing_with(
    fs: &Arc<dyn FileSystem>,
    items: &[(PathBuf, String)],
    is_network: &dyn Fn(&Path) -> bool,
) -> ExistingSnapshot {
    let parents: HashSet<PathBuf> = items
        .iter()
        .filter_map(|(p, _)| p.parent().map(Path::to_path_buf))
        .collect();
    let mut map: HashMap<PathBuf, ParentSnapshot> = parents
        .into_iter()
        .map(|parent| {
            let entries = crate::domain::file_system::collect_directory(fs.as_ref(), &parent).ok();
            let names: Vec<&str> = entries.iter().flatten().map(|i| i.name.as_str()).collect();
            let case = fs.name_equivalence_in(&parent, &names);
            let existing = entries.map(|items| {
                items
                    .iter()
                    .map(|item| existing_key(case, &parent, &item.path, &item.name))
                    .collect()
            });
            let folder_key = case.key(&parent);
            (
                parent,
                ParentSnapshot {
                    case,
                    existing,
                    folder_key,
                },
            )
        })
        .collect();

    // Group the spellings that differ only in case, and split them by file identity.
    let mut groups: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for parent in map.keys() {
        groups
            .entry(NameEquivalence::IgnoreCase.key(parent))
            .or_default()
            .push(parent.clone());
    }
    for (group_key, mut spellings) in groups {
        if spellings.len() < 2 {
            continue;
        }
        spellings.sort();
        let askable = |parent: &PathBuf| {
            map.get(parent).is_some_and(|p| p.existing.is_some()) && !is_network(parent)
        };
        if !spellings.iter().all(askable) {
            continue;
        }
        let identities: Option<Vec<_>> = spellings.iter().map(|p| fs.file_identity(p)).collect();
        let Some(identities) = identities else {
            continue;
        };
        let mut distinct = Vec::new();
        for (parent, identity) in spellings.iter().zip(identities) {
            let n = distinct
                .iter()
                .position(|d| *d == identity)
                .unwrap_or_else(|| {
                    distinct.push(identity);
                    distinct.len() - 1
                });
            if let Some(snapshot) = map.get_mut(parent) {
                snapshot.folder_key = format!("{group_key}\0{n}");
            }
        }
    }
    ExistingSnapshot(map)
}

/// Whether the plan may be executed. Execution is allowed only when there is at least one item to
/// change and no conflict.
///
/// This is the enabling condition of the execute button, so that a state where only some items
/// are renamed after executing with conflicts cannot be created (the acceptance criterion of
/// #935).
fn plan_can_execute(plan: &RenamePlan) -> bool {
    plan.has_applicable() && !plan.has_conflicts() && !plan.has_pending()
}

/// The enabling condition of the execute button. In addition to [`plan_can_execute`], execution
/// is not allowed while the search pattern itself is invalid (#936). The plan is emptied when the
/// pattern is invalid, so this is effectively a duplicated judgment, but it keeps the condition
/// "do not execute with an invalid pattern" directly readable from the state.
fn can_execute_state(pattern_error: Option<&RuleError>, plan: &RenamePlan) -> bool {
    pattern_error.is_none() && plan_can_execute(plan)
}

/// Turns the status of one plan item into a display string.
fn status_text(status: &EntryStatus) -> String {
    match status {
        EntryStatus::Ok => crate::fl!("batch-rename-status-ok"),
        EntryStatus::Unchanged => crate::fl!("batch-rename-status-unchanged"),
        EntryStatus::Conflict(ConflictKind::DuplicateInBatch) => {
            crate::fl!("batch-rename-status-duplicate")
        }
        EntryStatus::Conflict(ConflictKind::ExistsOnDisk) => {
            crate::fl!("batch-rename-status-exists")
        }
        EntryStatus::Conflict(ConflictKind::Invalid) => crate::fl!("batch-rename-status-invalid"),
        EntryStatus::Pending => crate::fl!("batch-rename-status-pending"),
        EntryStatus::MissingValue => crate::fl!("batch-rename-status-missing"),
    }
}

/// The count summary. While loading (not executable), it does not show counts and says it is
/// loading. If there is even one skipped item (no value), it is added to the breakdown;
/// otherwise the existing text is kept.
fn plan_summary(plan: &RenamePlan) -> String {
    if plan.has_pending() {
        return crate::fl!("batch-rename-summary-loading");
    }
    let changed = plan.applicable().count();
    let conflicts = plan
        .entries
        .iter()
        .filter(|e| matches!(e.status, EntryStatus::Conflict(_)))
        .count();
    let skipped = plan.skipped_count();
    if skipped > 0 {
        crate::fl!(
            "batch-rename-summary-with-skipped",
            changed = changed,
            skipped = skipped,
            conflicts = conflicts
        )
    } else {
        crate::fl!(
            "batch-rename-summary",
            changed = changed,
            conflicts = conflicts
        )
    }
}

// ---- Background reading of metadata and dates (#2573 / #1370) ----
//
// `JobManager` is owned by the state and cannot be borrowed during a modal loop, so the dialog
// reads on a worker thread of its own. Reading starts only once, the first time the rule comes
// to use a token that needs reading (metadata, dates) (no I/O unless one is used), and the result
// read once is kept even if the token is deleted. `{parent}` / `{grandparent}` are built from
// the path, so they do not trigger reading ([`item_folder_names`]).

/// The message that tells the dialog that reading has finished. The `WM_APP` band is a namespace
/// per window, and this dialog's class uses no other. No payload is carried (an LPARAM pointer
/// leaks if the message is discarded); the result is placed in [`ScanSlot`] and the receiving
/// side takes it out.
const WM_APP_METADATA_SCANNED: u32 = WM_APP + 1;

/// The read results. Holds `(the source path of the item read, the value read)` in item order.
type ScanResults = Vec<(PathBuf, ItemFacts)>;

/// The hand-over slot from the worker to the dialog.
type ScanSlot = Arc<Mutex<Option<ScanResults>>>;

/// The progress of reading metadata and dates. `times` is whether this round also reads (has
/// read) the FS dates.
enum ScanState {
    /// Reading has not started yet (the rule does not use a token that needs reading).
    NotStarted,
    /// The worker is reading.
    Running { times: bool },
    /// Reading has finished. In the same order as `items`; a field with no value and an item that
    /// could not be read are `None`.
    Done { facts: Vec<ItemFacts>, times: bool },
}

/// If reading is to start, returns whether this round also reads the dates (`None` if it does not
/// start).
///
/// It starts when the rule uses a token that needs reading and has not started yet. The dates are
/// read only for a rule that uses them — `fs.get_item` of the cloud and connection file systems
/// makes a round trip per item, so a metadata token alone must not make the user wait for the
/// number of items. Only when a date token is added after reading finished without the dates, it
/// reads once more including the dates. Otherwise (even if the token is deleted) it does not
/// start again.
fn scan_to_start(needs_scan: bool, needs_times: bool, state: &ScanState) -> Option<bool> {
    match state {
        ScanState::NotStarted if needs_scan => Some(needs_times),
        ScanState::Done { times: false, .. } if needs_times => Some(true),
        _ => None,
    }
}

/// The lookup of the read result for item `index`. Until reading finishes it is `Pending` (it
/// stops execution). A result that did not read the dates although the rule needs them is also
/// `Pending` (it waits for the re-read; if it were settled as no value, every item would look
/// skipped during that time).
fn scan_lookup(state: &ScanState, index: usize, needs_times: bool) -> Scanned<'_> {
    match state {
        ScanState::Done { facts, times } if *times || !needs_times => {
            Scanned::Ready(facts.get(index))
        }
        ScanState::NotStarted | ScanState::Running { .. } | ScanState::Done { .. } => {
            Scanned::Pending
        }
    }
}

/// The values of `{parent}` / `{grandparent}` (#1370). Only an item with a Windows absolute path
/// (drive, UNC) builds them from the path, and the others (the URL form of the cloud and
/// connection file systems) get no value — because there are forms whose path parent does not
/// stand for a folder, such as `gdrive://{id}` of Google Drive.
fn item_folder_names(path: &Path) -> (Option<String>, Option<String>) {
    if path.is_absolute() {
        folder_names(path)
    } else {
        (None, None)
    }
}

/// Reads the metadata of all items and (if `fs` is given) the dates, one item at a time. It looks
/// at `cancel` for every item, and if it is set, stops and returns nothing.
///
/// The dates (#1370) are read with `fs.get_item`. They are the values of the same FS as the
/// listing, so even for the cloud and connection file systems they are the same dates as the
/// listing columns. If it cannot be read, the date of that item has no value.
///
/// A folder is passed with the kind `Directory` and not read by the resolver (the metadata has no
/// value; it does have dates). If `resolver` is `None`, the metadata has no value for all items.
fn scan_items(
    items: &[(PathBuf, String)],
    resolver: Option<&dyn RoleResolver>,
    fs: Option<&dyn FileSystem>,
    cancel: &AtomicBool,
) -> Option<ScanResults> {
    let mut results = Vec::with_capacity(items.len());
    for (index, (path, name)) in items.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let stat = fs.and_then(|fs| fs.get_item(path).ok());
        let is_virtual = resolves_as_virtual(path);
        // For a folder the resolver returns "no value" without reading (decided by `file_type`).
        // The kind is not in `items`, so use the item read from the FS if there is one; if not,
        // only a real path is queried here (on the worker). A virtual path is not touched.
        let is_dir = match &stat {
            Some(item) => item.is_dir(),
            None => !is_virtual && std::fs::metadata(path).is_ok_and(|m| m.is_dir()),
        };
        let file_type = if is_dir {
            FileType::Directory
        } else {
            FileType::File
        };
        let metadata = resolver.and_then(|resolver| {
            let item = RoleItem {
                index,
                path: path.clone(),
                file_type,
                name: name.clone(),
                is_virtual,
                thumb_size: 0,
                entry_fs: None,
                remote_icon_mime: None,
            };
            match resolver.resolve(&item, RoleKind::Metadata) {
                Ok(RoleValue::Metadata(m)) => m,
                _ => None,
            }
        });
        let facts = ItemFacts {
            metadata,
            created: stat.as_ref().and_then(|i| i.created),
            modified: stat.as_ref().and_then(|i| i.last_modified),
        };
        results.push((path.clone(), facts));
    }
    Some(results)
}

/// Aligns the read results to the order of `items`. **Only an item whose source path matches**
/// takes the value — so that a mismatched result (such as a stale result after the set of items
/// changed) is not used as the value of another item. An item that does not match is treated as
/// no value, and no re-scan is done.
fn align_scan_results(items: &[(PathBuf, String)], results: ScanResults) -> Vec<ItemFacts> {
    items
        .iter()
        .enumerate()
        .map(|(i, (path, _))| match results.get(i) {
            Some((source, facts)) if source == path => facts.clone(),
            _ => ItemFacts::default(),
        })
        .collect()
}

/// Takes the result out of the hand-over slot (`None` if there is none). Even if the worker
/// panicked and the lock is poisoned, the contents are not broken (it only takes them out), so it
/// proceeds.
fn take_scan_result(slot: &ScanSlot) -> Option<ScanResults> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

/// When the dialog closes (the state is dropped), tells the running worker to cancel.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Starts the metadata reading worker. When done, it places the result in `slot` and posts
/// [`WM_APP_METADATA_SCANNED`] to the dialog. If canceled, it places nothing and sends nothing.
///
/// The window handle is carried as `isize`. The only operation done from another thread here is
/// `PostMessageW`, which is thread-safe (it merely fails if the window no longer exists).
fn spawn_scan(
    items: Vec<(PathBuf, String)>,
    resolver: Option<Arc<dyn RoleResolver>>,
    fs: Option<Arc<dyn FileSystem>>,
    cancel: Arc<AtomicBool>,
    slot: ScanSlot,
    window: isize,
) {
    std::thread::spawn(move || {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        // If the hand-over slot is not filled because of a panic caused by a property handler, the
        // dialog stays at "Loading..." and cannot execute. On a panic, deliver all items as no
        // value (that group of items is skipped).
        let scanned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scan_items(&items, resolver.as_deref(), fs.as_deref(), &cancel)
        }))
        .unwrap_or_else(|_| {
            log::warn!("Batch rename: panic while reading metadata; all items treated as no value");
            Some(
                items
                    .iter()
                    .map(|(path, _)| (path.clone(), ItemFacts::default()))
                    .collect(),
            )
        });
        let Some(results) = scanned else {
            return;
        };
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        *slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(results);
        // SAFETY: post only. `window` is the handle of the calling dialog, and the call merely
        // fails after it is closed.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(window as *mut _)),
                WM_APP_METADATA_SCANNED,
                WPARAM(0),
                LPARAM(0),
            )
        };
    });
}

// ---- Insert menu of metadata tokens (#2573) ----

/// The origin of the item IDs of the insert menu (local to the dialog; a space separate from the
/// control IDs). `TrackPopupMenu` returns 0 when nothing was chosen, so it is 1 or more.
const ID_TOKEN_MENU_FIRST: i32 = 1000;

/// The items of the insert menu: `(display name, the token string to insert)`. The display puts
/// the real token alongside, like "Title  {title}" (aligned to the right by a tab).
fn token_menu() -> [(String, &'static str); 19] {
    [
        // The item itself (#1386).
        (crate::fl!("batch-rename-token-name"), "{name}"),
        (crate::fl!("batch-rename-token-name-part"), "{name:1..8}"),
        (crate::fl!("batch-rename-token-ext"), "{ext}"),
        (crate::fl!("batch-rename-token-counter"), "{counter}"),
        (crate::fl!("batch-rename-token-counter-hex"), "{counter:x}"),
        (crate::fl!("batch-rename-token-taken"), "{taken}"),
        (
            crate::fl!("batch-rename-token-taken-ymdhm"),
            "{taken:%Y-%m-%d_%H%M}",
        ),
        (crate::fl!("batch-rename-token-width"), "{width}"),
        (crate::fl!("batch-rename-token-height"), "{height}"),
        (crate::fl!("batch-rename-token-title"), "{title}"),
        (crate::fl!("batch-rename-token-artist"), "{artist}"),
        (crate::fl!("batch-rename-token-album"), "{album}"),
        (crate::fl!("batch-rename-token-pages"), "{pages}"),
        // The file's dates and location (#1370).
        (crate::fl!("batch-rename-token-created"), "{created}"),
        (
            crate::fl!("batch-rename-token-created-ymd"),
            "{created:%Y-%m-%d}",
        ),
        (crate::fl!("batch-rename-token-modified"), "{modified}"),
        (
            crate::fl!("batch-rename-token-modified-ymd"),
            "{modified:%Y-%m-%d}",
        ),
        (crate::fl!("batch-rename-token-parent"), "{parent}"),
        (
            crate::fl!("batch-rename-token-grandparent"),
            "{grandparent}",
        ),
    ]
}

/// Shows the token list right below the insert button and returns the token string chosen.
fn pick_token(window: HWND, button_id: i32) -> Option<&'static str> {
    let menu_items = token_menu();
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (i, (label, token)) in menu_items.iter().enumerate() {
            let text = format!("{label}\t{token}");
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                (ID_TOKEN_MENU_FIRST as usize) + i,
                windows::core::PCWSTR(wide.as_ptr()),
            );
        }
        let mut rect = RECT::default();
        if let Ok(button) = GetDlgItem(Some(window), button_id) {
            let _ = GetWindowRect(button, &mut rect);
        }
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
            rect.left,
            rect.bottom,
            None,
            window,
            None,
        );
        let _ = DestroyMenu(menu);
        let index = usize::try_from(chosen.0 - ID_TOKEN_MENU_FIRST).ok()?;
        menu_items.get(index).map(|(_, token)| *token)
    }
}

/// Inserts `text` at the caret position of the field (replacing the selection if there is one),
/// and returns the focus to that field. It is `EM_REPLACESEL` (WPARAM = TRUE), so Ctrl+Z undoes
/// it.
fn insert_into_edit(window: HWND, edit_id: i32, text: &str) {
    unsafe {
        let Ok(edit) = GetDlgItem(Some(window), edit_id) else {
            return;
        };
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        SendMessageW(
            edit,
            EM_REPLACESEL,
            Some(WPARAM(1)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
        let _ = SetFocus(Some(edit));
    }
}

struct DialogState {
    /// The `(path, display name)` of the rename targets. Keeps the caller's selection order (=
    /// the sort order of the list). The numbering order of the counter follows this order.
    items: Vec<(PathBuf, String)>,
    /// The `(parent folder name, the folder name above it)` of each item (`{parent}` /
    /// `{grandparent}`, #1370). In the same order as `items`, built from the paths only once when
    /// the dialog is opened.
    folder_names: Vec<(Option<String>, Option<String>)>,
    /// The text most recently put on the extension check box ([`ext_check_label`]). A note so
    /// that it is replaced only when it changes (so `SetWindowText` is not sprayed at every
    /// character typed).
    shown_ext_label: String,
    /// The FS used to judge conflicts with existing files. Used for the fallback (querying
    /// `exists` one item at a time) under parents that are not in [`existing`](Self::existing).
    fs: Arc<dyn FileSystem>,
    /// The name rule and the set of existing paths of each parent folder of the targets.
    ///
    /// A cache so that the judgment of conflicts with existing files is covered by **one
    /// enumeration per parent at the time the dialog was opened**. If `fs.exists` for the number
    /// of selected items were hit on the UI thread at every character typed, input would freeze
    /// with a large selection or on a network FS (`sftp://` / `ftp://` / cloud), so it is read in
    /// advance. Only under a parent that could not be enumerated does it fall to `fs.exists`, as
    /// before.
    existing: ExistingSnapshot,
    /// The whole input of each stage. Re-read from the controls every time.
    inputs: RuleInputs,
    scope: ExtensionScope,
    /// The message for display when the pattern was invalid and the rule could not be built
    /// (#936). While `Some`, the plan is emptied, and the reason is shown in the summary field to
    /// suppress execution.
    pattern_error: Option<RuleError>,
    /// Whether the current rule uses a token that needs reading (metadata, dates) (the result of
    /// the latest [`recompute`](Self::recompute)).
    rule_needs_scan: bool,
    /// Whether the current rule uses a token for the FS dates (`{created}` / `{modified}`) (same
    /// as above).
    rule_needs_times: bool,
    /// The progress of reading metadata and dates (#2573 / #1370).
    scan: ScanState,
    /// The slot that receives the result from the worker.
    scan_slot: ScanSlot,
    /// Tells the worker to cancel when the dialog is dropped.
    scan_cancel: CancelOnDrop,
    /// The resolver the worker uses. If `None`, the metadata cannot be read (all items are treated
    /// as no value; the dates are read).
    metadata_resolver: Option<Arc<dyn RoleResolver>>,
    /// The most recently computed plan. It serves both as the preview display and as the return
    /// value on OK.
    plan: RenamePlan,
    /// The plan confirmed with OK. It stays `None` on cancel.
    result: Option<RenamePlan>,
    /// The list of named presets (#1452). Exactly the order of the drop-down, in the form after
    /// going through [`sanitize_presets`].
    presets: Vec<BatchRenamePresetConfig>,
    /// Whether the user changed [`presets`](Self::presets) (saved or deleted).
    ///
    /// **It is returned independently of the plan** — saving a preset and then canceling the
    /// rename is an ordinary flow, and the registration disappearing there would make saving
    /// pointless.
    presets_dirty: bool,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        // The end of a group is inserted by `ControlBuilder` by default (only the 2nd and later
        // radio buttons declare the continuation with `GroupMember::Radio`; #1697). Without the
        // end, the mutual exclusion of auto radio buttons extends to the following radio
        // buttons/check boxes (the trap of #936).
        let label = |text: &str, x: i32, y: i32, w: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(x, y + 4, w, 20)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };
        let edit_style =
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32);
        let number_style = WINDOW_STYLE(edit_style.0 | ES_NUMBER as u32);
        let edit = |text: &str,
                    slot: (i32, i32),
                    y: i32,
                    ctrl_id: i32,
                    style: WINDOW_STYLE|
         -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("EDIT"))
                .text(text)
                .style(style)
                .rect(FIELD_X + slot.0, y, slot.1, ROW_H)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };
        // The 2nd and later radio buttons of a group declare `GroupMember::Radio` (the Win32
        // convention that the arrow keys move within the group and Tab does not cross groups).
        //
        // Slots and radio buttons are paired with `zip`. With indexing, adding a radio button
        // without extending the slot table either panics out of range, or, in a row passed as a
        // slice (in the second padding row the 5th is for the "Nth" EDIT), silently eats the
        // neighboring slot. A length mismatch fails in debug builds.
        let radios =
            |y: i32, slots: &[(i32, i32)], entries: &[(i32, String)]| -> anyhow::Result<()> {
                debug_assert_eq!(
                    slots.len(),
                    entries.len(),
                    "the number of radio buttons does not match the number of slots"
                );
                for (i, ((ctrl_id, text), (dx, width))) in entries.iter().zip(slots).enumerate() {
                    let builder = ControlBuilder::new(window, dpi)
                        .class(w!("BUTTON"))
                        .text(text)
                        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
                        .rect(FIELD_X + dx, y + 2, *width, 20)
                        .id(*ctrl_id);
                    let builder = if i == 0 {
                        builder
                    } else {
                        builder.group_member(GroupMember::Radio)
                    };
                    builder.build()?;
                }
                Ok(())
            };
        let check = |text: &str, slot: (i32, i32), y: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WINDOW_STYLE(
                    WS_CHILD.0 | WS_VISIBLE.0 | BS_AUTOCHECKBOX as u32,
                ))
                .rect(FIELD_X + slot.0, y + 2, slot.1, 20)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };

        let meta_button =
            |text: &str, slot: (i32, i32), y: i32, ctrl_id: i32| -> anyhow::Result<()> {
                ControlBuilder::new(window, dpi)
                    .class(w!("BUTTON"))
                    .text(text)
                    .style(WS_CHILD | WS_VISIBLE)
                    .rect(FIELD_X + slot.0, y, slot.1, ROW_H)
                    .id(ctrl_id)
                    .build()?;
                Ok(())
            };

        // ---- Named presets (always shown; #1452) ----
        label(
            &crate::fl!("batch-rename-preset-label"),
            MARGIN_H,
            PRESET_Y,
            LABEL_W,
            ID_PRESET_LABEL,
        )?;
        // It is `CBS_DROPDOWN` (editable) because **the field to choose from and the field to name
        // are the same one**. Choosing a candidate calls it, and typing makes a new name. If a
        // separate input dialog were stacked, a modal would sit on top of a modal and "which state
        // was saved" would become invisible.
        //
        // The height of a COMBOBOX is interpreted as **the height when the drop-down is open**
        // (same as `file_operation_dialog`; the height while closed is decided by the font).
        ControlBuilder::new(window, dpi)
            .class(w!("COMBOBOX"))
            .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWN as u32))
            .rect(
                FIELD_X + PRESET_SLOTS[0].0,
                PRESET_Y,
                PRESET_SLOTS[0].1,
                PRESET_COMBO_DROP_H,
            )
            .id(ID_PRESET_COMBO)
            .build()?;
        let preset_button = |text: &str, slot: (i32, i32), ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(FIELD_X + slot.0, PRESET_Y, slot.1, ROW_H)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };
        preset_button(
            &crate::fl!("batch-rename-preset-save"),
            PRESET_SLOTS[1],
            ID_PRESET_SAVE,
        )?;
        preset_button(
            &crate::fl!("batch-rename-preset-delete"),
            PRESET_SLOTS[2],
            ID_PRESET_DELETE,
        )?;

        // ---- Name template (stage 1 of the composition, #1386) ----
        label(
            &crate::fl!("batch-rename-name-label"),
            MARGIN_H,
            NAME_Y,
            LABEL_W,
            ID_NAME_LABEL,
        )?;
        edit(
            &self.inputs.template,
            META_ROW_SLOTS[0],
            NAME_Y,
            ID_NAME_EDIT,
            edit_style,
        )?;
        // The name row gets a different access key (&N) from the (&M) of the replacement row.
        meta_button(
            &crate::fl!("batch-rename-insert-metadata-name"),
            META_ROW_SLOTS[1],
            NAME_Y,
            ID_NAME_META_BUTTON,
        )?;

        // ---- Replacement (stage 2) ----
        label(
            &crate::fl!("batch-rename-search-label"),
            MARGIN_H,
            SEARCH_Y,
            LABEL_W,
            ID_SEARCH_LABEL,
        )?;
        edit(
            &self.inputs.search,
            (0, FIELD_W),
            SEARCH_Y,
            ID_SEARCH_EDIT,
            edit_style,
        )?;
        label(
            &crate::fl!("batch-rename-replace-label"),
            MARGIN_H,
            REPLACE_Y,
            LABEL_W,
            ID_REPLACE_LABEL,
        )?;
        edit(
            &self.inputs.replace,
            META_ROW_SLOTS[0],
            REPLACE_Y,
            ID_REPLACE_EDIT,
            edit_style,
        )?;
        meta_button(
            &crate::fl!("batch-rename-insert-metadata"),
            META_ROW_SLOTS[1],
            REPLACE_Y,
            ID_REPLACE_META_BUTTON,
        )?;
        label(
            &crate::fl!("batch-rename-mode-label"),
            MARGIN_H,
            MODE_Y,
            LABEL_W,
            ID_MODE_LABEL,
        )?;
        radios(
            MODE_Y,
            &MODE_RADIOS,
            &[
                (ID_MODE_FIXED, crate::fl!("batch-rename-mode-fixed")),
                (ID_MODE_WILDCARD, crate::fl!("batch-rename-mode-wildcard")),
                (ID_MODE_REGEX, crate::fl!("batch-rename-mode-regex")),
            ],
        )?;

        // ---- Counter defaults (the omitted values of `{counter}`) ----
        label(
            &crate::fl!("batch-rename-counter-label"),
            MARGIN_H,
            COUNTER_Y,
            LABEL_W,
            ID_COUNTER_LABEL,
        )?;
        label(
            &crate::fl!("batch-rename-seq-start"),
            FIELD_X + COUNTER_SLOTS[0].0,
            COUNTER_Y,
            COUNTER_SLOTS[0].1,
            ID_SEQ_START_LABEL,
        )?;
        edit(
            &self.inputs.seq_start.to_string(),
            COUNTER_SLOTS[1],
            COUNTER_Y,
            ID_SEQ_START_EDIT,
            number_style,
        )?;
        label(
            &crate::fl!("batch-rename-seq-step"),
            FIELD_X + COUNTER_SLOTS[2].0,
            COUNTER_Y,
            COUNTER_SLOTS[2].1,
            ID_SEQ_STEP_LABEL,
        )?;
        edit(
            &self.inputs.seq_step.to_string(),
            COUNTER_SLOTS[3],
            COUNTER_Y,
            ID_SEQ_STEP_EDIT,
            number_style,
        )?;
        label(
            &crate::fl!("batch-rename-seq-width"),
            FIELD_X + COUNTER_SLOTS[4].0,
            COUNTER_Y,
            COUNTER_SLOTS[4].1,
            ID_SEQ_WIDTH_LABEL,
        )?;
        edit(
            &self.inputs.seq_width.to_string(),
            COUNTER_SLOTS[5],
            COUNTER_Y,
            ID_SEQ_WIDTH_EDIT,
            number_style,
        )?;

        // ---- Padding (stage 3) ----
        label(
            &crate::fl!("batch-rename-pad-label"),
            MARGIN_H,
            PAD_Y,
            LABEL_W,
            ID_PAD_LABEL,
        )?;
        check(
            &crate::fl!("batch-rename-pad-enable"),
            PAD_ROW1_SLOTS[0],
            PAD_Y,
            ID_PAD_ENABLE_CHECK,
        )?;
        check(
            &crate::fl!("batch-rename-pad-auto"),
            PAD_ROW1_SLOTS[1],
            PAD_Y,
            ID_PAD_AUTO_CHECK,
        )?;
        edit(
            &self.inputs.pad_width.to_string(),
            PAD_ROW1_SLOTS[2],
            PAD_Y,
            ID_PAD_WIDTH_EDIT,
            number_style,
        )?;

        label(
            &crate::fl!("batch-rename-pad-target"),
            MARGIN_H,
            PAD_TARGET_Y,
            LABEL_W,
            ID_PAD_TARGET_LABEL,
        )?;
        radios(
            PAD_TARGET_Y,
            &PAD_ROW2_SLOTS[..4],
            &[
                (ID_PAD_TARGET_ALL, crate::fl!("batch-rename-pad-target-all")),
                (
                    ID_PAD_TARGET_FIRST,
                    crate::fl!("batch-rename-pad-target-first"),
                ),
                (
                    ID_PAD_TARGET_LAST,
                    crate::fl!("batch-rename-pad-target-last"),
                ),
                (ID_PAD_TARGET_NTH, crate::fl!("batch-rename-pad-target-nth")),
            ],
        )?;
        edit(
            &pad_nth_value(self.inputs.pad_target).to_string(),
            PAD_ROW2_SLOTS[4],
            PAD_TARGET_Y,
            ID_PAD_NTH_EDIT,
            number_style,
        )?;

        // ---- Case conversion (stage 4, #938 / #1386) ----
        label(
            &crate::fl!("batch-rename-case-label"),
            MARGIN_H,
            CASE_Y,
            LABEL_W,
            ID_CASE_MODE_LABEL,
        )?;
        radios(
            CASE_Y,
            &CASE_MODE_RADIOS,
            &[
                (ID_CASE_MODE_NONE, crate::fl!("batch-rename-case-none")),
                (ID_CASE_MODE_UPPER, crate::fl!("batch-rename-case-upper")),
                (ID_CASE_MODE_LOWER, crate::fl!("batch-rename-case-lower")),
                (ID_CASE_MODE_TITLE, crate::fl!("batch-rename-case-title")),
            ],
        )?;

        // ---- Shared check boxes ----
        check(
            &crate::fl!("batch-rename-include-extension"),
            CHECK_COLUMNS[0],
            CHECK_Y,
            ID_EXT_CHECK,
        )?;
        check(
            &crate::fl!("batch-rename-ignore-case"),
            CHECK_COLUMNS[1],
            CHECK_Y,
            ID_CASE_CHECK,
        )?;

        let lv_style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT);
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(lv_style.0 | LVS_SHOWSELALWAYS))
            .rect(MARGIN_H, LIST_Y, LIST_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;

        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("batch-rename-col-old"),
                    crate::fl!("batch-rename-col-new"),
                    crate::fl!("batch-rename-col-status"),
                ];
                for (i, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        cx: s(LIST_COL_WIDTHS[i], dpi),
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    SendMessageW(
                        lv,
                        LVM_INSERTCOLUMNW,
                        Some(WPARAM(i)),
                        Some(LPARAM(&mut col as *mut _ as isize)),
                    );
                }
            }
        }

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, SUMMARY_Y, LIST_W, 20)
            .id(ID_SUMMARY)
            .build()?;

        let btn_xs =
            DialogHelper::right_aligned_button_xs(s(DIALOG_CLIENT_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
        let btn_y = s(BUTTON_Y, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("batch-rename-execute"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | BS_DEFPUSHBUTTON as u32,
            ))
            .rect_raw(btn_xs[0], btn_y, s(BUTTON_WIDTHS[0], dpi), s(BUTTON_H, dpi))
            .id(id::ID_OK)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("batch-rename-cancel"))
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(btn_xs[1], btn_y, s(BUTTON_WIDTHS[1], dpi), s(BUTTON_H, dpi))
            .id(id::ID_CANCEL)
            .build()?;

        // Reflects the default selection state onto the controls (after this, only reading). All
        // are derived from [`RuleInputs`]. If an ID were hard-coded, changing the default would
        // be silently ignored because `read_inputs` re-reads the control side.
        set_checked(window, mode_ctrl_id(self.inputs.mode), true);
        set_checked(window, ID_PAD_ENABLE_CHECK, self.inputs.pad_enabled);
        set_checked(window, ID_PAD_AUTO_CHECK, self.inputs.pad_auto);
        set_checked(window, pad_target_ctrl_id(self.inputs.pad_target), true);
        set_checked(window, case_mode_ctrl_id(self.inputs.case_mode), true);

        DialogHelper::apply_font_to_controls(window, ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    /// Re-reads all the controls and updates [`RuleInputs`] and [`scope`](Self::scope).
    ///
    /// Reading everything together every time, instead of looking only at the control that
    /// changed, is to avoid adding a branch per notification source. The reading is only local
    /// window text retrieval and involves no I/O.
    fn read_inputs(&mut self, window: HWND) {
        self.inputs.template = edit_text(window, ID_NAME_EDIT);
        self.inputs.search = edit_text(window, ID_SEARCH_EDIT);
        self.inputs.replace = edit_text(window, ID_REPLACE_EDIT);
        self.inputs.mode = read_mode(window);
        self.inputs.ignore_case = is_checked(window, ID_CASE_CHECK);
        self.inputs.seq_start =
            edit_number(window, ID_SEQ_START_EDIT, DEFAULT_SEQ_START, MAX_SEQ_VALUE);
        self.inputs.seq_step =
            edit_number(window, ID_SEQ_STEP_EDIT, DEFAULT_SEQ_STEP, MAX_SEQ_VALUE);
        self.inputs.seq_width = edit_number(
            window,
            ID_SEQ_WIDTH_EDIT,
            DEFAULT_SEQ_WIDTH,
            MAX_DIGIT_WIDTH,
        ) as usize;
        self.inputs.pad_enabled = is_checked(window, ID_PAD_ENABLE_CHECK);
        self.inputs.pad_auto = is_checked(window, ID_PAD_AUTO_CHECK);
        self.inputs.pad_width = edit_number(
            window,
            ID_PAD_WIDTH_EDIT,
            DEFAULT_PAD_WIDTH,
            MAX_DIGIT_WIDTH,
        ) as usize;
        self.inputs.pad_target = read_pad_target(window);
        self.inputs.case_mode = read_case_mode(window);
        self.scope = if is_checked(window, ID_EXT_CHECK) {
            ExtensionScope::FullName
        } else {
            ExtensionScope::Stem
        };
    }

    /// Writes [`RuleInputs`] and [`scope`](Self::scope) back to all the controls (the reverse of
    /// [`read_inputs`](Self::read_inputs)). Used only for a preset call.
    ///
    /// **Every field that [`read_inputs`](Self::read_inputs) reads is written here too.** If a
    /// field is added to only one of them, that field is saved in the preset but does not come
    /// back when called (receiving [`RuleInputs`] destructured makes the build fail).
    ///
    /// `SetWindowTextW` on an EDIT throws `EN_CHANGE` to the parent **synchronously**, but by the
    /// time it gets here `dialog_wnd_proc` has the state borrowed, so that notification is
    /// rejected by `try_borrow_mut` and does nothing. So the preview does not run per field, and
    /// the caller ([`apply_preset`](Self::apply_preset)) takes it again once at the end. Even if
    /// this premise broke, only extra recomputations would be inserted, and the last one settles
    /// into the correct state.
    fn write_inputs(&self, window: HWND) {
        // Receive it destructured, for the same reason as [`to_preset`](RuleInputs::to_preset)
        // (so that adding a field fails the build and the addition to the write-back cannot be
        // forgotten).
        let RuleInputs {
            template,
            search,
            replace,
            mode,
            ignore_case,
            seq_start,
            seq_step,
            seq_width,
            pad_enabled,
            pad_auto,
            pad_width,
            pad_target,
            case_mode,
        } = &self.inputs;
        set_control_text(window, ID_NAME_EDIT, template);
        set_control_text(window, ID_SEARCH_EDIT, search);
        set_control_text(window, ID_REPLACE_EDIT, replace);
        select_radio(window, MODE_RADIO_IDS, mode_ctrl_id(*mode));
        set_checked(window, ID_CASE_CHECK, *ignore_case);
        set_control_text(window, ID_SEQ_START_EDIT, &seq_start.to_string());
        set_control_text(window, ID_SEQ_STEP_EDIT, &seq_step.to_string());
        set_control_text(window, ID_SEQ_WIDTH_EDIT, &seq_width.to_string());
        set_checked(window, ID_PAD_ENABLE_CHECK, *pad_enabled);
        set_checked(window, ID_PAD_AUTO_CHECK, *pad_auto);
        set_control_text(window, ID_PAD_WIDTH_EDIT, &pad_width.to_string());
        select_radio(
            window,
            PAD_TARGET_RADIO_IDS,
            pad_target_ctrl_id(*pad_target),
        );
        set_control_text(
            window,
            ID_PAD_NTH_EDIT,
            &pad_nth_value(*pad_target).to_string(),
        );
        select_radio(window, CASE_MODE_RADIO_IDS, case_mode_ctrl_id(*case_mode));
        set_checked(window, ID_EXT_CHECK, self.scope == ExtensionScope::FullName);
    }

    /// Pours the preset chosen in the combo into all the controls and retakes the preview.
    fn apply_preset(&mut self, window: HWND, index: usize) {
        let Some(preset) = self.presets.get(index) else {
            return;
        };
        // Whether the buttons are enabled is decided **directly from the name of that
        // registration**. If the combo's edit field were re-read, Win32 does not guarantee that
        // the edit field has been updated by the time `CBN_SELCHANGE` arrives, so an old name
        // could be picked up ("Delete" could not be pressed for a registration that had just been
        // called). The name field itself is updated by the combo on its own, so we do not write
        // to it — the notification that arrives while the drop-down is open (`CBN_SELENDOK`) also
        // goes through the same route, so nothing is written to the edit field while it is open.
        let name = preset.name.clone().unwrap_or_default();
        let (inputs, scope) = RuleInputs::from_preset(preset);
        self.inputs = inputs;
        self.scope = scope;
        self.write_inputs(window);
        // Retake the preview with the restored values. `refresh_preview` re-reads the controls, so
        // the values written by `write_inputs` are read back as they are (= they line up with the
        // values after rounding).
        self.refresh_preview(window);
        self.apply_preset_button_states(window, &name);
    }

    /// "Save". Registers the current whole input under the name in the combo's edit field.
    ///
    /// If the same name exists, an overwrite confirmation is shown — a preset takes effort to
    /// fill in again by hand, and if it were silently lost just because a name happened to
    /// collide, it could not be recovered.
    fn on_preset_save(&mut self, window: HWND) {
        let name = normalize_preset_name(&edit_text(window, ID_PRESET_COMBO));
        if name.is_empty() {
            return;
        }
        if find_preset(&self.presets, &name).is_some()
            && !DialogHelper::confirm_yes_no(
                window,
                &crate::fl!("batch-rename-title"),
                &crate::fl!(
                    "batch-rename-preset-overwrite-confirm",
                    name = name.as_str()
                ),
            )
        {
            return;
        }
        // What is saved is **the current values of the controls**. `self.inputs` has been updated
        // by the latest `refresh_preview`, but relying on it would become "if routes where the
        // reading does not run increase, an old value is saved", so it is always re-read here.
        self.read_inputs(window);
        upsert_preset(&mut self.presets, self.inputs.to_preset(&name, self.scope));
        self.presets_dirty = true;
        fill_preset_combo(window, &self.presets);
        set_preset_combo_selection(window, find_preset(&self.presets, &name));
        self.refresh_preset_buttons(window);
    }

    /// "Delete". Removes the registration that exactly matches the name in the combo's edit
    /// field.
    fn on_preset_delete(&mut self, window: HWND) {
        let name = normalize_preset_name(&edit_text(window, ID_PRESET_COMBO));
        let Some(index) = find_preset(&self.presets, &name) else {
            return;
        };
        if !DialogHelper::confirm_yes_no(
            window,
            &crate::fl!("batch-rename-title"),
            &crate::fl!("batch-rename-preset-delete-confirm", name = name.as_str()),
        ) {
            return;
        }
        self.presets.remove(index);
        self.presets_dirty = true;
        fill_preset_combo(window, &self.presets);
        // The deleted name is not among the candidates, so clear the selection. The text of the
        // edit field is left as it is — so there is no need to retype it when you want to
        // register it again under the same name.
        set_preset_combo_selection(window, None);
        set_control_text(window, ID_PRESET_COMBO, &name);
        self.refresh_preset_buttons(window);
    }

    /// Decides whether "Save" and "Delete" are enabled from the name in the combo's edit field.
    fn refresh_preset_buttons(&self, window: HWND) {
        let name = edit_text(window, ID_PRESET_COMBO);
        self.apply_preset_button_states(window, &name);
    }

    /// Decides whether "Save" and "Delete" are enabled for the given name (the judgment is
    /// [`preset_button_states`]).
    ///
    /// `EnableWindow(FALSE)` sets the focus to NULL if the target has the focus, so a form that
    /// "disables the button right after it is pressed" can in principle kill the keyboard.
    /// **But for these two buttons it does not happen on a real machine** — there are three routes
    /// that lead to disabling: "Save", "Delete" (both show a confirmation `MessageBox` just
    /// before) and typing the name; in the former, the MessageBox returns the focus to the owner
    /// when it closes, so the button no longer has the focus by the time it is pressed (measured:
    /// `GetFocus()` right after a deletion is the dialog window itself), and in the latter the
    /// focus is in the name field.
    ///
    /// I tried writing a branch that moves the focus away first, but as above **no route passed
    /// through it**, so it is not placed — code that is never reached gives the next reader the
    /// false reassurance that "this is guarded".
    fn apply_preset_button_states(&self, window: HWND, name: &str) {
        let (can_save, can_delete) = preset_button_states(&self.presets, name);
        enable_control(window, ID_PRESET_SAVE, can_save);
        enable_control(window, ID_PRESET_DELETE, can_delete);
    }

    /// Matches the text of the extension check box to the input. It is replaced only when it
    /// differs from the text most recently shown.
    fn apply_ext_label(&mut self, window: HWND) {
        let label = ext_check_label(&self.inputs);
        if label != self.shown_ext_label {
            set_control_text(window, ID_EXT_CHECK, &label);
            self.shown_ext_label = label;
        }
    }

    /// Disables the dependent controls while the padding stage is disabled (#1386). Even when
    /// enabled, the fixed digits are not used while Auto is on, and the n field is not used while
    /// the target is not "Nth" (the judgment is [`pad_control_enabled`]).
    ///
    /// This route runs at every character typed, but `EnableWindow` does nothing if the state
    /// does not change.
    fn apply_pad_enabled(&self, window: HWND) {
        for &ctrl_id in PAD_STAGE_IDS {
            enable_control(window, ctrl_id, pad_control_enabled(&self.inputs, ctrl_id));
        }
    }

    /// Recomputes the plan from the current input.
    ///
    /// The judgment of conflicts with existing files is done, where possible, by looking up the
    /// pre-enumerated set in [`existing`](Self::existing), so that no I/O is involved (it runs at
    /// every input). Only when the set could not be built does it fall to `fs.exists`.
    ///
    /// If the pattern or a token is invalid (a syntax error in regular expression mode,
    /// `{counter:+}`, etc.), the plan is emptied and [`pattern_error`](Self::pattern_error) is
    /// set. Passing through invalid states mid-input is normal, so no dialog is shown; it is
    /// reported only by the summary field and by disabling the execute button (#936).
    ///
    /// The values of the metadata tokens are looked up from [`scan`](Self::scan). Until reading
    /// finishes they are `Pending`, and the plan is not executable (#2573). The lookup
    /// ([`lookup_at`]) is the same one for building the rule (the auto padding looks at the
    /// intermediate names) and for [`build_plan`]. Whether a result whose dates have not been read
    /// is regarded as `Pending` depends on the rule ([`RenameRule::needs_fs_times`]), and the rule
    /// cannot be built without the lookup, so it is built with the previous value, and if that
    /// disagrees, it is rebuilt with the settled value.
    fn recompute(&mut self) {
        let names = &self.folder_names;
        let scan = &self.scan;
        let build = |needs_times: bool| {
            self.inputs.build_rule(&self.items, self.scope, &|i| {
                lookup_at(names, scan, needs_times, i)
            })
        };
        let mut needs_times = self.rule_needs_times;
        let mut built = build(needs_times);
        if let Ok(rule) = &built
            && rule.needs_fs_times() != needs_times
        {
            needs_times = rule.needs_fs_times();
            built = build(needs_times);
        }
        let rule = match built {
            Ok(rule) => rule,
            Err(error) => {
                self.pattern_error = Some(error);
                self.rule_needs_scan = false;
                self.rule_needs_times = false;
                self.plan = RenamePlan::default();
                return;
            }
        };
        self.pattern_error = None;
        self.rule_needs_scan = rule.needs_scan();
        self.rule_needs_times = needs_times;
        let fs = self.fs.as_ref();
        self.plan = build_plan(
            &self.items,
            &rule,
            self.scope,
            &SnapshotRules {
                snapshot: &self.existing,
                fs,
            },
            |p| self.existing.exists(fs, p),
            &|i| lookup_at(names, scan, needs_times, i),
        );
    }

    /// If the current rule uses a token that needs reading and reading has not started yet,
    /// starts the worker.
    ///
    /// While no such token is used, nothing is read. The plan at the time of starting is already
    /// built as `Pending` ([`scan_lookup`] is `Pending` until reading finishes), so no rebuild is
    /// needed. Even without a resolver the dates can be read from the FS, so the worker is started
    /// (only the metadata becomes no value).
    fn start_scan_if_needed(&mut self, window: HWND) {
        let Some(times) = scan_to_start(self.rule_needs_scan, self.rule_needs_times, &self.scan)
        else {
            return;
        };
        self.scan = ScanState::Running { times };
        spawn_scan(
            self.items.clone(),
            self.metadata_resolver.clone(),
            times.then(|| Arc::clone(&self.fs)),
            Arc::clone(&self.scan_cancel.0),
            Arc::clone(&self.scan_slot),
            window.0 as isize,
        );
    }

    /// If the worker's result has arrived, takes it in and retakes the preview.
    ///
    /// The completion notice ([`WM_APP_METADATA_SCANNED`]) is discarded if it arrives while
    /// another modal loop (a menu, a confirmation dialog) is running inside the frame that has the
    /// state borrowed. The result itself remains in the hand-over slot, so it is also called right
    /// after returning from such a loop so as not to miss it. However many times it is called, it
    /// does nothing if the hand-over slot is empty.
    fn apply_scan_result(&mut self, window: HWND) {
        let ScanState::Running { times } = self.scan else {
            return;
        };
        let Some(results) = take_scan_result(&self.scan_slot) else {
            return;
        };
        self.scan = ScanState::Done {
            facts: align_scan_results(&self.items, results),
            times,
        };
        self.refresh_preview(window);
    }

    /// Handles pressing an insert button. Lets the user choose from the token list and inserts it
    /// into the field of that button's row (the destination is [`meta_button_target`]).
    ///
    /// The insertion delivers `EN_CHANGE` synchronously, but this is inside the frame that has the
    /// state borrowed, so it is ignored. The preview is retaken here.
    fn on_insert_metadata(&mut self, window: HWND, button_id: i32) {
        let Some(target) = meta_button_target(button_id) else {
            return;
        };
        let token = pick_token(window, button_id);
        // Pick up a completion notice that arrived during the menu and was discarded.
        self.apply_scan_result(window);
        let Some(token) = token else {
            return;
        };
        insert_into_edit(window, target, token);
        self.refresh_preview(window);
    }

    fn refresh_list(&self, window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
            for (row, entry) in self.plan.entries.iter().enumerate() {
                let cols = [
                    entry.old_name.clone(),
                    entry.new_name.clone(),
                    status_text(&entry.status),
                ];
                for (col_idx, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row as i32,
                        iSubItem: col_idx as i32,
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        cchTextMax: wide.len() as i32,
                        ..Default::default()
                    };
                    let msg = if col_idx == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        lv,
                        msg,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
        }
    }

    /// Updates the count summary (the reason if the pattern is invalid) and decides whether the
    /// execute button is enabled.
    ///
    /// Execution is possible only when "the pattern is valid, there is at least one item to
    /// change, and there is no conflict". A state where only some items are renamed after
    /// executing with conflicts must not be created (the acceptance criterion of #935).
    fn refresh_summary(&self, window: HWND) {
        let summary = match &self.pattern_error {
            Some(error) => error.summary(),
            None => plan_summary(&self.plan),
        };
        set_control_text(window, ID_SUMMARY, &summary);
        unsafe {
            if let Ok(btn) = GetDlgItem(Some(window), id::ID_OK) {
                let _ = EnableWindow(btn, self.can_execute());
            }
        }
    }

    /// Whether it is executable (the pattern is valid, there are items to change, and there is no
    /// conflict).
    fn can_execute(&self) -> bool {
        can_execute_state(self.pattern_error.as_ref(), &self.plan)
    }

    /// Re-reads the controls and does everything at once, up to applying enabled/disabled and
    /// redrawing the preview.
    fn refresh_preview(&mut self, window: HWND) {
        self.read_inputs(window);
        self.apply_pad_enabled(window);
        self.apply_ext_label(window);
        self.recompute();
        self.start_scan_if_needed(window);
        self.refresh_list(window);
        self.refresh_summary(window);
    }

    /// Makes the text color of conflict rows red when the ListView draws its rows
    /// (NM_CUSTOMDRAW).
    fn on_custom_draw(&self, lparam: LPARAM) -> LRESULT {
        let cd = unsafe { &mut *(lparam.0 as *mut NMLVCUSTOMDRAW) };
        match cd.nmcd.dwDrawStage {
            CDDS_PREPAINT => LRESULT(CDRF_NOTIFYITEMDRAW as isize),
            CDDS_ITEMPREPAINT => {
                let row = cd.nmcd.dwItemSpec;
                if let Some(entry) = self.plan.entries.get(row) {
                    match entry.status {
                        EntryStatus::Conflict(_) => {
                            cd.clrText = CONFLICT_COLOR;
                            return LRESULT(CDRF_NEWFONT as isize);
                        }
                        // A row skipped for having no value is made gray so that it is not mixed
                        // up with a conflict (red).
                        EntryStatus::MissingValue => {
                            cd.clrText = COLORREF(unsafe { GetSysColor(COLOR_GRAYTEXT) });
                            return LRESULT(CDRF_NEWFONT as isize);
                        }
                        _ => {}
                    }
                }
                LRESULT(CDRF_DODEFAULT as isize)
            }
            _ => LRESULT(CDRF_DODEFAULT as isize),
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("BatchRenameDialog: failed to create controls: {}", e);
            return LRESULT(-1);
        }
        fill_preset_combo(window, &self.presets);
        self.refresh_preview(window);
        self.refresh_preset_buttons(window);
        unsafe {
            if let Ok(edit) = GetDlgItem(Some(window), ID_SEARCH_EDIT) {
                let _ = SetFocus(Some(edit));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id_val: i32, code: u32) -> LRESULT {
        let result = self.handle_command(window, id_val, code);
        // Pick up a completion notice that arrived during a confirmation dialog (preset overwrite
        // or delete) and was discarded. After an operation that closes the dialog (no window), do
        // nothing.
        if unsafe { IsWindow(Some(window)) }.as_bool() {
            self.apply_scan_result(window);
        }
        result
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        _wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_APP_METADATA_SCANNED {
            self.apply_scan_result(window);
            return Some(LRESULT(0));
        }
        if message == WM_NOTIFY {
            let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
            if hdr.idFrom == ID_LISTVIEW as usize && hdr.code == NM_CUSTOMDRAW {
                return Some(self.on_custom_draw(lparam));
            }
            return None;
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_Y - 12, self.dpi))
    }
}

impl DialogState {
    fn handle_command(&mut self, window: HWND, id_val: i32, code: u32) -> LRESULT {
        match id_val {
            // Auto radio buttons/check boxes have already flipped their state before the
            // notification. The plan is built after reading the actual state, so the result does
            // not change even if the notification is duplicated.
            v if TOGGLE_IDS.contains(&v) => {
                self.refresh_preview(window);
            }
            // At every input, recompute the plan and update the preview. An EDIT also sends
            // `EN_SETFOCUS` etc. with the same id, so it is narrowed to `EN_CHANGE`.
            v if EDIT_IDS.contains(&v) => {
                if code == EN_CHANGE {
                    self.refresh_preview(window);
                }
            }
            // The token insert buttons (#2573 / #1386).
            v if META_BUTTON_IDS.contains(&v) => {
                if code == BN_CLICKED {
                    self.on_insert_metadata(window, v);
                }
            }
            // The preset combo (#1452). **Split by notification code** — otherwise choosing a
            // candidate and typing a name look like the same single event.
            ID_PRESET_COMBO => match code {
                // A candidate was chosen: call that preset.
                //
                // **`CBN_SELCHANGE` alone is not enough.** It is sent only when the selection
                // "changes", so nothing happens when, after calling a preset, you tweak the
                // fields by hand and then choose the same item again — that is, the most natural
                // operation, "I want to put it back". From the user's side, the name is shown
                // but it does not come back. `CBN_SELENDOK`, which represents the confirmation
                // of the selection itself, also goes through the same route. Even if both arrive,
                // [`apply_preset`](DialogState::apply_preset) only writes the same values, so the
                // result does not change when it takes effect twice. **`CBN_SELENDCANCEL` /
                // `CBN_CLOSEUP`, which are sent on cancel (Esc), are not picked up** — if they
                // were, the value being edited would vanish just because the user gave up on
                // choosing.
                CBN_SELCHANGE | CBN_SELENDOK => {
                    if let Some(index) = preset_combo_selection(window) {
                        self.apply_preset(window, index);
                    } else {
                        self.refresh_preset_buttons(window);
                    }
                }
                // A name was typed: do not call anything, only make the buttons' enabled/disabled
                // state follow.
                CBN_EDITCHANGE => {
                    self.refresh_preset_buttons(window);
                }
                _ => {}
            },
            ID_PRESET_SAVE => {
                self.on_preset_save(window);
            }
            ID_PRESET_DELETE => {
                self.on_preset_delete(window);
            }
            id::ID_OK => {
                // Enter pressed in the name field means "Save" (#1452).
                //
                // This dialog is not a real dialog, so it cannot answer `DM_GETDEFID`, and
                // `IsDialogMessageW` unconditionally turns VK_RETURN into `WM_COMMAND(IDOK)` (the
                // same route as "can arrive even when the default button is disabled" below).
                // Without folding it into Save, **pressing Enter after typing a preset name,
                // meaning to save, runs the batch rename.** Even though it can be undone, it is a
                // surprise for a keystroke meant to save to cause a destructive operation.
                //
                // Using [`is_focus_within`] for the judgment is mandatory. The combo hands the
                // focus to its inner EDIT, so if it were written with an equality, this branch
                // would **never be reached on a real machine** (measured).
                if is_focus_within(window, ID_PRESET_COMBO) {
                    self.on_preset_save(window);
                    return LRESULT(0);
                }
                // The Enter key can deliver WM_COMMAND(IDOK) even when the default button is
                // disabled, so whether execution is allowed is always re-checked here.
                if self.can_execute() {
                    self.result = Some(self.plan.clone());
                    DialogHelper::restore_parent_and_close(window);
                }
            }
            id::ID_CANCEL => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }
}

/// The outcome of the batch rename dialog.
///
/// **The plan and the presets are returned independently.** Saving a preset and then canceling
/// the rename itself is an ordinary flow, so `presets` is returned even when `plan` is `None`
/// (#1452). Writing to the settings is done by the caller — the dialog is not given a
/// `ConfigStore` (no I/O inside the UI).
#[derive(Default)]
pub struct BatchRenameDialogOutcome {
    /// The plan when execution was chosen. `None` on cancel.
    pub plan: Option<RenamePlan>,
    /// The list of presets. `Some` **only when the user saved or deleted** (= the new list to be
    /// saved). `None` if untouched, and the caller does not touch the settings.
    pub presets: Option<Vec<BatchRenamePresetConfig>>,
}

pub struct BatchRenameDialog;

impl BatchRenameDialog {
    /// Shows the batch rename dialog modally and, if execution is chosen, returns its plan.
    ///
    /// `items` is a sequence of `(path, display name)`, and the return value of
    /// `FileOperationController::get_selected_items` can be passed as it is. They are in the
    /// display order of the list, so the counter is numbered in this order. `fs` is used to judge
    /// conflicts with existing files. `presets` are the named presets read from the settings
    /// (#1452). `metadata_resolver` is the reader for expanding the metadata tokens (#2573) in the
    /// replacement string and in the counter's prefix/suffix. The dialog's own worker reads from
    /// the moment the rule comes to use a token, and cancels when the dialog is closed. If `None`,
    /// the tokens have no value for all items.
    pub fn show(
        parent: HWND,
        items: Vec<(PathBuf, String)>,
        fs: Arc<dyn FileSystem>,
        presets: Vec<BatchRenamePresetConfig>,
        h_font: HFONT,
        metadata_resolver: Option<Arc<dyn RoleResolver>>,
    ) -> BatchRenameDialogOutcome {
        if items.is_empty() {
            return BatchRenameDialogOutcome::default();
        }
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        // The snapshot for the existing-conflict judgment is taken only once, before the window is
        // created.
        let existing = collect_existing(&fs, &items);
        let folder_names = items
            .iter()
            .map(|(path, _)| item_folder_names(path))
            .collect();
        let state = Rc::new(RefCell::new(DialogState {
            items,
            folder_names,
            shown_ext_label: String::new(),
            fs,
            existing,
            inputs: RuleInputs::default(),
            scope: ExtensionScope::Stem,
            pattern_error: None,
            rule_needs_scan: false,
            rule_needs_times: false,
            scan: ScanState::NotStarted,
            scan_slot: ScanSlot::default(),
            scan_cancel: CancelOnDrop(Arc::new(AtomicBool::new(false))),
            metadata_resolver,
            plan: RenamePlan::default(),
            result: None,
            presets: sanitize_presets(presets),
            presets_dirty: false,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);
        let title = crate::fl!("batch-rename-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerBatchRenameDialog"),
            title: &title,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                DialogHelper::run_modal_loop(parent, hwnd);
                // After leaving the modal loop, take back the `Rc` and take out the confirmed plan.
                // The borrow guard is confined to an inner block and released before `state` is
                // dropped.
                let state = unsafe { Rc::from_raw(state_ptr) };
                {
                    let mut st = state.borrow_mut();
                    BatchRenameDialogOutcome {
                        plan: st.result.take(),
                        presets: st.presets_dirty.then(|| std::mem::take(&mut st.presets)),
                    }
                }
            }
            Err(e) => {
                log::error!("BatchRenameDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                BatchRenameDialogOutcome::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::batch_rename::RenamePlanEntry;
    use crate::domain::item_metadata::ItemMetadata;
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::tests::mocks::file_system_mock::{CallLog, MockFileSystem};

    fn entry(status: EntryStatus) -> RenamePlanEntry {
        RenamePlanEntry {
            old_path: PathBuf::from("C:\\d\\a.txt"),
            old_name: "a.txt".to_string(),
            new_name: "b.txt".to_string(),
            new_path: PathBuf::from("C:\\d\\b.txt"),
            status,
        }
    }

    fn items(names: &[&str]) -> Vec<(PathBuf, String)> {
        names
            .iter()
            .map(|n| (PathBuf::from(format!("C:\\d\\{n}")), n.to_string()))
            .collect()
    }

    // ---- Snapshot of existing conflicts (#2130) ----

    /// The mock's `list_directory` does not call `exists` internally for a registered parent, so
    /// every `Exists` left in the record comes from the fallback of [`ExistingSnapshot::exists`].
    fn listing(parent: &str, names: &[&str]) -> Vec<crate::domain::file_system::FileItem> {
        names
            .iter()
            .map(|n| {
                crate::domain::file_system::FileItem::new(
                    n.to_string(),
                    PathBuf::from(parent).join(n),
                    crate::domain::file_system::FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect()
    }

    fn count_listings(calls: &[CallLog]) -> usize {
        calls
            .iter()
            .filter(|c| matches!(c, CallLog::ListDirectory(_)))
            .count()
    }

    fn exists_probes(calls: &[CallLog]) -> Vec<PathBuf> {
        calls
            .iter()
            .filter_map(|c| match c {
                CallLog::Exists(p) => Some(p.clone()),
                _ => None,
            })
            .collect()
    }

    /// Even for targets spanning different folders (the entry points from `search://` /
    /// `tag://{id}`), the enumeration is **once per parent**, and later queries never fall to
    /// `fs.exists` however many times they are repeated (#2130).
    ///
    /// The old implementation did not build the set unless "all items are in the same folder",
    /// and hit `exists` on the UI thread for the number of selected items at every character
    /// typed.
    #[test]
    fn collect_existing_lists_each_parent_once_for_scattered_items() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("C:\\a"),
            listing("C:\\a", &["x.txt", "z.txt"]),
        );
        mock.set_directory_listing(PathBuf::from("C:\\b"), listing("C:\\b", &["y.txt"]));
        let fs: Arc<dyn FileSystem> = mock.clone();
        let items = vec![
            (PathBuf::from("C:\\a\\x.txt"), "x.txt".to_string()),
            (PathBuf::from("C:\\b\\y.txt"), "y.txt".to_string()),
            (PathBuf::from("C:\\a\\z.txt"), "z.txt".to_string()),
        ];

        let snapshot = collect_existing(&fs, &items);

        // Imitating two inputs (a recomputation per character), query the new paths of all items
        // for 2 rounds.
        for round in ["n", "ne"] {
            for (old, _) in &items {
                let new_path = old.with_file_name(format!("{round}.txt"));
                assert!(!snapshot.exists(fs.as_ref(), &new_path));
            }
        }

        let calls = mock.get_calls();
        assert_eq!(
            count_listings(&calls),
            2,
            "one enumeration per parent: {calls:?}"
        );
        assert!(
            exists_probes(&calls).is_empty(),
            "exists was called under an enumerated parent: {calls:?}"
        );
    }

    /// The sets are separate per parent, and the same name in a different parent is not a
    /// conflict. The comparison key is normalized by `case` (#970: with `IgnoreCase`, a
    /// difference only in case is also a conflict).
    #[test]
    fn existing_snapshot_distinguishes_parents() {
        let mock = MockFileSystem::new(vec![]);
        mock.set_directory_listing(PathBuf::from("C:\\a"), listing("C:\\a", &["x.txt"]));
        mock.set_directory_listing(
            PathBuf::from("C:\\b"),
            listing("C:\\b", &["y.txt", "taken.txt"]),
        );
        let fs: Arc<dyn FileSystem> = Arc::new(mock);
        let items = vec![
            (PathBuf::from("C:\\a\\x.txt"), "x.txt".to_string()),
            (PathBuf::from("C:\\b\\y.txt"), "y.txt".to_string()),
        ];
        assert_eq!(fs.name_equivalence(), NameEquivalence::IgnoreCase);

        let snapshot = collect_existing(&fs, &items);

        assert!(snapshot.exists(fs.as_ref(), Path::new("C:\\b\\taken.txt")));
        assert!(snapshot.exists(fs.as_ref(), Path::new("C:\\b\\TAKEN.TXT")));
        assert!(!snapshot.exists(fs.as_ref(), Path::new("C:\\a\\taken.txt")));
    }

    /// **Only** items under a parent whose enumeration failed fall to `fs.exists`. Items under a
    /// parent that could be enumerated stay with the set lookup.
    ///
    /// Fails when: the failure of one parent drops everything to `exists` (a remnant of the old
    /// design) / a failed parent is put in as an empty set and `exists` is not called (the
    /// existing files of that parent are missed).
    #[test]
    fn existing_snapshot_falls_back_to_exists_only_for_unlisted_parent() {
        // `C:\b` is neither registered nor real, so `list_directory` fails with `PathNotFound`.
        // Only `C:\b\new.txt` is made real, to also check that the fallback returns the true
        // answer.
        let mock = Arc::new(MockFileSystem::new(vec!["C:\\b\\new.txt"]));
        mock.set_directory_listing(PathBuf::from("C:\\a"), listing("C:\\a", &["x.txt"]));
        let fs: Arc<dyn FileSystem> = mock.clone();
        let items = vec![
            (PathBuf::from("C:\\a\\x.txt"), "x.txt".to_string()),
            (PathBuf::from("C:\\b\\y.txt"), "y.txt".to_string()),
        ];

        let snapshot = collect_existing(&fs, &items);
        // Tell the record made during collection (the `exists(C:\b)` that the mock calls
        // internally when an enumeration fails) apart from the queries.
        let before = mock.get_calls().len();

        for _ in 0..2 {
            assert!(!snapshot.exists(fs.as_ref(), Path::new("C:\\a\\new.txt")));
            assert!(snapshot.exists(fs.as_ref(), Path::new("C:\\b\\new.txt")));
        }

        let calls = mock.get_calls();
        let probes = exists_probes(&calls[before..]);
        assert_eq!(
            probes,
            vec![PathBuf::from("C:\\b\\new.txt"); 2],
            "only items under a parent that could not be enumerated fall to exists: {calls:?}"
        );
    }

    /// The plan of "convert to uppercase" for `items`, judged with the snapshot of `fs` as the
    /// dialog does.
    fn uppercase_plan(fs: &Arc<dyn FileSystem>, items: &[(PathBuf, String)]) -> RenamePlan {
        let snapshot = collect_existing(fs, items);
        build_plan(
            items,
            &crate::application::batch_rename::ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            &SnapshotRules {
                snapshot: &snapshot,
                fs: fs.as_ref(),
            },
            |p| snapshot.exists(fs.as_ref(), p),
            &|_| TokenLookup::EMPTY,
        )
    }

    /// Gives each item the name at its index.
    struct NamesInOrder(Vec<&'static str>);

    impl crate::application::batch_rename::RenameRule for NamesInOrder {
        fn apply(&self, _input: &str, index: usize) -> String {
            self.0[index].to_string()
        }
    }

    /// Where a cloud with `https://` paths (SharePoint / OneDrive / Dropbox) lists `name`.
    fn cloud_path(name: &str) -> PathBuf {
        PathBuf::from(format!(
            "https://contoso.sharepoint.com/sites/a/Shared%20Documents/{}",
            urlencoding::encode(name)
        ))
    }

    /// The statuses of renaming `(old, new)` in a cloud folder that holds `there`, judged as the
    /// dialog does. `listed` false = the folder cannot be enumerated, and each path is asked about.
    fn cloud_statuses(
        there: &[&str],
        renames: &[(&str, &'static str)],
        listed: bool,
    ) -> Vec<EntryStatus> {
        let paths: Vec<String> = there
            .iter()
            .map(|name| cloud_path(name).to_string_lossy().into_owned())
            .collect();
        let mock = MockFileSystem::new(paths.iter().map(String::as_str).collect());
        if listed {
            let items = there.iter().map(|name| {
                crate::domain::file_system::FileItem::new(
                    name.to_string(),
                    cloud_path(name),
                    crate::domain::file_system::FileType::File,
                    0,
                    None,
                    0,
                )
            });
            let dir = cloud_path("x").parent().unwrap().to_path_buf();
            mock.set_directory_listing(dir, items.collect());
        }
        let fs: Arc<dyn FileSystem> = Arc::new(mock);
        let items: Vec<_> = renames
            .iter()
            .map(|(old, _)| (cloud_path(old), old.to_string()))
            .collect();
        let mut snapshot = collect_existing(&fs, &items);
        if !listed {
            for parent in snapshot.0.values_mut() {
                parent.existing = None;
            }
        }
        let plan = build_plan(
            &items,
            &NamesInOrder(renames.iter().map(|(_, new)| *new).collect()),
            ExtensionScope::FullName,
            &SnapshotRules {
                snapshot: &snapshot,
                fs: fs.as_ref(),
            },
            |p| snapshot.exists(fs.as_ref(), p),
            &|_| TokenLookup::EMPTY,
        );
        plan.entries.into_iter().map(|e| e.status).collect()
    }

    /// On a cloud with `https://` paths the listed path is percent-encoded, so an existing name with
    /// a space, a non-ASCII character, `#` or `%` is a conflict too, and the literal name
    /// `my%20file.txt` is not one next to `my file.txt` (#3483).
    ///
    /// Fails when: the planned path takes the typed name as it is.
    #[test]
    fn cloud_preview_finds_an_existing_name_that_is_encoded_in_the_path() {
        let exists = EntryStatus::Conflict(ConflictKind::ExistsOnDisk);
        for listed in [true, false] {
            for name in [
                "my file.txt",
                "報告書.txt",
                "a#1.txt",
                "100%.txt",
                "a+b.txt",
            ] {
                let statuses = cloud_statuses(&["a.txt", name], &[("a.txt", name)], listed);
                assert_eq!(
                    statuses,
                    std::slice::from_ref(&exists),
                    "{name} listed={listed}"
                );
            }
            let there = ["a.txt", "my file.txt"];
            let statuses = cloud_statuses(&there, &[("a.txt", "my%20file.txt")], listed);
            assert_eq!(statuses, [EntryStatus::Ok], "listed={listed}");
        }
    }

    /// A shared link can list an item under a path whose end is not its name, and the item is found by
    /// its name all the same (#3483). Fails when: the name is taken from the listed path.
    #[test]
    fn cloud_preview_finds_an_item_listed_under_another_path() {
        let mock = MockFileSystem::new(vec![]);
        let item = crate::domain::file_system::FileItem::new(
            "my file.docx".to_string(),
            PathBuf::from("https://contoso.sharepoint.com/sites/a/_layouts/15/Doc.aspx"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        );
        let old = cloud_path("a.docx");
        mock.set_directory_listing(old.parent().unwrap().to_path_buf(), vec![item]);
        let fs: Arc<dyn FileSystem> = Arc::new(mock);
        let snapshot = collect_existing(&fs, &[(old, "a.docx".to_string())]);
        assert!(snapshot.exists(fs.as_ref(), &cloud_path("my file.docx")));
        assert!(!snapshot.exists(fs.as_ref(), &cloud_path("Doc.aspx")));
    }

    /// The names are compared, not their encoded text: `É` and `é` have different escapes and are one
    /// name where case is not told apart (#3483).
    ///
    /// Fails when: the last name of an `https://` path is folded without being decoded.
    #[test]
    fn cloud_preview_folds_the_case_of_an_encoded_name() {
        let exists = EntryStatus::Conflict(ConflictKind::ExistsOnDisk);
        let duplicate = EntryStatus::Conflict(ConflictKind::DuplicateInBatch);
        let there = ["a.txt", "b.txt", "É.txt"];
        let statuses = cloud_statuses(&there, &[("a.txt", "é.txt")], true);
        assert_eq!(statuses, [exists]);
        // A change of case only is a rename to itself.
        let statuses = cloud_statuses(&there, &[("É.txt", "é.txt")], true);
        assert_eq!(statuses, [EntryStatus::Ok]);
        // Two new names in one batch, and one that stays.
        let statuses = cloud_statuses(&there, &[("a.txt", "Ö.txt"), ("b.txt", "ö.txt")], true);
        assert_eq!(statuses, [duplicate.clone(), duplicate.clone()]);
        let statuses = cloud_statuses(&there, &[("a.txt", "é.txt"), ("É.txt", "É.txt")], true);
        assert_eq!(statuses, [duplicate, EntryStatus::Unchanged]);
    }

    /// In a folder that distinguishes case, `a.txt` → `A.TXT` while `A.TXT` exists is a conflict
    /// (#3386). Before, the preview accepted it and the result became `A (2).TXT`.
    ///
    /// The listing alone is enough here, because the conflict needs both spellings to exist.
    ///
    /// Fails when: the rule is taken from the whole file system, so the new name looks like a
    /// rename to itself.
    #[test]
    fn batch_rename_reports_a_case_variant_conflict_in_a_case_sensitive_folder() {
        let mock = MockFileSystem::new(vec![]);
        mock.set_directory_listing(
            PathBuf::from("C:\\cs"),
            listing("C:\\cs", &["a.txt", "A.TXT"]),
        );
        let fs: Arc<dyn FileSystem> = Arc::new(mock);

        let plan = uppercase_plan(
            &fs,
            &[(PathBuf::from("C:\\cs\\a.txt"), "a.txt".to_string())],
        );

        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk)
        );
        assert!(!plan_can_execute(&plan));
    }

    /// The rule comes from the folder itself, even when its listing proves nothing or could not be
    /// read (#3386).
    ///
    /// Fails when: the folder is not asked, or a parent that could not be enumerated falls back to
    /// the rule of the whole file system.
    #[test]
    fn existing_snapshot_asks_each_folder_for_its_rule() {
        let mock = MockFileSystem::new(vec![]);
        for dir in ["C:\\cs", "C:\\plain"] {
            mock.set_directory_listing(PathBuf::from(dir), listing(dir, &["a.txt"]));
        }
        for dir in ["C:\\cs", "C:\\unlisted"] {
            mock.set_name_equivalence_in(PathBuf::from(dir), NameEquivalence::Exact);
        }
        let fs: Arc<dyn FileSystem> = Arc::new(mock);
        let items: Vec<_> = ["C:\\cs", "C:\\plain", "C:\\unlisted"]
            .iter()
            .map(|dir| (Path::new(dir).join("a.txt"), "a.txt".to_string()))
            .collect();

        let snapshot = collect_existing(&fs, &items);

        let rules: Vec<_> = items
            .iter()
            .map(|(path, _)| snapshot.rule_at(fs.as_ref(), path))
            .collect();
        assert_eq!(
            rules,
            [
                NameEquivalence::Exact,
                NameEquivalence::IgnoreCase,
                NameEquivalence::Exact
            ]
        );
    }

    /// A batch that spans folders uses the rule of each item's own folder (#3386).
    ///
    /// Fails when: one rule is used for all items — the stricter one makes the case-only rename in
    /// the ordinary folder a conflict (its own entry is listed as `A.TXT` there), the looser one
    /// misses the conflict in the case-sensitive folder.
    #[test]
    fn batch_rename_uses_the_rule_of_each_parent() {
        let mock = MockFileSystem::new(vec![]);
        mock.set_directory_listing(
            PathBuf::from("C:\\cs"),
            listing("C:\\cs", &["a.txt", "A.TXT"]),
        );
        mock.set_name_equivalence_in(PathBuf::from("C:\\cs"), NameEquivalence::Exact);
        mock.set_directory_listing(PathBuf::from("C:\\plain"), listing("C:\\plain", &["A.TXT"]));
        let fs: Arc<dyn FileSystem> = Arc::new(mock);

        let plan = uppercase_plan(
            &fs,
            &[
                (PathBuf::from("C:\\cs\\a.txt"), "a.txt".to_string()),
                (PathBuf::from("C:\\plain\\a.txt"), "a.txt".to_string()),
            ],
        );

        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk)
        );
        assert_eq!(plan.entries[1].status, EntryStatus::Ok);
    }

    /// The plan of `rule` (`FullName`), judged with the snapshot of `fs` as the dialog does.
    fn rule_plan(
        fs: &Arc<dyn FileSystem>,
        items: &[(PathBuf, String)],
        rule: &dyn RenameRule,
    ) -> RenamePlan {
        let snapshot = collect_existing(fs, items);
        build_plan(
            items,
            rule,
            ExtensionScope::FullName,
            &SnapshotRules {
                snapshot: &snapshot,
                fs: fs.as_ref(),
            },
            |p| snapshot.exists(fs.as_ref(), p),
            &|_| TokenLookup::EMPTY,
        )
    }

    fn identity(file_id: u128) -> crate::domain::file_system::FileIdentity {
        crate::domain::file_system::FileIdentity {
            volume_serial: 1,
            file_id,
        }
    }

    /// Two folders whose names differ only in case are different folders when their file
    /// identities differ (#3394).
    ///
    /// Fails when: the parent is folded, so the same new name in `DIR` and `dir` is reported as
    /// `DuplicateInBatch`.
    #[test]
    fn snapshot_separates_case_folders_by_identity() {
        let mock = MockFileSystem::new(vec![]);
        for (dir, id) in [("C:\\x\\DIR", 1), ("C:\\x\\dir", 2)] {
            mock.set_directory_listing(PathBuf::from(dir), listing(dir, &["a.txt"]));
            mock.set_file_identity(PathBuf::from(dir), identity(id));
        }
        let fs: Arc<dyn FileSystem> = Arc::new(mock);

        let plan = rule_plan(
            &fs,
            &[
                (PathBuf::from("C:\\x\\DIR\\a.txt"), "a.txt".to_string()),
                (PathBuf::from("C:\\x\\dir\\a.txt"), "a.txt".to_string()),
            ],
            &crate::application::batch_rename::FixedStringReplace::new("a", "b"),
        );

        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
        assert_eq!(plan.entries[1].status, EntryStatus::Ok);
    }

    /// Two spellings of one folder (same identity) are one folder, so the same new name is a real
    /// duplicate (#3394).
    ///
    /// Fails when: the group is split without comparing the identities.
    #[test]
    fn snapshot_joins_two_spellings_with_one_identity() {
        let mock = MockFileSystem::new(vec![]);
        for dir in ["C:\\x\\DIR", "C:\\x\\dir"] {
            mock.set_directory_listing(PathBuf::from(dir), listing(dir, &["a.txt", "c.txt"]));
            mock.set_file_identity(PathBuf::from(dir), identity(7));
        }
        let fs: Arc<dyn FileSystem> = Arc::new(mock);

        let rule = crate::application::batch_rename::build_replace_rule(&ReplaceSpec {
            mode: SearchMode::Regex,
            search: "^.*$".to_string(),
            replace: "z.txt".to_string(),
            ..ReplaceSpec::default()
        })
        .unwrap();
        let plan = rule_plan(
            &fs,
            &[
                (PathBuf::from("C:\\x\\DIR\\a.txt"), "a.txt".to_string()),
                (PathBuf::from("C:\\x\\dir\\c.txt"), "c.txt".to_string()),
            ],
            rule.as_ref(),
        );

        for e in &plan.entries {
            assert_eq!(
                e.status,
                EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
            );
        }
    }

    /// A missing identity does not mean "different": the group stays folded (#3394).
    ///
    /// Fails when: a spelling without an identity is treated as a separate folder.
    #[test]
    fn snapshot_stays_folded_without_identity() {
        let mock = MockFileSystem::new(vec![]);
        for dir in ["C:\\x\\DIR", "C:\\x\\dir"] {
            mock.set_directory_listing(PathBuf::from(dir), listing(dir, &["a.txt"]));
        }
        mock.set_file_identity(PathBuf::from("C:\\x\\DIR"), identity(1));
        let fs: Arc<dyn FileSystem> = Arc::new(mock);

        let plan = rule_plan(
            &fs,
            &[
                (PathBuf::from("C:\\x\\DIR\\a.txt"), "a.txt".to_string()),
                (PathBuf::from("C:\\x\\dir\\a.txt"), "a.txt".to_string()),
            ],
            &crate::application::batch_rename::FixedStringReplace::new("a", "b"),
        );

        for e in &plan.entries {
            assert_eq!(
                e.status,
                EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
            );
        }
    }

    /// Case-sensitive folders (`Exact`, the attribute a folder made inside a case-sensitive folder
    /// inherits) are joined and split by identity too, and keep comparing as spelled without one
    /// (#3394).
    ///
    /// Fails when: the identity is applied only to ordinary folders (two spellings of one
    /// case-sensitive folder miss the duplicate), or a missing identity folds case-sensitive
    /// folders (a false duplicate that did not exist before).
    #[test]
    fn snapshot_compares_case_sensitive_folders_by_identity() {
        let rule = crate::application::batch_rename::build_replace_rule(&ReplaceSpec {
            mode: SearchMode::Regex,
            search: "^.*$".to_string(),
            replace: "z.txt".to_string(),
            ..ReplaceSpec::default()
        })
        .unwrap();
        let items = [
            (PathBuf::from("C:\\x\\DIR\\a.txt"), "a.txt".to_string()),
            (PathBuf::from("C:\\x\\dir\\c.txt"), "c.txt".to_string()),
        ];
        let duplicate = EntryStatus::Conflict(ConflictKind::DuplicateInBatch);
        for (ids, expected) in [
            ([Some(1), Some(2)], EntryStatus::Ok),
            ([Some(7), Some(7)], duplicate.clone()),
            ([Some(1), None], EntryStatus::Ok),
        ] {
            let mock = MockFileSystem::new(vec![]);
            for (dir, id) in ["C:\\x\\DIR", "C:\\x\\dir"].into_iter().zip(ids) {
                mock.set_directory_listing(PathBuf::from(dir), listing(dir, &["a.txt", "c.txt"]));
                mock.set_name_equivalence_in(PathBuf::from(dir), NameEquivalence::Exact);
                if let Some(id) = id {
                    mock.set_file_identity(PathBuf::from(dir), identity(id));
                }
            }
            let fs: Arc<dyn FileSystem> = Arc::new(mock);

            let plan = rule_plan(&fs, &items, rule.as_ref());

            for e in &plan.entries {
                assert_eq!(e.status, expected, "identities {ids:?}");
            }
        }
    }

    /// A network folder, or one whose enumeration failed, is not asked for its identity, so its
    /// group keeps the earlier folded key (#3394, PR review): no handle is opened on the UI thread
    /// toward a share that may have dropped.
    ///
    /// Fails when: the identity is used for a network folder or an unlisted folder (the two rows
    /// become `Ok` from the distinct identities).
    #[test]
    fn snapshot_does_not_ask_network_or_unlisted_folders_for_identity() {
        for unlisted in [false, true] {
            let mock = MockFileSystem::new(vec![]);
            for (dir, id) in [("C:\\x\\DIR", 1), ("C:\\x\\dir", 2)] {
                if !(unlisted && dir.ends_with("dir")) {
                    mock.set_directory_listing(PathBuf::from(dir), listing(dir, &["a.txt"]));
                }
                mock.set_file_identity(PathBuf::from(dir), identity(id));
            }
            let fs: Arc<dyn FileSystem> = Arc::new(mock);
            let items = [
                (PathBuf::from("C:\\x\\DIR\\a.txt"), "a.txt".to_string()),
                (PathBuf::from("C:\\x\\dir\\a.txt"), "a.txt".to_string()),
            ];
            // Without a failed listing, the folders are made "network" instead.
            let is_network = |_: &Path| !unlisted;
            let snapshot = collect_existing_with(&fs, &items, &is_network);

            let plan = build_plan(
                &items,
                &crate::application::batch_rename::FixedStringReplace::new("a", "b"),
                ExtensionScope::FullName,
                &SnapshotRules {
                    snapshot: &snapshot,
                    fs: fs.as_ref(),
                },
                |p| snapshot.exists(fs.as_ref(), p),
                &|_| TokenLookup::EMPTY,
            );

            for e in &plan.entries {
                assert_eq!(
                    e.status,
                    EntryStatus::Conflict(ConflictKind::DuplicateInBatch),
                    "unlisted {unlisted}"
                );
            }
        }
    }

    /// The key an identity group gets never equals the key of a folder that keeps its path
    /// (#3394, PR review).
    ///
    /// Fails when: the identity key is spelled like a path (`c:/x/dir#0`), so a real folder named
    /// `dir#0` next to the group gets the same key and a false duplicate.
    #[test]
    fn identity_keys_do_not_collide_with_literal_folder_names() {
        let mock = MockFileSystem::new(vec![]);
        for (dir, id) in [("C:\\x\\DIR", 1), ("C:\\x\\dir", 2), ("C:\\x\\dir#0", 3)] {
            mock.set_directory_listing(PathBuf::from(dir), listing(dir, &["a.txt"]));
            mock.set_file_identity(PathBuf::from(dir), identity(id));
        }
        let fs: Arc<dyn FileSystem> = Arc::new(mock);

        let plan = rule_plan(
            &fs,
            &["C:\\x\\DIR", "C:\\x\\dir", "C:\\x\\dir#0"]
                .iter()
                .map(|dir| (Path::new(dir).join("a.txt"), "a.txt".to_string()))
                .collect::<Vec<_>>(),
            &crate::application::batch_rename::FixedStringReplace::new("a", "b"),
        );

        for e in &plan.entries {
            assert_eq!(e.status, EntryStatus::Ok, "{}", e.old_path.display());
        }
    }

    /// The status display covers all variants and does not produce a column that is an empty
    /// string for an unsupported one.
    #[test]
    fn status_text_covers_all_variants() {
        let variants = [
            EntryStatus::Ok,
            EntryStatus::Unchanged,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch),
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk),
            EntryStatus::Conflict(ConflictKind::Invalid),
            EntryStatus::Pending,
            EntryStatus::MissingValue,
        ];
        for v in &variants {
            assert!(
                !status_text(v).is_empty(),
                "{v:?} has an empty display string"
            );
        }
        // Loading and no value are not mixed up with other states (previously both reused the
        // "No change" text).
        let texts: HashSet<String> = variants.iter().map(status_text).collect();
        assert_eq!(texts.len(), variants.len(), "status texts are duplicated");
    }

    /// Executability: true only when there are items to change and no conflict.
    #[test]
    fn can_execute_requires_applicable_and_no_conflict() {
        let make = |entries: Vec<RenamePlanEntry>| RenamePlan { entries };

        // Items to change, no conflict → executable.
        assert!(plan_can_execute(&make(vec![entry(EntryStatus::Ok)])));

        // No items to change (all Unchanged) → not executable.
        assert!(!plan_can_execute(&make(vec![entry(
            EntryStatus::Unchanged
        )])));

        // Even one conflict makes it non-executable, even if there are other items to change.
        assert!(!plan_can_execute(&make(vec![
            entry(EntryStatus::Ok),
            entry(EntryStatus::Conflict(ConflictKind::DuplicateInBatch)),
        ])));

        // Empty plan → not executable.
        assert!(!plan_can_execute(&make(vec![])));
    }

    /// A plan that contains a loading item (`Pending`) is not executed, even if there are other
    /// items to change (#2573).
    ///
    /// Fails when: `plan_can_execute` does not look at `has_pending` (it can execute with the names
    /// from before reading finished).
    #[test]
    fn can_execute_is_blocked_while_pending() {
        let plan = RenamePlan {
            entries: vec![entry(EntryStatus::Ok), entry(EntryStatus::Pending)],
        };
        assert!(!plan_can_execute(&plan));
        assert!(!can_execute_state(None, &plan));
        // An item that finished reading and has no value (skipped) does not stop it.
        let skipped = RenamePlan {
            entries: vec![entry(EntryStatus::Ok), entry(EntryStatus::MissingValue)],
        };
        assert!(can_execute_state(None, &skipped));
    }

    /// Summary: a dedicated text while loading; if there are skips they are added to the
    /// breakdown; otherwise the existing text.
    #[test]
    fn plan_summary_distinguishes_loading_and_skipped() {
        let plain = plan_summary(&RenamePlan {
            entries: vec![entry(EntryStatus::Ok)],
        });
        let skipped = plan_summary(&RenamePlan {
            entries: vec![entry(EntryStatus::Ok), entry(EntryStatus::MissingValue)],
        });
        let loading = plan_summary(&RenamePlan {
            entries: vec![entry(EntryStatus::Ok), entry(EntryStatus::Pending)],
        });
        assert_ne!(plain, skipped);
        assert_ne!(plain, loading);
        assert_ne!(skipped, loading);
    }

    /// While the pattern is invalid, execution is not allowed even if the plan side looks
    /// executable (#936).
    #[test]
    fn can_execute_is_blocked_while_pattern_is_invalid() {
        let plan = RenamePlan {
            entries: vec![entry(EntryStatus::Ok)],
        };
        assert!(can_execute_state(None, &plan));

        let err = RuleError::Pattern("unclosed group".to_string());
        assert!(!can_execute_state(Some(&err), &plan));
        // A format error likewise does not allow execution (#2573).
        let err = RuleError::InvalidDateFormat("%Q".to_string());
        assert!(!can_execute_state(Some(&err), &plan));
    }

    /// The search mode, padding target and case conversion correspond one-to-one with the control
    /// IDs of the radio buttons. If the correspondence breaks, switching does not change the
    /// preview (a silent mismatch).
    #[test]
    fn radio_ctrl_ids_are_distinct_per_variant() {
        let mode_ids: Vec<i32> = ALL_SEARCH_MODES.into_iter().map(mode_ctrl_id).collect();
        let target_ids: Vec<i32> = ALL_PAD_TARGETS
            .into_iter()
            .map(pad_target_ctrl_id)
            .collect();
        let case_ids: Vec<i32> = ALL_CASE_CHOICES
            .into_iter()
            .map(case_mode_ctrl_id)
            .collect();
        for ids in [&mode_ids, &target_ids, &case_ids] {
            let unique: HashSet<i32> = ids.iter().copied().collect();
            assert_eq!(unique.len(), ids.len(), "{ids:?} has duplicates");
        }
        // The 3 radio groups do not mix with one another.
        for (a, b) in [
            (&mode_ids, &target_ids),
            (&mode_ids, &case_ids),
            (&target_ids, &case_ids),
        ] {
            assert!(a.iter().all(|v| !b.contains(v)), "{a:?} and {b:?} overlap");
        }
        // A control different from the "Ignore case" check box of the replacement (#938).
        assert!(!case_ids.contains(&ID_CASE_CHECK));
        // The n of `Nth` does not affect the ID (the same radio button for any n).
        assert_eq!(
            pad_target_ctrl_id(NumberTarget::Nth(1)),
            pad_target_ctrl_id(NumberTarget::Nth(7))
        );
    }

    /// The initial value of the "Nth" field is derived from the target (the default for anything
    /// other than `Nth`).
    #[test]
    fn pad_nth_value_follows_target() {
        assert_eq!(pad_nth_value(NumberTarget::Nth(7)), 7);
        assert_eq!(pad_nth_value(NumberTarget::All), DEFAULT_NTH);
        assert_eq!(pad_nth_value(NumberTarget::First), DEFAULT_NTH);
        assert_eq!(pad_nth_value(NumberTarget::Last), DEFAULT_NTH);
    }

    /// Control IDs have no duplicates. `GetDlgItem` returns the one created first, so a duplicate
    /// reads and writes a different control and the cause is hard to see.
    #[test]
    fn control_ids_are_unique() {
        let unique: HashSet<i32> = ALL_CONTROL_IDS.iter().copied().collect();
        assert_eq!(unique.len(), ALL_CONTROL_IDS.len(), "IDs are duplicated");
    }

    /// The **slot layout** of each row fits in the dialog width and the slots do not overlap.
    ///
    /// It verifies only coordinates and widths, and **does not check whether the label string fits
    /// the slot width** (measuring the actual drawn width needs an `HFONT` and a DC, and it varies
    /// per locale). When the text is added or changed, check the display on a real machine in both
    /// Japanese and English. In fact, the English `Regular expression(&E)` was cut off even though
    /// it had passed this check at first (#936).
    #[test]
    fn added_rows_fit_within_dialog_width() {
        let rows: [&[(i32, i32)]; 8] = [
            &PRESET_SLOTS,
            &MODE_RADIOS,
            &CASE_MODE_RADIOS,
            &CHECK_COLUMNS,
            &META_ROW_SLOTS,
            &COUNTER_SLOTS,
            &PAD_ROW1_SLOTS,
            &PAD_ROW2_SLOTS,
        ];
        for row in rows {
            for (dx, width) in row {
                assert!(
                    FIELD_X + dx + width <= DIALOG_CLIENT_WIDTH - MARGIN_H,
                    "({dx}, {width}) exceeds the dialog width"
                );
            }
            // The slots in the same row do not overlap each other.
            for w in row.windows(2) {
                assert!(
                    w[0].0 + w[0].1 <= w[1].0,
                    "{:?} and {:?} overlap",
                    w[0],
                    w[1]
                );
            }
        }
    }

    /// Every caption fits the slot it is drawn in, in every catalog (#2988).
    ///
    /// The row slots are measured against the longest caption of each catalog with each font the
    /// dialog can use, so a catalog added later is covered too. Radio buttons and check boxes do
    /// not wrap here (a radio button cannot, `needs_own_label`), so their width is what keeps the
    /// end of the text from being cut off.
    #[test]
    fn batch_rename_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_check_fits_in_every_catalog,
            assert_label_fits_in_every_catalog, assert_line_fits_in_every_catalog,
        };

        // The left label column (height 20).
        for key in [
            "batch-rename-preset-label",
            "batch-rename-name-label",
            "batch-rename-search-label",
            "batch-rename-replace-label",
            "batch-rename-mode-label",
            "batch-rename-counter-label",
            "batch-rename-pad-label",
            "batch-rename-pad-target",
            "batch-rename-case-label",
        ] {
            assert_label_fits_in_every_catalog(key, LABEL_W, 20);
        }
        // The labels inside the counter row.
        for (key, slot) in [
            ("batch-rename-seq-start", COUNTER_SLOTS[0]),
            ("batch-rename-seq-step", COUNTER_SLOTS[2]),
            ("batch-rename-seq-width", COUNTER_SLOTS[4]),
        ] {
            assert_label_fits_in_every_catalog(key, slot.1, 20);
        }
        for (key, slot) in [
            ("batch-rename-preset-save", PRESET_SLOTS[1]),
            ("batch-rename-preset-delete", PRESET_SLOTS[2]),
            ("batch-rename-insert-metadata-name", META_BUTTON_SLOT),
            ("batch-rename-insert-metadata", META_BUTTON_SLOT),
        ] {
            assert_button_fits_in_every_catalog(key, slot.1);
        }
        assert_button_fits_in_every_catalog("batch-rename-execute", BUTTON_WIDTHS[0]);
        assert_button_fits_in_every_catalog("batch-rename-cancel", BUTTON_WIDTHS[1]);
        // Radio buttons and check boxes.
        for (key, slot) in [
            ("batch-rename-mode-fixed", MODE_RADIOS[0]),
            ("batch-rename-mode-wildcard", MODE_RADIOS[1]),
            ("batch-rename-mode-regex", MODE_RADIOS[2]),
            ("batch-rename-pad-target-all", PAD_ROW2_SLOTS[0]),
            ("batch-rename-pad-target-first", PAD_ROW2_SLOTS[1]),
            ("batch-rename-pad-target-last", PAD_ROW2_SLOTS[2]),
            ("batch-rename-pad-target-nth", PAD_ROW2_SLOTS[3]),
            ("batch-rename-case-none", CASE_MODE_RADIOS[0]),
            ("batch-rename-case-upper", CASE_MODE_RADIOS[1]),
            ("batch-rename-case-lower", CASE_MODE_RADIOS[2]),
            ("batch-rename-case-title", CASE_MODE_RADIOS[3]),
            ("batch-rename-pad-enable", PAD_ROW1_SLOTS[0]),
            ("batch-rename-pad-auto", PAD_ROW1_SLOTS[1]),
            // The extension check box shows one of two captions (`ext_check_label`).
            ("batch-rename-include-extension", CHECK_COLUMNS[0]),
            ("batch-rename-replace-extension", CHECK_COLUMNS[0]),
            ("batch-rename-ignore-case", CHECK_COLUMNS[1]),
        ] {
            assert_check_fits_in_every_catalog(key, slot.1);
        }
        // The headers of the preview list keep about 12 px of margin around their text.
        for (key, width) in [
            ("batch-rename-col-old", LIST_COL_WIDTHS[0]),
            ("batch-rename-col-new", LIST_COL_WIDTHS[1]),
            ("batch-rename-col-status", LIST_COL_WIDTHS[2]),
        ] {
            assert_line_fits_in_every_catalog(key, width, 12);
        }
    }

    /// The left label column has enough headroom over the longest text (#967).
    ///
    /// The label's STATIC is by default `SS_LEFT`, i.e. word-wrapping, so when the width is
    /// exceeded the end is not cut off; the whole word is sent to the second line and disappears
    /// outside the frame of height 20 (`Replace with:` becomes only `Replace`). Moreover, the
    /// wrapping decision is stricter than the measured width, and on a real machine (150%) it
    /// wrapped even with a 126px frame and 123px measured. A 20% margin over the measurement is
    /// made an invariant, to leave a safety margin for the next time the text is added.
    #[test]
    fn label_column_has_headroom_for_longest_label() {
        let required = WIDEST_LABEL_PX * 12 / 10;
        assert!(
            LABEL_W >= required,
            "LABEL_W {LABEL_W} lacks a 20% margin ({required}) over the longest label {WIDEST_LABEL_PX}px"
        );
    }

    /// Widening the label column does not change the width of the field column (#967).
    ///
    /// The row slot tables (such as [`OP_RADIOS`]) are relative to `FIELD_X` and all use up
    /// [`FIELD_W`]. Widening only [`LABEL_W`] would shrink `FIELD_W` and require repacking every
    /// row, so the relationship is pinned: [`DIALOG_CLIENT_WIDTH`] is widened by the same amount
    /// to keep `FIELD_W`.
    #[test]
    fn widening_the_label_column_keeps_the_field_column_width() {
        assert_eq!(
            FIELD_W, 590,
            "if FIELD_W changes, the row slot tables must be repacked"
        );
        assert_eq!(FIELD_X + FIELD_W, DIALOG_CLIENT_WIDTH - MARGIN_H);
    }

    /// Enabled/disabled state of the dependent padding controls (#1386). While the stage is
    /// disabled, all are disabled; when enabled, the fixed digits field is usable only while Auto
    /// is off, and the n field only while the target is "Nth".
    ///
    /// Fails when: disabling the stage does not reach the dependent controls / the rules for Auto
    /// and Nth break / the stage's own enable check box is among the dependents, and once cleared
    /// it cannot be turned back on.
    #[test]
    fn pad_controls_follow_enable_auto_and_target() {
        let inputs = |pad_enabled, pad_auto, pad_target| RuleInputs {
            pad_enabled,
            pad_auto,
            pad_target,
            ..RuleInputs::default()
        };
        assert!(!PAD_STAGE_IDS.contains(&ID_PAD_ENABLE_CHECK));
        for pad_auto in [true, false] {
            for target in ALL_PAD_TARGETS {
                let off = inputs(false, pad_auto, target);
                for &ctrl_id in PAD_STAGE_IDS {
                    assert!(
                        !pad_control_enabled(&off, ctrl_id),
                        "{ctrl_id} is usable although the stage is disabled"
                    );
                }
            }
        }
        let on_auto_all = inputs(true, true, NumberTarget::All);
        for &ctrl_id in PAD_STAGE_IDS {
            let expected = ctrl_id != ID_PAD_WIDTH_EDIT && ctrl_id != ID_PAD_NTH_EDIT;
            assert_eq!(pad_control_enabled(&on_auto_all, ctrl_id), expected);
        }
        assert!(pad_control_enabled(
            &inputs(true, false, NumberTarget::All),
            ID_PAD_WIDTH_EDIT
        ));
        assert!(pad_control_enabled(
            &inputs(true, true, NumberTarget::Nth(3)),
            ID_PAD_NTH_EDIT
        ));
        assert!(!pad_control_enabled(
            &inputs(true, true, NumberTarget::Last),
            ID_PAD_NTH_EDIT
        ));
    }

    /// The ListView column widths leave room for the frame and the vertical scroll bar. If they
    /// eat into it, a horizontal scroll bar appears too when the rows exceed the visible area (a
    /// regression from when the dialog width was widened in #938).
    #[test]
    fn list_columns_leave_room_for_scrollbar() {
        let total: i32 = LIST_COL_WIDTHS.iter().sum();
        assert!(
            total + LIST_CHROME_W <= LIST_W,
            "the sum of the column widths {total} exceeds the limit {}",
            LIST_W - LIST_CHROME_W
        );
    }

    /// To prevent a control from being left out of font application, every control is in
    /// `ALL_CONTROL_IDS`.
    #[test]
    fn all_control_ids_cover_every_group() {
        for id_val in PAD_STAGE_IDS
            .iter()
            .chain(META_BUTTON_IDS)
            .chain(TOGGLE_IDS)
            .chain(EDIT_IDS)
            .chain(PRESET_IDS)
            .chain(MODE_RADIO_IDS)
            .chain(CASE_MODE_RADIO_IDS)
            .chain(PAD_TARGET_RADIO_IDS)
        {
            assert!(
                ALL_CONTROL_IDS.contains(id_val),
                "{id_val} is not in ALL_CONTROL_IDS"
            );
        }
    }

    /// The lists of the radio groups match the mapping of `*_ctrl_id` exactly (#1452).
    ///
    /// [`select_radio`] makes the exclusion by **sending `BM_SETCHECK` to every member of the
    /// group**, so an ID left out of the group is not a target of "clear the other selections".
    /// When a preset is called, the previous selection stays and two radio buttons remain lit in a
    /// state where "it is unclear which one is in effect". Conversely, if an extra ID got mixed
    /// into a group, it would go around clearing the check of an unrelated control.
    #[test]
    fn radio_groups_match_ctrl_id_mapping() {
        let cases: [(&[i32], Vec<i32>); 3] = [
            (
                MODE_RADIO_IDS,
                ALL_SEARCH_MODES.into_iter().map(mode_ctrl_id).collect(),
            ),
            (
                CASE_MODE_RADIO_IDS,
                ALL_CASE_CHOICES
                    .into_iter()
                    .map(case_mode_ctrl_id)
                    .collect(),
            ),
            (
                PAD_TARGET_RADIO_IDS,
                ALL_PAD_TARGETS
                    .into_iter()
                    .map(pad_target_ctrl_id)
                    .collect(),
            ),
        ];
        for (group, mapped) in cases {
            let group_set: HashSet<i32> = group.iter().copied().collect();
            let mapped_set: HashSet<i32> = mapped.iter().copied().collect();
            assert_eq!(
                group_set, mapped_set,
                "radio group {group:?} and mapping {mapped:?} disagree"
            );
            assert_eq!(
                group_set.len(),
                group.len(),
                "the group has duplicates: {group:?}"
            );
        }
    }

    // ---- Metadata tokens (#2573) ----

    /// Every string the insert menu inserts is interpreted as a token (so a spelling mismatch does
    /// not produce "inserted but not expanded").
    ///
    /// Fails when: the token spelling of the menu disagrees with the interpretation of
    /// `RenameTemplate` / the format is invalid.
    #[test]
    fn token_menu_items_parse_as_tokens() {
        let menu = token_menu();
        assert_eq!(menu.len(), 19);
        for (label, token) in &menu {
            assert!(!label.is_empty(), "the display name of {token} is empty");
            let template = crate::application::rename_tokens::RenameTemplate::parse(token)
                .unwrap_or_else(|e| panic!("{token} cannot be parsed: {e}"));
            assert!(
                template.has_tokens(),
                "{token} is not interpreted as a token"
            );
        }
        let distinct: HashSet<&str> = menu.iter().map(|(_, t)| *t).collect();
        assert_eq!(distinct.len(), menu.len(), "tokens are duplicated");
        let labels: HashSet<&str> = menu.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels.len(), menu.len(), "display names are duplicated");
        // The date taken as year-month-day_hour-minute is inserted in the form with a format.
        assert!(menu.iter().any(|(_, t)| *t == "{taken:%Y-%m-%d_%H%M}"));
        // The item itself (#1386).
        for t in ["{name}", "{name:1..8}", "{ext}", "{counter}", "{counter:x}"] {
            assert!(menu.iter().any(|(_, m)| *m == t), "{t} is not in the menu");
        }
        // Dates and location (#1370).
        for t in [
            "{created}",
            "{created:%Y-%m-%d}",
            "{modified}",
            "{modified:%Y-%m-%d}",
            "{parent}",
            "{grandparent}",
        ] {
            assert!(menu.iter().any(|(_, m)| *m == t), "{t} is not in the menu");
        }
    }

    #[test]
    fn ext_check_label_warns_when_template_drops_name() {
        crate::tests::i18n::init_i18n();
        let label = |template: &str| {
            ext_check_label(&RuleInputs {
                template: template.to_string(),
                ..RuleInputs::default()
            })
        };
        let replace = crate::fl!("batch-rename-replace-extension");
        let include = crate::fl!("batch-rename-include-extension");
        assert_ne!(replace, include);
        for t in ["{counter}", "photo_{counter}"] {
            assert_eq!(label(t), replace, "{t}");
        }
        for t in [
            "{name}",
            "",
            "{counter}_{name}",
            "{counter}{ext}",
            "{counter:+}",
        ] {
            assert_eq!(label(t), include, "{t}");
        }
    }

    /// The access keys of the insert buttons of the name row and the replacement row collide
    /// neither with each other nor with the other access keys of the dialog (the 3 search modes
    /// and execute) (checked in the current language).
    #[test]
    fn meta_button_access_keys_do_not_collide() {
        crate::tests::i18n::init_i18n();
        let key = |text: String| {
            let at = text
                .find('&')
                .unwrap_or_else(|| panic!("{text} has no access key"));
            text[at + 1..]
                .chars()
                .next()
                .unwrap()
                .to_lowercase()
                .to_string()
        };
        let keys = [
            key(crate::fl!("batch-rename-insert-metadata-name")),
            key(crate::fl!("batch-rename-insert-metadata")),
            key(crate::fl!("batch-rename-mode-fixed")),
            key(crate::fl!("batch-rename-mode-wildcard")),
            key(crate::fl!("batch-rename-mode-regex")),
            key(crate::fl!("batch-rename-execute")),
        ];
        let unique: HashSet<&String> = keys.iter().collect();
        assert_eq!(
            unique.len(),
            keys.len(),
            "access keys are duplicated: {keys:?}"
        );
    }

    /// An insert button inserts into **the field of its own row** (name row → name field,
    /// replacement row → replacement field).
    ///
    /// Fails when: the button-to-field correspondence is swapped, or it goes into a field that is
    /// not an insertion target such as the find field / a button with no correspondence is in
    /// `META_BUTTON_IDS` / the destination is not in the list of input fields (the fields whose
    /// `EN_CHANGE` updates the preview).
    #[test]
    fn meta_buttons_insert_into_own_row() {
        assert_eq!(meta_button_target(ID_NAME_META_BUTTON), Some(ID_NAME_EDIT));
        assert_eq!(
            meta_button_target(ID_REPLACE_META_BUTTON),
            Some(ID_REPLACE_EDIT)
        );
        assert_eq!(meta_button_target(ID_SEARCH_EDIT), None);
        let targets: Vec<i32> = META_BUTTON_IDS
            .iter()
            .map(|&button| {
                meta_button_target(button)
                    .unwrap_or_else(|| panic!("button {button} has no destination"))
            })
            .collect();
        for target in &targets {
            assert!(
                EDIT_IDS.contains(target),
                "{target} is not in the list of input fields"
            );
        }
        let unique: HashSet<i32> = targets.iter().copied().collect();
        assert_eq!(
            unique.len(),
            targets.len(),
            "the two buttons insert into the same field"
        );
    }

    /// A format error is distinguished from a regular expression error, and is picked up from
    /// both the name template and the replacement string.
    #[test]
    fn invalid_date_format_is_reported_as_such() {
        let bad = "{taken:%Q}";
        let template = RuleInputs {
            template: bad.to_string(),
            ..RuleInputs::default()
        };
        let replace = RuleInputs {
            search: "a".to_string(),
            replace: bad.to_string(),
            ..RuleInputs::default()
        };
        for inputs in [template, replace] {
            match build(&inputs, &["a.txt"], ExtensionScope::Stem) {
                Err(RuleError::InvalidDateFormat(fmt)) => assert_eq!(fmt, "%Q"),
                Err(other) => panic!("the format error became {other:?}"),
                Ok(_) => panic!("an invalid format did not become an error"),
            }
        }
        // The text differs per kind (in a test where the catalog is not loaded the key name is
        // returned, so what is checked is the difference of the keys).
        let a = RuleError::InvalidDateFormat("%Q".to_string()).summary();
        let b = RuleError::Pattern("%Q".to_string()).summary();
        assert_ne!(a, b);
    }

    /// A specification error of `{counter}` / `{name}` is reported as a dedicated kind, with
    /// different text as well (#1386).
    ///
    /// Fails when: the specification error turns into `Pattern` (the text of the search pattern) /
    /// the summary does not become the text of `batch-rename-invalid-token`. A token inside the
    /// replacement string is picked up too.
    #[test]
    fn invalid_token_is_reported_as_such() {
        crate::tests::i18n::init_i18n();
        let bad = "{counter:+}";
        let template = RuleInputs {
            template: bad.to_string(),
            ..RuleInputs::default()
        };
        let replace = RuleInputs {
            search: "a".to_string(),
            replace: bad.to_string(),
            ..RuleInputs::default()
        };
        for inputs in [template, replace] {
            match build(&inputs, &["a.txt"], ExtensionScope::Stem) {
                Err(RuleError::InvalidToken(token)) => assert_eq!(token, bad),
                Err(other) => panic!("the specification error became {other:?}"),
                Ok(_) => panic!("an invalid token did not become an error"),
            }
        }
        let summary = RuleError::InvalidToken(bad.to_string()).summary();
        assert_eq!(
            summary,
            crate::fl!("batch-rename-invalid-token", token = bad)
        );
        assert!(summary.contains(bad));
        assert_ne!(summary, RuleError::Pattern(bad.to_string()).summary());
        assert_ne!(
            summary,
            RuleError::InvalidDateFormat(bad.to_string()).summary()
        );
    }

    /// Reading starts only once, the first time the rule comes to use a token.
    ///
    /// Fails when: it starts without a token (I/O runs) / it starts again after it has started
    /// (double reading).
    #[test]
    fn scan_starts_only_when_tokens_used() {
        let running = |times| ScanState::Running { times };
        let done = |times| ScanState::Done {
            facts: vec![],
            times,
        };
        assert_eq!(scan_to_start(false, false, &ScanState::NotStarted), None);
        assert_eq!(
            scan_to_start(true, false, &ScanState::NotStarted),
            Some(false)
        );
        assert_eq!(scan_to_start(true, false, &running(false)), None);
        assert_eq!(scan_to_start(true, false, &done(false)), None);
        // Even if the token is deleted after it started, it does not start again.
        assert_eq!(scan_to_start(false, false, &running(false)), None);
        assert_eq!(scan_to_start(false, false, &done(true)), None);
    }

    /// The dates are read only when a date token is used (#1370). If a date token is added after
    /// reading finished with metadata only, it is re-read once more including the dates.
    ///
    /// Fails when: it reads the dates with only a metadata token (a round trip per item on the
    /// cloud) / a date token added later is not re-read and all items are skipped / the re-read is
    /// repeated.
    #[test]
    fn timestamps_are_read_only_for_date_tokens() {
        assert_eq!(
            scan_to_start(true, true, &ScanState::NotStarted),
            Some(true)
        );
        let without = ScanState::Done {
            facts: vec![ItemFacts::default()],
            times: false,
        };
        assert_eq!(scan_to_start(true, true, &without), Some(true));
        assert!(matches!(scan_lookup(&without, 0, true), Scanned::Pending));
        assert!(matches!(
            scan_lookup(&without, 0, false),
            Scanned::Ready(Some(_))
        ));
        // It does not start during or after the re-read.
        assert_eq!(
            scan_to_start(true, true, &ScanState::Running { times: true }),
            None
        );
        let with = ScanState::Done {
            facts: vec![ItemFacts::default()],
            times: true,
        };
        assert_eq!(scan_to_start(true, true, &with), None);
        assert!(matches!(
            scan_lookup(&with, 0, true),
            Scanned::Ready(Some(_))
        ));
    }

    /// `Pending` until reading finishes, and once finished the value per item (`Ready(None)` when
    /// out of range).
    #[test]
    fn scan_lookup_is_pending_until_done() {
        let facts = ItemFacts {
            metadata: Some(Arc::new(ItemMetadata {
                title: Some("t".to_string()),
                ..ItemMetadata::default()
            })),
            ..ItemFacts::default()
        };
        assert!(matches!(
            scan_lookup(&ScanState::NotStarted, 0, false),
            Scanned::Pending
        ));
        assert!(matches!(
            scan_lookup(&ScanState::Running { times: false }, 0, false),
            Scanned::Pending
        ));
        let done = ScanState::Done {
            facts: vec![facts, ItemFacts::default()],
            times: false,
        };
        assert!(matches!(
            scan_lookup(&done, 0, false),
            Scanned::Ready(Some(f))
                if f.metadata.as_ref().and_then(|m| m.title.as_deref()) == Some("t")
        ));
        assert!(matches!(
            scan_lookup(&done, 1, false),
            Scanned::Ready(Some(f)) if f.metadata.is_none()
        ));
        // Out of range means no value (making it Pending would make execution impossible forever).
        assert!(matches!(scan_lookup(&done, 9, false), Scanned::Ready(None)));
    }

    fn local_fs() -> LocalFileSystem {
        LocalFileSystem::new()
    }

    /// Fails when: it does not read the dates / it makes the date of a folder no value / it does
    /// not read the dates when there is no resolver (a rule with only `{modified}` would skip all
    /// items).
    #[test]
    fn scan_items_reads_timestamps_for_files_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let file = dir.path().join("a.jpg");
        std::fs::write(&file, b"x").unwrap();
        let items = vec![
            (sub.clone(), "sub".to_string()),
            (file.clone(), "a.jpg".to_string()),
            (dir.path().join("missing"), "missing".to_string()),
        ];
        let fs = local_fs();
        let results = scan_items(&items, None, Some(&fs), &AtomicBool::new(false)).unwrap();
        for (i, path) in [sub, file].iter().enumerate() {
            let want = std::fs::metadata(path).unwrap();
            assert_eq!(results[i].1.modified, want.modified().ok(), "{path:?}");
            assert_eq!(results[i].1.created, want.created().ok(), "{path:?}");
            assert!(results[i].1.metadata.is_none());
        }
        assert_eq!(
            results[2].1,
            ItemFacts::default(),
            "a path with no real entity has no value"
        );

        // A round that is not given `fs` (metadata tokens only) does not read the dates.
        let without = scan_items(&items, None, None, &AtomicBool::new(false)).unwrap();
        assert!(without.iter().all(|(_, f)| *f == ItemFacts::default()));
    }

    /// Fails when: a virtual path is named from the parent of the path (`gdrive:` is returned for
    /// `gdrive://{id}`), or the parent of a real path is missed.
    #[test]
    fn folder_names_only_for_real_paths() {
        assert_eq!(
            item_folder_names(Path::new(r"C:\Photos\Trip\a.jpg")),
            (Some("Trip".into()), Some("Photos".into()))
        );
        assert_eq!(
            item_folder_names(Path::new(r"\\nas\share\Trip\a.jpg")),
            (Some("Trip".into()), None)
        );
        // Even for a real path containing an abnormal name the shell cannot point to, the folder
        // names can be built.
        assert_eq!(
            item_folder_names(Path::new(r"C:\data\AUX\x.jpg")),
            (Some("AUX".into()), Some("data".into()))
        );
        for virtual_path in ["gdrive://abc123", "sftp://host/dir/a.jpg", "https://x/y/z"] {
            assert_eq!(
                item_folder_names(Path::new(virtual_path)),
                (None, None),
                "{virtual_path}"
            );
        }
    }

    /// A resolver that counts the number of queries and the items handed to it.
    struct CountingResolver {
        calls: std::sync::Mutex<Vec<(usize, PathBuf, RoleKind)>>,
    }

    impl CountingResolver {
        fn new() -> Self {
            Self {
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl RoleResolver for CountingResolver {
        fn resolve(
            &self,
            item: &RoleItem,
            kind: RoleKind,
        ) -> Result<RoleValue, crate::domain::error::AppError> {
            self.calls
                .lock()
                .unwrap()
                .push((item.index, item.path.clone(), kind));
            Ok(RoleValue::Metadata(Some(Arc::new(ItemMetadata {
                title: Some(item.name.clone()),
                ..ItemMetadata::default()
            }))))
        }
    }

    /// Queries each item once as `Metadata`, and does not query even once if already canceled.
    ///
    /// Fails when: it skips an item / reads twice / asks with a kind other than `Metadata` / does
    /// not look at the cancellation.
    #[test]
    fn scan_items_reads_each_item_once_and_honors_cancel() {
        let items = items(&["a.jpg", "b.jpg", "c.jpg"]);
        let resolver = CountingResolver::new();
        let cancel = AtomicBool::new(false);

        let results = scan_items(&items, Some(&resolver), None, &cancel).expect("was not canceled");

        let calls = resolver.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3);
        for (i, (index, path, kind)) in calls.iter().enumerate() {
            assert_eq!(*index, i);
            assert_eq!(path, &items[i].0);
            assert_eq!(*kind, RoleKind::Metadata);
        }
        assert_eq!(results.len(), 3);
        assert_eq!(results[1].0, items[1].0);
        assert_eq!(
            results[1]
                .1
                .metadata
                .as_ref()
                .and_then(|m| m.title.as_deref()),
            Some("b.jpg")
        );

        // Already canceled: reads nothing and returns no result.
        let cancelled = CountingResolver::new();
        assert!(scan_items(&items, Some(&cancelled), None, &AtomicBool::new(true)).is_none());
        assert!(cancelled.calls.lock().unwrap().is_empty());
    }

    /// A folder that really exists is queried as `Directory` (the resolver gives no value without
    /// opening the property store). A file and a path with no real entity are `File`.
    ///
    /// Fails when: the kind is fixed to `File` (the property store runs for folders too).
    #[test]
    fn scan_items_passes_directory_type_for_real_folders() {
        struct TypeRecorder(std::sync::Mutex<Vec<FileType>>);
        impl RoleResolver for TypeRecorder {
            fn resolve(
                &self,
                item: &RoleItem,
                _kind: RoleKind,
            ) -> Result<RoleValue, crate::domain::error::AppError> {
                self.0.lock().unwrap().push(item.file_type);
                Ok(RoleValue::Metadata(None))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let file = dir.path().join("a.jpg");
        std::fs::write(&file, b"x").unwrap();
        let items = vec![
            (sub, "sub".to_string()),
            (file, "a.jpg".to_string()),
            (dir.path().join("missing"), "missing".to_string()),
        ];
        let recorder = TypeRecorder(std::sync::Mutex::new(Vec::new()));
        // Both the round that does not read the dates (the kind is looked at with `std::fs`) and
        // the round that does (looked at with `fs.get_item`).
        let fs = local_fs();
        for fs in [None, Some(&fs as &dyn FileSystem)] {
            recorder.0.lock().unwrap().clear();
            scan_items(&items, Some(&recorder), fs, &AtomicBool::new(false)).unwrap();
            assert_eq!(
                *recorder.0.lock().unwrap(),
                vec![FileType::Directory, FileType::File, FileType::File]
            );
        }
    }

    /// If canceled midway, it reads nothing from that item on and returns no result.
    #[test]
    fn scan_items_stops_when_cancelled_midway() {
        struct CancelAfterFirst {
            cancel: Arc<AtomicBool>,
            calls: std::sync::atomic::AtomicUsize,
        }
        impl RoleResolver for CancelAfterFirst {
            fn resolve(
                &self,
                _item: &RoleItem,
                _kind: RoleKind,
            ) -> Result<RoleValue, crate::domain::error::AppError> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                self.cancel.store(true, Ordering::Relaxed);
                Ok(RoleValue::Metadata(None))
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let resolver = CancelAfterFirst {
            cancel: Arc::clone(&cancel),
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let result = scan_items(&items(&["a", "b", "c"]), Some(&resolver), None, &cancel);
        assert!(result.is_none());
        assert_eq!(resolver.calls.load(Ordering::Relaxed), 1);
    }

    /// A result whose source path does not match the item is not applied (it is not used as the
    /// value of another item).
    ///
    /// Fails when: the result is matched by index alone and the path mismatch is ignored.
    #[test]
    fn scan_result_ignored_on_path_mismatch() {
        let items = items(&["a.jpg", "b.jpg", "c.jpg"]);
        let meta = |t: &str| ItemFacts {
            metadata: Some(Arc::new(ItemMetadata {
                title: Some(t.to_string()),
                ..ItemMetadata::default()
            })),
            ..ItemFacts::default()
        };
        let title = |f: &ItemFacts| f.metadata.as_ref().and_then(|m| m.title.clone());
        let results: ScanResults = vec![
            (items[0].0.clone(), meta("a")),
            // The 2nd is the result of a different path (a stale result from after the items were
            // swapped).
            (PathBuf::from("C:\\d\\other.jpg"), meta("other")),
            (items[2].0.clone(), meta("c")),
        ];
        let aligned = align_scan_results(&items, results);
        assert_eq!(aligned.len(), 3);
        assert_eq!(title(&aligned[0]).as_deref(), Some("a"));
        assert_eq!(
            aligned[1],
            ItemFacts::default(),
            "a result with a mismatched path was applied"
        );
        assert_eq!(title(&aligned[2]).as_deref(), Some("c"));

        // Even when the results are shorter than the items, the missing ones have no value.
        let short = align_scan_results(&items, vec![(items[0].0.clone(), meta("a"))]);
        assert_eq!(short.len(), 3);
        assert!(short[1] == ItemFacts::default() && short[2] == ItemFacts::default());
    }

    /// The hand-over slot becomes empty when taken from (the same result is not applied twice).
    #[test]
    fn scan_slot_is_emptied_by_take() {
        let slot = ScanSlot::default();
        assert!(take_scan_result(&slot).is_none());
        *slot.lock().unwrap() = Some(vec![(PathBuf::from("C:\\d\\a"), ItemFacts::default())]);
        assert!(take_scan_result(&slot).is_some());
        assert!(take_scan_result(&slot).is_none());
    }

    /// When the state is dropped (the dialog closes), the cancellation is set.
    #[test]
    fn dropping_dialog_state_cancels_the_scan() {
        let flag = Arc::new(AtomicBool::new(false));
        let guard = CancelOnDrop(Arc::clone(&flag));
        assert!(!flag.load(Ordering::Relaxed));
        drop(guard);
        assert!(flag.load(Ordering::Relaxed));
    }

    // ---- Fallback of numeric input (#937) ----

    #[test]
    fn parse_bounded_falls_back_on_empty_input() {
        // Even if the field becomes empty mid-input, it keeps working with the default.
        assert_eq!(parse_bounded("", 5, 100), 5);
        assert_eq!(parse_bounded("   ", 5, 100), 5);
    }

    #[test]
    fn parse_bounded_clamps_to_max() {
        assert_eq!(parse_bounded("7", 1, 12), 7);
        assert_eq!(parse_bounded("99", 1, 12), 12);
        // Input with more digits than `u64` can hold is also rounded to the upper limit (it must
        // not panic).
        assert_eq!(parse_bounded("999999999999999999999999", 1, 12), 12);
    }

    #[test]
    fn parse_bounded_uses_default_for_non_numeric() {
        assert_eq!(parse_bounded("abc", 3, 12), 3);
    }

    // ---- Building the composed rule (#937 / #1386) ----

    /// Builds the composed rule under the condition that there is no value lookup (the tokens are
    /// only the item itself).
    fn build(
        inputs: &RuleInputs,
        names: &[&str],
        scope: ExtensionScope,
    ) -> Result<ComposedRule, RuleError> {
        inputs.build_rule(&items(names), scope, &|_| TokenLookup::EMPTY)
    }

    /// The new name of each item (including the extension) after passing the composed rule through
    /// to `build_plan`.
    fn new_names(inputs: &RuleInputs, names: &[&str], scope: ExtensionScope) -> Vec<String> {
        plan_for(inputs, names, scope)
            .entries
            .into_iter()
            .map(|e| e.new_name)
            .collect()
    }

    fn plan_for(inputs: &RuleInputs, names: &[&str], scope: ExtensionScope) -> RenamePlan {
        let items = items(names);
        let rule = inputs
            .build_rule(&items, scope, &|_| TokenLookup::EMPTY)
            .expect("valid rule");
        build_plan(
            &items,
            &rule,
            scope,
            &NameEquivalence::IgnoreCase,
            |_| false,
            &|_| TokenLookup::EMPTY,
        )
    }

    #[test]
    fn build_rule_replace_uses_search_mode() {
        // In the replacement stage, the search mode of #936 takes effect as it is.
        let inputs = RuleInputs {
            mode: SearchMode::Wildcard,
            search: "img*".to_string(),
            replace: "photo*".to_string(),
            ..RuleInputs::default()
        };
        let rule = build(&inputs, &["img1.txt"], ExtensionScope::Stem).expect("valid pattern");
        assert_eq!(rule.apply("img1", 0), "photo1");
    }

    /// An invalid regular expression is returned as a message.
    #[test]
    fn build_rule_reports_invalid_regex() {
        let inputs = RuleInputs {
            mode: SearchMode::Regex,
            search: "(".to_string(),
            ..RuleInputs::default()
        };
        // `ComposedRule` is not `Debug`, so `expect_err` cannot be used.
        match build(&inputs, &["a.txt"], ExtensionScope::Stem) {
            Ok(_) => panic!("an invalid regular expression did not become an error"),
            Err(RuleError::Pattern(message)) => {
                assert!(!message.is_empty(), "the error message is empty")
            }
            Err(other) => panic!("the regular expression error became {other:?}"),
        }
    }

    /// The counter is applied by `{counter}` of the name template, and the defaults of the counter
    /// row (start, step, digits) take effect.
    #[test]
    fn build_rule_sequence_composes_number() {
        let inputs = RuleInputs {
            template: "photo_{counter}".to_string(),
            seq_start: 1,
            seq_step: 1,
            seq_width: 3,
            ..RuleInputs::default()
        };
        assert_eq!(
            new_names(&inputs, &["a.jpg", "b.jpg"], ExtensionScope::Stem),
            ["photo_001.jpg", "photo_002.jpg"]
        );
        let stepped = RuleInputs {
            seq_start: 10,
            seq_step: 5,
            seq_width: 1,
            ..inputs
        };
        assert_eq!(
            new_names(&stepped, &["a.jpg", "b.jpg"], ExtensionScope::Stem),
            ["photo_10.jpg", "photo_15.jpg"]
        );
    }

    /// The stages are applied **together** in a fixed order: name template → replacement →
    /// padding → case conversion.
    ///
    /// Fails when: the stages become exclusive / the order is swapped (the replacement does not
    /// see the result of the name template, the padding does not see the result of the
    /// replacement, the case conversion is not last).
    #[test]
    fn build_rule_applies_all_stages_in_fixed_order() {
        let inputs = RuleInputs {
            template: "{name}_x{counter}".to_string(),
            seq_width: 1,
            search: "x".to_string(),
            replace: "y".to_string(),
            pad_enabled: true,
            pad_auto: false,
            pad_width: 3,
            pad_target: NumberTarget::Last,
            case_mode: Some(CaseMode::Upper),
            ..RuleInputs::default()
        };
        // a → a_x1 (template) → a_y1 (replacement) → a_y001 (padding; the last number) → A_Y001
        // (uppercase).
        assert_eq!(
            new_names(&inputs, &["a.txt"], ExtensionScope::Stem),
            ["A_Y001.txt"]
        );
    }

    #[test]
    fn build_rule_pad_auto_uses_batch_max_width() {
        // Auto: the batch is img1 / img10, so width 2 is chosen.
        let inputs = RuleInputs {
            pad_enabled: true,
            pad_auto: true,
            pad_width: 5, // ignored while Auto is on
            pad_target: NumberTarget::All,
            ..RuleInputs::default()
        };
        let rule =
            build(&inputs, &["img1.jpg", "img10.jpg"], ExtensionScope::Stem).expect("no pattern");
        assert_eq!(rule.apply("img1", 0), "img01");
    }

    /// The auto padding decides the width from the names after the name template is applied
    /// (#1386).
    ///
    /// Fails when: the padding width is decided from the original names (missing the digits that
    /// the counter added).
    #[test]
    fn build_rule_pad_auto_sees_template_output() {
        let inputs = RuleInputs {
            template: "{counter}".to_string(),
            seq_start: 9,
            seq_width: 0,
            pad_enabled: true,
            pad_auto: true,
            pad_target: NumberTarget::All,
            ..RuleInputs::default()
        };
        // The original names (a / b) have no number, but after the template they are 9 / 10, so
        // the width is 2.
        assert_eq!(
            new_names(&inputs, &["a.txt", "b.txt"], ExtensionScope::Stem),
            ["09.txt", "10.txt"]
        );
    }

    #[test]
    fn build_rule_pad_manual_uses_specified_width() {
        let inputs = RuleInputs {
            pad_enabled: true,
            pad_auto: false,
            pad_width: 4,
            pad_target: NumberTarget::All,
            ..RuleInputs::default()
        };
        let rule =
            build(&inputs, &["img1.jpg", "img10.jpg"], ExtensionScope::Stem).expect("no pattern");
        assert_eq!(rule.apply("img1", 0), "img0001");
    }

    #[test]
    fn build_rule_pad_honors_target() {
        let inputs = RuleInputs {
            pad_enabled: true,
            pad_auto: false,
            pad_width: 3,
            pad_target: NumberTarget::Last,
            ..RuleInputs::default()
        };
        let rule = build(&inputs, &["a1b2.txt"], ExtensionScope::Stem).expect("no pattern");
        assert_eq!(rule.apply("a1b2", 0), "a1b002");
    }

    /// If the padding stage is disabled, the names do not change even if Auto, the fixed digits or
    /// the target is changed (#1386).
    ///
    /// Fails when: the padding is applied without looking at `pad_enabled`.
    #[test]
    fn pad_disabled_ignores_pad_settings() {
        let names = ["img1.jpg", "img10.jpg", "a1b2.txt"];
        let base = new_names(&RuleInputs::default(), &names, ExtensionScope::Stem);
        assert_eq!(base, names);
        for pad_auto in [true, false] {
            for pad_target in ALL_PAD_TARGETS {
                let inputs = RuleInputs {
                    pad_enabled: false,
                    pad_auto,
                    pad_width: 9,
                    pad_target,
                    ..RuleInputs::default()
                };
                assert_eq!(
                    new_names(&inputs, &names, ExtensionScope::Stem),
                    base,
                    "auto={pad_auto} target={pad_target:?}"
                );
            }
        }
    }

    /// The case conversion becomes the rule exactly as the chosen kind, and `None` changes nothing
    /// (#938).
    #[test]
    fn build_rule_case_applies_selected_mode() {
        let cases = [
            (Some(CaseMode::Upper), "MY FILE"),
            (Some(CaseMode::Lower), "my file"),
            (Some(CaseMode::Title), "My File"),
            (None, "My fILE"),
        ];
        for (mode, expected) in cases {
            let inputs = RuleInputs {
                case_mode: mode,
                ..RuleInputs::default()
            };
            let rule = build(&inputs, &["My fILE.txt"], ExtensionScope::Stem).expect("no pattern");
            assert_eq!(rule.apply("My fILE", 0), expected, "{mode:?}");
        }
    }

    /// With the default input, every item is `Unchanged`. Right after the dialog is opened, nothing
    /// is renamed.
    ///
    /// Fails when: the default of one of the stages (name template, replacement, padding, case
    /// conversion) changes a name.
    #[test]
    fn default_inputs_are_identity() {
        let names = [
            "a.txt",
            "Photo.JPG",
            "README",
            "archive.tar.gz",
            "MiXeD.Name.Txt",
            "img001.png",
        ];
        for scope in ALL_SCOPES {
            let plan = plan_for(&RuleInputs::default(), &names, scope);
            assert_eq!(plan.entries.len(), names.len());
            for entry in &plan.entries {
                assert_eq!(
                    entry.status,
                    EntryStatus::Unchanged,
                    "{scope:?}: {} → {}",
                    entry.old_name,
                    entry.new_name
                );
            }
        }
    }

    // ---- Named presets (#1452 / #1386) ----

    /// Every choice round-trips through its settings key.
    ///
    /// If the key is forgotten when a variant is added, only that choice cannot be saved in the
    /// preset and falls to the default (it looks saved, but calling it brings back a different
    /// setting). The writing side, which has a `match`, fails the build, but **the converting
    /// side is a string comparison and does not fail**, so all the variants are lined up and the
    /// round trip is checked.
    #[test]
    fn preset_config_keys_round_trip() {
        for mode in ALL_SEARCH_MODES {
            assert_eq!(
                search_mode_from_config_key(search_mode_config_key(mode)),
                Some(mode),
                "{mode:?}"
            );
        }
        for mode in ALL_CASE_CHOICES {
            assert_eq!(
                case_mode_from_config_key(case_mode_config_key(mode)),
                Some(mode),
                "{mode:?}"
            );
        }
        for scope in ALL_SCOPES {
            assert_eq!(
                scope_from_config_key(scope_config_key(scope)),
                Some(scope),
                "{scope:?}"
            );
        }
        for target in ALL_PAD_TARGETS {
            // n is a separate field, so the representative value (1) accompanies the key round
            // trip.
            assert_eq!(
                pad_target_from_config_key(pad_target_config_key(target), 1),
                Some(target),
                "{target:?}"
            );
        }
        // "Unchanged" is saved as `"none"` and distinguished from an unknown spelling.
        assert_eq!(case_mode_config_key(None), "none");
        assert_eq!(case_mode_from_config_key("none"), Some(None));
        assert_eq!(case_mode_from_config_key("SHOUT"), None);
    }

    /// The keys of the choices do not collide with each other (the same spelling does not point to
    /// two choices).
    #[test]
    fn preset_config_keys_are_distinct_within_each_group() {
        let groups: [Vec<&'static str>; 4] = [
            ALL_SEARCH_MODES
                .into_iter()
                .map(search_mode_config_key)
                .collect(),
            ALL_CASE_CHOICES
                .into_iter()
                .map(case_mode_config_key)
                .collect(),
            ALL_SCOPES.into_iter().map(scope_config_key).collect(),
            ALL_PAD_TARGETS
                .into_iter()
                .map(pad_target_config_key)
                .collect(),
        ];
        for keys in groups {
            let unique: HashSet<&str> = keys.iter().copied().collect();
            assert_eq!(unique.len(), keys.len(), "keys are duplicated: {keys:?}");
        }
    }

    /// A whole input with every field set to something other than the default.
    fn non_default_inputs() -> RuleInputs {
        RuleInputs {
            template: "{parent}_{name:1..4}_{counter}".to_string(),
            search: "a(b".to_string(),
            replace: "${1}x".to_string(),
            mode: SearchMode::Regex,
            ignore_case: true,
            seq_start: 7,
            seq_step: 3,
            seq_width: 5,
            pad_enabled: true,
            pad_auto: false,
            pad_width: 4,
            pad_target: NumberTarget::Nth(9),
            case_mode: Some(CaseMode::Title),
        }
    }

    /// A whole input with every field filled comes back as it is through save → call (the new
    /// format).
    ///
    /// **Do not compare only the fields relevant to each stage.** Every value the user filled in
    /// while switching between stages is part of the contents of that preset, and it is as
    /// expected that all of them come back when it is called. "Unchanged" of the case conversion
    /// and enabled/disabled of the padding are also round-tripped with both values.
    #[test]
    fn new_preset_round_trips_all_inputs() {
        for case_mode in ALL_CASE_CHOICES {
            for pad_enabled in [false, true] {
                let inputs = RuleInputs {
                    case_mode,
                    pad_enabled,
                    ..non_default_inputs()
                };
                for scope in ALL_SCOPES {
                    let preset = inputs.to_preset("p", scope);
                    assert_eq!(preset.name.as_deref(), Some("p"));
                    let (restored, restored_scope) = RuleInputs::from_preset(&preset);
                    assert_eq!(
                        restored, inputs,
                        "{case_mode:?} / {pad_enabled} / {scope:?}"
                    );
                    assert_eq!(restored_scope, scope);
                }
            }
        }
    }

    /// Saving in the new format does not write the keys of the old format and writes
    /// `name_template`.
    ///
    /// Fails when: `operation` / `seq_prefix` / `seq_suffix` are written back (reading would then
    /// run the old-format conversion and make the stages exclusive) / `name_template` is not
    /// written (it is read as the old format).
    #[test]
    fn new_preset_omits_legacy_keys() {
        let preset = non_default_inputs().to_preset("p", ExtensionScope::Stem);
        assert_eq!(preset.operation, None);
        assert_eq!(preset.seq_prefix, None);
        assert_eq!(preset.seq_suffix, None);
        assert_eq!(
            preset.name_template.as_deref(),
            Some("{parent}_{name:1..4}_{counter}")
        );
        // Even an empty template is written as "present" (so that it is not converted as the old
        // format).
        let empty = RuleInputs {
            template: String::new(),
            ..RuleInputs::default()
        };
        assert_eq!(
            empty.to_preset("p", ExtensionScope::Stem).name_template,
            Some(String::new())
        );
    }

    /// "Unchanged" of the case conversion is saved as `"none"` and becomes `None` when read back.
    #[test]
    fn case_none_round_trips() {
        let inputs = RuleInputs {
            case_mode: None,
            ..non_default_inputs()
        };
        let preset = inputs.to_preset("p", ExtensionScope::Stem);
        assert_eq!(preset.case_mode.as_deref(), Some("none"));
        assert_eq!(RuleInputs::from_preset(&preset).0.case_mode, None);
    }

    /// A registration of the old format (without `name_template`). For any operation, it is put
    /// in a state where values saved for the other operations are present, to check that **only
    /// the stage of the chosen operation** is enabled.
    fn legacy_preset(operation: &str) -> BatchRenamePresetConfig {
        BatchRenamePresetConfig {
            name: Some("old".to_string()),
            operation: Some(operation.to_string()),
            search: Some("x".to_string()),
            replace: Some("y".to_string()),
            search_mode: Some("fixed".to_string()),
            seq_prefix: Some("photo_".to_string()),
            seq_suffix: Some(String::new()),
            seq_start: Some(1),
            seq_step: Some(1),
            seq_width: Some(3),
            pad_auto: Some(false),
            pad_width: Some(4),
            pad_target: Some("all".to_string()),
            case_mode: Some("lower".to_string()),
            ..BatchRenamePresetConfig::default()
        }
    }

    fn legacy_inputs(operation: &str) -> RuleInputs {
        RuleInputs::from_preset(&legacy_preset(operation)).0
    }

    /// Old-format replacement: only the replacement stage is enabled. The saved padding width and
    /// kind of case conversion have no effect.
    #[test]
    fn legacy_preset_replace_enables_only_replace() {
        let inputs = legacy_inputs("replace");
        assert_eq!(inputs.template, DEFAULT_NAME_TEMPLATE);
        assert_eq!(inputs.search, "x");
        assert_eq!(inputs.replace, "y");
        assert!(!inputs.pad_enabled);
        assert_eq!(inputs.case_mode, None);
        // Neither lowercasing nor padding is applied, and only x→y happens.
        assert_eq!(
            new_names(&inputs, &["Xx1.txt"], ExtensionScope::Stem),
            ["Xy1.txt"]
        );
        // A registration with no operation and an unknown operation are also read as replacement.
        for preset in [
            BatchRenamePresetConfig {
                operation: None,
                ..legacy_preset("replace")
            },
            legacy_preset("teleport"),
        ] {
            let (inputs, _) = RuleInputs::from_preset(&preset);
            assert_eq!(inputs.template, DEFAULT_NAME_TEMPLATE);
            assert_eq!(inputs.search, "x");
            assert!(!inputs.pad_enabled && inputs.case_mode.is_none());
        }
    }

    /// Old-format counter: it becomes a name template of `prefix + {counter} + suffix`, and the
    /// saved find string and kind of case conversion have no effect.
    #[test]
    fn legacy_preset_sequence_becomes_counter_template() {
        let inputs = legacy_inputs("sequence");
        assert_eq!(inputs.template, "photo_{counter}");
        assert_eq!(inputs.search, "");
        assert!(!inputs.pad_enabled);
        assert_eq!(inputs.case_mode, None);
        assert_eq!(inputs.seq_width, 3);
        // Neither the find "x" nor lowercasing is applied, and the names are the same as the old
        // counter.
        assert_eq!(
            new_names(&inputs, &["IMG_x.JPG", "B.JPG"], ExtensionScope::Stem),
            ["photo_001.JPG", "photo_002.JPG"]
        );
        // The suffix is composed too.
        let preset = BatchRenamePresetConfig {
            seq_suffix: Some("_raw".to_string()),
            ..legacy_preset("sequence")
        };
        assert_eq!(
            RuleInputs::from_preset(&preset).0.template,
            "photo_{counter}_raw"
        );
        // Without a prefix and suffix, only `{counter}`.
        let bare = BatchRenamePresetConfig {
            seq_prefix: None,
            seq_suffix: None,
            ..legacy_preset("sequence")
        };
        assert_eq!(RuleInputs::from_preset(&bare).0.template, "{counter}");
    }

    /// Old-format padding: only the padding stage is enabled. The saved width and target are used
    /// as they are, and the find string and kind of case conversion have no effect.
    #[test]
    fn legacy_preset_pad_enables_only_pad() {
        let inputs = legacy_inputs("pad");
        assert_eq!(inputs.template, DEFAULT_NAME_TEMPLATE);
        assert_eq!(inputs.search, "");
        assert!(inputs.pad_enabled);
        assert!(!inputs.pad_auto);
        assert_eq!(inputs.pad_width, 4);
        assert_eq!(inputs.case_mode, None);
        // Neither x→y nor lowercasing is applied, and only the digits are aligned.
        assert_eq!(
            new_names(&inputs, &["Xx1.jpg"], ExtensionScope::Stem),
            ["Xx0001.jpg"]
        );
    }

    /// Old-format case conversion: only the conversion stage is enabled. The find string and
    /// padding have no effect. If the kind is unset or unknown, the old-format default
    /// (UPPERCASE).
    #[test]
    fn legacy_preset_case_enables_only_case() {
        let inputs = legacy_inputs("case");
        assert_eq!(inputs.template, DEFAULT_NAME_TEMPLATE);
        assert_eq!(inputs.search, "");
        assert!(!inputs.pad_enabled);
        assert_eq!(inputs.case_mode, Some(CaseMode::Lower));
        // Neither x→y nor padding is applied, and only lowercasing happens.
        assert_eq!(
            new_names(&inputs, &["Xx1.JPG"], ExtensionScope::Stem),
            ["xx1.JPG"]
        );
        for case_mode in [None, Some("SHOUT".to_string())] {
            let preset = BatchRenamePresetConfig {
                case_mode,
                ..legacy_preset("case")
            };
            assert_eq!(
                RuleInputs::from_preset(&preset).0.case_mode,
                Some(CaseMode::Upper)
            );
        }
    }

    /// A token written in the old-format prefix stays alive as a token as it is inside the name
    /// template.
    #[test]
    fn legacy_sequence_prefix_tokens_survive() {
        let preset = BatchRenamePresetConfig {
            seq_prefix: Some("{parent}_".to_string()),
            seq_suffix: None,
            ..legacy_preset("sequence")
        };
        assert_eq!(
            RuleInputs::from_preset(&preset).0.template,
            "{parent}_{counter}"
        );
    }

    /// An unknown spelling falls back to the default for **that item only**. The other items stay
    /// as the saved values.
    ///
    /// If one spelling reset the whole settings to the default, a user who opened a hand-written
    /// config would see only "the preset I saved became empty" (an accident of the same nature as
    /// #1446 must not happen inside a single preset).
    #[test]
    fn preset_unknown_keys_fall_back_per_field() {
        let inputs = RuleInputs {
            template: "keep_me{counter}".to_string(),
            seq_start: 42,
            case_mode: Some(CaseMode::Lower),
            ..RuleInputs::default()
        };
        let mut preset = inputs.to_preset("p", ExtensionScope::FullName);
        preset.search_mode = Some("fuzzy".to_string());
        preset.case_mode = Some("SHOUT".to_string());
        preset.pad_target = Some("middle".to_string());
        preset.extension_scope = Some("everything".to_string());

        let (restored, scope) = RuleInputs::from_preset(&preset);
        let d = RuleInputs::default();
        // Only the items that were unknown go to the default (the default of `case_mode` in the
        // new format is "Unchanged").
        assert_eq!(restored.mode, d.mode);
        assert_eq!(restored.case_mode, d.case_mode);
        assert_eq!(restored.case_mode, None);
        assert_eq!(restored.pad_target, d.pad_target);
        assert_eq!(scope, ExtensionScope::Stem);
        // The items whose spelling was correct stay as they are.
        assert_eq!(restored.template, "keep_me{counter}");
        assert_eq!(restored.seq_start, 42);
    }

    /// A registration with items missing entirely (= a config written by hand with the bare
    /// minimum) gets the default for every item.
    #[test]
    fn preset_missing_fields_fall_back_to_defaults() {
        let preset = BatchRenamePresetConfig {
            name: Some("bare".to_string()),
            ..BatchRenamePresetConfig::default()
        };
        let (restored, scope) = RuleInputs::from_preset(&preset);
        assert_eq!(restored, RuleInputs::default());
        assert_eq!(scope, ExtensionScope::Stem);
    }

    /// Numbers written in the settings are restored after being rounded to the upper limits the
    /// controls accept.
    ///
    /// Without rounding, the value shown in the preview (the value re-read from the controls) and
    /// the saved value disagree, leading to a state where "saving again right after calling
    /// changes the contents".
    #[test]
    fn preset_numbers_are_clamped_to_control_limits() {
        let preset = BatchRenamePresetConfig {
            name: Some("huge".to_string()),
            name_template: Some("{counter}".to_string()),
            seq_start: Some(u64::MAX),
            seq_step: Some(u64::MAX),
            seq_width: Some(u64::MAX),
            pad_width: Some(u64::MAX),
            pad_target: Some(pad_target_config_key(NumberTarget::Nth(1)).to_string()),
            pad_nth: Some(u64::MAX),
            ..BatchRenamePresetConfig::default()
        };
        let (restored, _) = RuleInputs::from_preset(&preset);
        assert_eq!(restored.seq_start, MAX_SEQ_VALUE);
        assert_eq!(restored.seq_step, MAX_SEQ_VALUE);
        assert_eq!(restored.seq_width, MAX_DIGIT_WIDTH as usize);
        assert_eq!(restored.pad_width, MAX_DIGIT_WIDTH as usize);
        assert_eq!(restored.pad_target, NumberTarget::Nth(MAX_NTH as usize));
    }

    /// Even if 0 is written in `pad_nth`, "Nth" is pulled to start at 1 (`Nth(0)` becomes a rule
    /// with no target, which would leave the called preset changing nothing).
    #[test]
    fn preset_pad_nth_zero_is_lifted_to_one() {
        let preset = BatchRenamePresetConfig {
            name: Some("z".to_string()),
            pad_target: Some("nth".to_string()),
            pad_nth: Some(0),
            ..BatchRenamePresetConfig::default()
        };
        let (restored, _) = RuleInputs::from_preset(&preset);
        assert_eq!(restored.pad_target, NumberTarget::Nth(1));
    }

    // The conventions of the named list themselves (name normalization, excluding empty names,
    // merging of the same name, the position of an overwrite, the condition under which "Save" and
    // "Delete" can be pressed) are held by the unit tests of `domain::named_presets` (extracted in
    // #1487). Here only the wiring specific to the dialog is checked.
}
