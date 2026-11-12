use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_REPLACESEL, EM_SETLIMITTEXT, EM_SETSEL};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_RETURN,
    VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DLGC_WANTMESSAGE, DestroyMenu, GetWindowRect, MF_SEPARATOR,
    MF_STRING, MSG, PM_REMOVE, PeekMessageW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN,
    TrackPopupMenu, WA_INACTIVE, WM_ACTIVATE, WM_CHAR, WM_GETDLGCODE, WM_KILLFOCUS, WM_MOVE,
    WM_PASTE, WM_SYSCHAR, WM_SYSKEYDOWN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_MULTILINE, BS_VCENTER, CB_ADDSTRING,
    CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWN, CBS_DROPDOWNLIST,
    CallWindowProcW, DefWindowProcW, EN_CHANGE, ES_PASSWORD, GWLP_USERDATA, GWLP_WNDPROC,
    GetDlgItem, GetPropW, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, MoveWindow,
    SendMessageW, SetPropW, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_COMMAND, WM_KEYDOWN, WM_SETFONT, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use crate::presentation::components::path_completion_session::{
    CompletionEffect, PathCompletionSession,
};
use crate::presentation::dialogs::path_completion_popup::{
    CandidatePopup, WM_NF_PATH_COMPLETION_PICK,
};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, DialogPathCompletionRequest, DialogPathListing, WM_NF_PATH_COMPLETION_LISTING,
    send_app_message,
};

use crate::application::history_manager::HistoryManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
use crate::domain::job_ui::UnattendedPolicy;
use crate::domain::rename_assist::{
    NamePart, insertion_range, name_part, split_name, strip_copy_suffix, strip_leading_digits,
    strip_trailing_digits,
};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

// Layout constants (at 96 DPI)
const DIALOG_WIDTH: i32 = 480;
const DIALOG_MARGIN_X: i32 = 12;
const EDIT_Y: i32 = 15;
const EDIT_H: i32 = 24;
const SEPARATOR_GAP: i32 = 12;
const BUTTON_TOP_MARGIN: i32 = 12;
const BUTTON_HEIGHT: i32 = 30;
const BUTTON_BOTTOM_MARGIN: i32 = 12;

// Optional rows (the format choice of #866 / the split size of #868 / the password of #1650).
// Zero or more of them are inserted below the input field. Every row is "label + control" with
// the same height, so the layout constants are shared and **only the vertical position is a
// function of the row number**.
const EXTRA_ROW_GAP: i32 = 10;
/// Wide enough for the longest label of every catalog on one line (#2988); fr `Mot de passe` (#3020).
const EXTRA_LABEL_W: i32 = 100;
const EXTRA_LABEL_GAP: i32 = 8;
const EXTRA_CONTROL_H: i32 = 24;
/// The height of the slot one row takes (#2988). A check box wraps (`BS_MULTILINE`) and the longest
/// caption of the compress dialog needs two lines in de, so a row has room for two; the other
/// controls keep [`EXTRA_CONTROL_H`] and sit in the middle of the slot ([`EXTRA_ROW_INSET`]).
const EXTRA_ROW_H: i32 = 40;
/// The distance from the top of a row's slot to a control of [`EXTRA_CONTROL_H`].
const EXTRA_ROW_INSET: i32 = (EXTRA_ROW_H - EXTRA_CONTROL_H) / 2;
/// The width of the "Assist" button (#2676). The caption of de needs 124 px.
const ASSIST_BUTTON_W: i32 = 136;
/// For a COMBOBOX, the height passed to `CreateWindowExW` becomes the height **when the dropdown
/// is open** (the height of the closed state is decided automatically from the font). Reserve
/// enough to show all the candidates. An EDIT has no such reinterpretation, so the height of a
/// row is decided per kind by [`ExtraShape::create_h`].
const EXTRA_COMBO_DROPPED_H: i32 = 220;

/// The control IDs of a row are derived from the row number. The label and the body use different
/// bases so that the **row number can be recovered** from a `WM_COMMAND` notification
/// (`CBN_SELCHANGE`).
const ID_EXTRA_LABEL_BASE: i32 = 300;
const ID_EXTRA_CONTROL_BASE: i32 = 400;

/// The values of `BM_GETCHECK` / `BM_SETCHECK`. The windows crate does not expose them in a form
/// that can be passed straight to `WPARAM`, so they are held as numbers, as in
/// `batch_rename_dialog`.
const BST_UNCHECKED: usize = 0;
const BST_CHECKED: usize = 1;

/// The "Assist" button of a single rename (#2676). It is placed outside the ID space of the
/// optional rows (300–499).
const ID_RENAME_ASSIST: i32 = 600;
/// The starting point of the assist menu item IDs. `TrackPopupMenu` returns 0 when nothing was
/// chosen, so they start at 1 or above.
const ID_ASSIST_MENU_FIRST: usize = 1000;
/// The format of "Insert today's date". It is the same spelling as the "Date created (Y-M-D)"
/// entry (`{created:%Y-%m-%d}`) of the insert menu of batch rename. "Insert the current date and
/// time" uses the default format of the date-time token
/// ([`DEFAULT_DATE_FORMAT`](crate::application::rename_tokens::DEFAULT_DATE_FORMAT)).
const ASSIST_DATE_FORMAT: &str = "%Y-%m-%d";

/// The assists of a single rename (#2676). Both the menu items and the `Alt` keys go through
/// here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssistAction {
    InsertDate,
    InsertDateTime,
    /// Pastes a part of the name at the time the dialog was opened (ALT+F / ALT+W / ALT+E of
    /// AFxW's extended rename).
    Paste(NamePart),
    StripCopy,
    StripLeadingDigits,
    StripTrailingDigits,
}

impl AssistAction {
    /// The order of the menu. `None` is a separator.
    const MENU: [Option<AssistAction>; 10] = [
        Some(Self::InsertDate),
        Some(Self::InsertDateTime),
        None,
        Some(Self::Paste(NamePart::Whole)),
        Some(Self::Paste(NamePart::Stem)),
        Some(Self::Paste(NamePart::Extension)),
        None,
        Some(Self::StripCopy),
        Some(Self::StripLeadingDigits),
        Some(Self::StripTrailingDigits),
    ];

    fn label_key(self) -> &'static str {
        match self {
            Self::InsertDate => "op-rename-assist-date",
            Self::InsertDateTime => "op-rename-assist-datetime",
            Self::Paste(NamePart::Whole) => "op-rename-assist-paste-whole",
            Self::Paste(NamePart::Stem) => "op-rename-assist-paste-stem",
            Self::Paste(NamePart::Extension) => "op-rename-assist-paste-ext",
            Self::StripCopy => "op-rename-assist-strip-copy",
            Self::StripLeadingDigits => "op-rename-assist-strip-leading-digits",
            Self::StripTrailingDigits => "op-rename-assist-strip-trailing-digits",
        }
    }

    /// The `Alt` + letter virtual key that works in the input field. The menu shows the same
    /// notation alongside.
    ///
    /// It is not `Ctrl` + letter so as not to take away the input field's defaults (`Ctrl+A`
    /// select all, `Ctrl+Z` undo, and so on). `Alt` + letter reaches only inside the modal loop,
    /// so it does not collide with the bindings of the main window.
    const fn alt_key(self) -> Option<u8> {
        match self {
            Self::Paste(NamePart::Whole) => Some(b'F'),
            Self::Paste(NamePart::Stem) => Some(b'W'),
            Self::Paste(NamePart::Extension) => Some(b'E'),
            _ => None,
        }
    }

    fn from_alt_key(vk: u16) -> Option<Self> {
        Self::MENU
            .into_iter()
            .flatten()
            .find(|action| action.alt_key().is_some_and(|key| u16::from(key) == vk))
    }

    fn from_menu_id(id: usize) -> Option<Self> {
        Self::MENU
            .get(id.checked_sub(ID_ASSIST_MENU_FIRST)?)
            .copied()?
    }
}

/// The rewrite of the input field for one assist (in UTF-16 units). It replaces `range` with
/// `text` and puts the caret at `caret` (for `None`, right after the inserted string, i.e. the
/// default of `EM_REPLACESEL`).
#[derive(Debug, PartialEq, Eq)]
struct AssistEdit {
    range: (usize, usize),
    text: String,
    caret: Option<usize>,
}

/// Decides the rewrite for one assist. `None` if nothing changes.
///
/// `text` is the current string of the input field, `selection` is its selection, `pristine` is
/// whether the input field has not been edited yet since the dialog opened, `original` is the
/// name at the time the dialog opened, and `now` is the date and time to insert. An insertion
/// follows the rule of [`insertion_range`] (right after opening with everything selected, it goes
/// to the end of the stem). However, **pasting the whole name alone always replaces the
/// selection** — selecting everything and pressing `Alt+F` is the operation "restore the original
/// name", and inserting at the end of the stem would give `reportreport.txt.txt`. A cleanup
/// replaces the whole input field and puts the caret at the end of the stem.
fn plan_assist(
    action: AssistAction,
    text: &str,
    selection: (usize, usize),
    pristine: bool,
    original: &str,
    now: &chrono::DateTime<chrono::Local>,
) -> Option<AssistEdit> {
    let keeps_whole_selection = pristine && action != AssistAction::Paste(NamePart::Whole);
    let insert = |inserted: String| {
        (!inserted.is_empty()).then(|| AssistEdit {
            range: insertion_range(text, selection, keeps_whole_selection),
            text: inserted,
            caret: None,
        })
    };
    let replace = |new_text: Option<String>| {
        new_text.map(|new_text| AssistEdit {
            range: (0, text.encode_utf16().count()),
            caret: Some(split_name(&new_text).0.encode_utf16().count()),
            text: new_text,
        })
    };
    match action {
        AssistAction::InsertDate => insert(now.format(ASSIST_DATE_FORMAT).to_string()),
        AssistAction::InsertDateTime => insert(
            now.format(crate::application::rename_tokens::DEFAULT_DATE_FORMAT)
                .to_string(),
        ),
        AssistAction::Paste(part) => insert(name_part(original, part).to_string()),
        AssistAction::StripCopy => replace(strip_copy_suffix(text)),
        AssistAction::StripLeadingDigits => replace(strip_leading_digits(text)),
        AssistAction::StripTrailingDigits => replace(strip_trailing_digits(text)),
    }
}

const fn id_extra_label(index: usize) -> i32 {
    ID_EXTRA_LABEL_BASE + index as i32
}
const fn id_extra_control(index: usize) -> i32 {
    ID_EXTRA_CONTROL_BASE + index as i32
}
/// Gets the row number from a control ID. `None` if it is not the body of an optional row (the
/// caller checks against the row count whether it is in range).
fn extra_row_index(id: i32) -> Option<usize> {
    usize::try_from(id - ID_EXTRA_CONTROL_BASE).ok()
}

// Derived constants (at 96 DPI). With no optional rows they are the same 51 / 63 / 105 as before
// #866.
// EDIT_BOTTOM = EDIT_Y + EDIT_H = 39
// button_area_top = EDIT_BOTTOM + extra_rows_h + SEPARATOR_GAP
// BUTTON_Y = button_area_top + BUTTON_TOP_MARGIN
// DIALOG_HEIGHT = BUTTON_Y + BUTTON_HEIGHT + BUTTON_BOTTOM_MARGIN
const fn extra_rows_h(rows: usize) -> i32 {
    rows as i32 * (EXTRA_ROW_GAP + EXTRA_ROW_H)
}
/// The top edge of row `index` (at 96 DPI).
const fn extra_row_y_96(index: usize) -> i32 {
    EDIT_Y + EDIT_H + EXTRA_ROW_GAP + index as i32 * (EXTRA_ROW_GAP + EXTRA_ROW_H)
}
const fn button_area_top_96(rows: usize) -> i32 {
    EDIT_Y + EDIT_H + extra_rows_h(rows) + SEPARATOR_GAP
}
const fn button_y_96(rows: usize) -> i32 {
    button_area_top_96(rows) + BUTTON_TOP_MARGIN
}
const fn dialog_height(rows: usize) -> i32 {
    button_y_96(rows) + BUTTON_HEIGHT + BUTTON_BOTTOM_MARGIN
}

pub struct FileOperationDialog {
    parent: HWND,
    registered_folder_manager: Arc<RegisteredFolderManager>,
    /// The main window asked to enumerate for subfolder completion (#2317). `Some` only for the
    /// entries that went through [`with_path_completion`](Self::with_path_completion) (rename and
    /// name input do not complete).
    path_completion: Option<HWND>,
    /// Whether completion also expands the parent of a folder alias (`/name\`, `~\`, #1461).
    /// True only for the entries that went through
    /// [`with_location_aliases`](Self::with_location_aliases).
    location_aliases: bool,
}

/// What was confirmed in the compress dialog (the format of #866 + the password of #1650 + the
/// compression level of #1454).
///
/// It was changed from a tuple to a named struct because the caller could no longer tell that the
/// third element of `(String, ArchiveFormat, String)` is the password. **Every field is "the value
/// that was on the screen"**, and the caller reconciles the extension in the name field and
/// matches the key with the format (the contract of [`FileOperationDialog::show_compress`]).
///
/// [`Debug`] is not implemented (so as not to create a route for the key to fall into a log; the
/// same convention as #1397).
pub struct CompressChoice {
    /// The archive name that was entered.
    pub name: String,
    /// The format that was selected in the format combo.
    pub format: ArchiveFormat,
    /// The level that was selected in the compression level combo. Not used for a format without
    /// compression (TAR).
    pub level: CompressionLevel,
    /// The string in the password field. If empty, no encryption.
    pub password: String,
    /// Whether "Create a separate archive for each selected item (named after each item)" was
    /// checked (#1478).
    ///
    /// When true, the **name part of [`name`](Self::name) is not used** (the output names are made
    /// from the item names), but the typed extension continues to act as the format specification
    /// just as in the single mode (the convention of [`ArchiveFormat::resolve_for_name`]). How to
    /// use the value is the caller's responsibility; all this returns is the check state that was
    /// on the screen.
    pub separate: bool,
}

/// The kind and initial value of the verification check shown in the destination input dialog
/// (#2621). The wording differs — a copy says "Verify after copying" and a move says "Verify
/// before deleting the source" — so the direction and the value are carried together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferVerifyRow {
    /// Copy. The value is the initial value resolved from the setting `verify_after_copy`.
    Copy(bool),
    /// Move. The value is the initial value resolved from the setting `verify_after_move`.
    Move(bool),
}

/// What was confirmed in the destination input dialog of a copy / move (the conflict policy of
/// #2017 + the name of #1473).
///
/// It was changed from a tuple to a named struct for the same reason as [`CompressChoice`] (so
/// that the caller can tell what the third element is). **Every field is "the value that was on
/// the screen"**, and the validation of the name and the handling of an empty one are done by the
/// caller (`renamed_sources`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferDestChoice {
    /// The destination that was entered.
    pub dest: String,
    /// The policy that was selected in the "Conflict" combo (`None` = ask).
    pub policy: Option<UnattendedPolicy>,
    /// The string in the name field. `None` for a dialog without that row (a plain `C` / `M`).
    /// If the row exists, it is `Some` even when empty.
    pub new_name: Option<String>,
    /// The state of the "Verify after copying" check (#1387). `None` for a dialog without that
    /// row (a move's).
    pub verify: Option<bool>,
}

/// What was confirmed in the destination input for creating a link (#1342). Every field is "the
/// value that was on the screen".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateLinkChoice {
    pub dest: String,
    pub mode: crate::domain::link::LinkMode,
}

/// The look of the body control of an optional row. Only **what the layout needs to know** is
/// exposed here.
///
/// So that the layout calculation does not grow a branch every time a row is added, the position
/// and the width stay common, and all that changes per kind is "which window class" and "what
/// height is passed at creation". #1454 (compression level = combo) rode on this enum without
/// adding anything, and #1478 (separate archives = check box) needed only one added variant.
enum ExtraShape {
    /// COMBOBOX. If `editable` is true, `CBS_DROPDOWN` (something other than the candidates can
    /// also be typed).
    Combo { editable: bool },
    /// A single-line EDIT. If `password` is true, it masks the input (#1650); if false, it is a
    /// plain input field (the name row of #1473). If `numeric` is true, it accepts digits only
    /// (`ES_NUMBER`; the number of copies of #2677).
    Edit { password: bool, numeric: bool },
    /// A check box (#1412). **It draws its text itself**, so it does not use the label column on
    /// the left and uses the whole width of the row (`BS_AUTOCHECKBOX` has `needs_own_label`
    /// false, i.e. the button itself holds the text; the convention of
    /// [`dialog_theme`](crate::presentation::dialogs::dialog_theme)).
    Checkbox,
}

impl ExtraShape {
    /// The height passed to `CreateWindowExW`. Only a COMBOBOX interprets it as the height "when
    /// open".
    const fn create_h(&self) -> i32 {
        match self {
            Self::Combo { .. } => EXTRA_COMBO_DROPPED_H,
            Self::Edit { .. } => EXTRA_CONTROL_H,
            Self::Checkbox => EXTRA_ROW_H,
        }
    }

    /// Whether a separate label control is placed on the left. If false, the body holds the text
    /// of the row itself, and the rectangle of the body extends left over the label column.
    const fn has_label(&self) -> bool {
        match self {
            Self::Combo { .. } | Self::Edit { .. } => true,
            Self::Checkbox => false,
        }
    }
}

/// The contents of an optional row inserted below the input field. Empty for uses without rows
/// (rename, extract destination input, and so on).
///
/// What differs among format (#866), size (#868) and password (#1650) is **only the kind of
/// control and how its value is read and written**; the layout, the font application and the DPI
/// following are the same. Bundling the rows into one means a fourth use needs no change on the
/// layout side.
#[derive(Clone)]
enum ExtraRowKind {
    /// The choice of archive format (#866). It is only chosen from candidates, so
    /// `CBS_DROPDOWNLIST`.
    Format(ArchiveFormat),
    /// The split size (#868). It can be chosen from presets or written by hand, so
    /// `CBS_DROPDOWN` (editable). The confirmed value is the string of the combo's edit field
    /// itself — the presets are displayed in a spelling that
    /// [`parse_split_size`](crate::domain::split_size::parse_split_size) can read, so whether
    /// chosen or typed they are interpreted by the same route.
    Size { text: String, choices: Vec<String> },
    /// The choice of compression level (#1454). It is only chosen from candidates, so
    /// `CBS_DROPDOWNLIST`.
    ///
    /// **The candidates change with the format** ([`ArchiveFormat::compression_levels`]), so,
    /// unlike the format row, the row holds the list. It has the same shape as `Size` holding its
    /// candidates, but whereas those do not change after opening, these are swapped by
    /// [`sync_level_row`](DialogState::sync_level_row) as the format combo changes.
    ///
    /// When it falls out of the candidates, `selected` is **moved to match the display** (going
    /// from a ZIP with no compression to TAR + gzip makes it Fastest). If only the held value
    /// remembered the original level, it could be restored when going back to ZIP, but that would
    /// mean **returning a value that is not on the screen** — this dialog is aligned on "returning
    /// what is visible as it is" ([`FileOperationDialog::show_compress`]).
    Level {
        selected: CompressionLevel,
        choices: Vec<CompressionLevel>,
    },
    /// The password applied to the archive (#1650). If empty, no encryption.
    ///
    /// The value appears only in this row and in the return value. It is not passed to the history
    /// (`HistoryManager`) — unlike the name field, this is the kind of input that **must not stay
    /// in the history** (the same convention as
    /// [`ArchivePasswordDialog`](crate::presentation::dialogs::archive_password_dialog)).
    Password(String),
    /// Whether to move the selected items into the created folder all at once (#1412).
    ///
    /// Only the new folder creation has this row, and even then **only when there is a selection
    /// that can be moved**. The presence of the row also serves as "whether Shift+Enter means
    /// something" — Enter in rename or compress does not turn into something else with a modifier
    /// key because those have no such row.
    MoveSelection(bool),
    /// Whether, if the contents of the archive are only a single folder, to extract without
    /// creating that level (#1364).
    ///
    /// It is the same check box as [`MoveSelection`](Self::MoveSelection), but it **has no
    /// Shift+Enter meaning** — that modifier is looked up by name by [`move_selection_row`], so
    /// even if more rows with check boxes are added, Enter in the extract dialog stays plain.
    SkipSingleRoot(bool),
    /// Whether to open the created folder as it is (#1483).
    ///
    /// It is a check box like [`SkipSingleRoot`](Self::SkipSingleRoot) and has no Shift+Enter
    /// meaning. **Only this row is always shown regardless of whether there is a selection** —
    /// whether the user wants to start working inside has nothing to do with what is selected
    /// right now. The initial value is the previous choice (the setting
    /// `last_create_dir_enter_created`).
    EnterCreatedDir(bool),
    /// Whether to create a separate archive per item instead of combining the selected items into
    /// one (#1478).
    ///
    /// It is a check box like [`SkipSingleRoot`](Self::SkipSingleRoot) and has no Shift+Enter
    /// meaning. **The initial value is always false** — if it were remembered, the next user who
    /// wants to create "one combined archive" would receive N archives with the name typed in the
    /// name field unused.
    SeparateArchives(bool),
    /// The policy for a same-name conflict for that one transfer only (#2017). The candidates
    /// follow the order of `UnattendedPolicy::CHOICES`, and the initial value is the setting
    /// `[file_operations] unattended`. `None` is "Ask".
    ///
    /// Only the destination input of a copy / move (`show_transfer_dest`) has this row. It has no
    /// Shift+Enter meaning.
    ConflictPolicy(Option<UnattendedPolicy>),
    /// The name to take at the destination (#1473 copy / move under another name). The initial
    /// value is the name of the source item.
    ///
    /// Only the destination input opened from `copy-as` / `move-as` (when `rename_from` is passed
    /// to `show_transfer_dest`) has this row; it does not appear in the dialog of a plain `C` /
    /// `M`. The handling when it is left empty or confirmed with the same name as the source (fall
    /// to a plain copy / move) and the validation of the name (`is_generatable_name`) are done by
    /// the caller — all this returns is the typed string itself. It has no Shift+Enter meaning.
    DestName(String),
    /// The kind of link (#1342). The candidates follow the order of `LinkModeChoice::ALL`
    /// (symbolic link / hard link or junction).
    ///
    /// It is only chosen from candidates, so `CBS_DROPDOWNLIST`. Only the destination input for
    /// creating a link (`show_create_link`) has this row. It has no Shift+Enter meaning.
    LinkMode(LinkModeChoice),
    /// Whether to store a symbolic link with a relative path (#1342). A check box.
    ///
    /// It is not read for a hard link / junction (the value that was on the screen is returned as
    /// it is, and the folding is done by [`link_mode_value`]).
    RelativeLink(bool),
    /// Whether to re-read and check the source against the destination after copying (#1387). A
    /// check box.
    ///
    /// Only the destination input of a copy has this row (when [`TransferVerifyRow::Copy`] is
    /// passed to `show_transfer_dest`). A move uses
    /// [`VerifyBeforeSourceDelete`](Self::VerifyBeforeSourceDelete). The initial value is the
    /// setting `[file_operations] verify_after_copy`. It has no Shift+Enter meaning.
    VerifyAfterCopy(bool),
    /// Whether to check the source against the destination before deleting the source in a move
    /// (#2621). A check box.
    ///
    /// It appears only in the destination input of a move ([`TransferVerifyRow::Move`]). The
    /// wording differs from the copy's ("before deleting"), so it is a separate variant. The
    /// initial value is the setting `[file_operations] verify_after_move`. It has no Shift+Enter
    /// meaning.
    VerifyBeforeSourceDelete(bool),
    /// The number of copies (#2677). A digits-only EDIT. The initial value is `1`.
    ///
    /// Only the name input of duplicating a single item (`show_duplicate`) has this row. The value
    /// is returned as the typed string, and the validation of the range
    /// (`parse_duplicate_count`) is done by the caller. It has no Shift+Enter meaning.
    CopyCount(String),
}

/// The candidates of the "Type" combo (#1342). `LinkMode` with the flag removed — the relative
/// path is held by a separate check row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkModeChoice {
    Symbolic,
    HardOrJunction,
}

impl LinkModeChoice {
    pub const ALL: [LinkModeChoice; 2] = [Self::Symbolic, Self::HardOrJunction];

    fn label_key(self) -> &'static str {
        match self {
            Self::Symbolic => "op-link-mode-symbolic",
            Self::HardOrJunction => "op-link-mode-hard",
        }
    }
}

impl ExtraRowKind {
    /// The i18n key of the row's text. For a row with a label ([`ExtraShape::has_label`]) it goes
    /// into the label on the left; for a row without one (a check box) it goes into the body
    /// control itself.
    fn text_key(&self) -> &'static str {
        match self {
            Self::Format(_) => "op-compress-format-label",
            Self::Level { .. } => "op-compress-level-label",
            Self::Size { .. } => "op-split-size-label",
            Self::Password(_) => "op-compress-password-label",
            Self::MoveSelection(_) => "op-create-dir-move-selection",
            Self::SkipSingleRoot(_) => "op-extract-skip-single-root",
            Self::EnterCreatedDir(_) => "op-create-dir-enter-created",
            Self::SeparateArchives(_) => "op-compress-separate",
            Self::ConflictPolicy(_) => "op-transfer-conflict-label",
            Self::DestName(_) => "op-transfer-as-name-label",
            Self::LinkMode(_) => "op-link-mode-label",
            Self::RelativeLink(_) => "op-link-relative",
            Self::VerifyAfterCopy(_) => "op-transfer-verify",
            Self::VerifyBeforeSourceDelete(_) => "op-transfer-verify-move",
            Self::CopyCount(_) => "op-duplicate-count-label",
        }
    }

    /// The look of the body control.
    fn shape(&self) -> ExtraShape {
        match self {
            Self::Format(_) | Self::Level { .. } | Self::ConflictPolicy(_) | Self::LinkMode(_) => {
                ExtraShape::Combo { editable: false }
            }
            Self::Size { .. } => ExtraShape::Combo { editable: true },
            Self::Password(_) => ExtraShape::Edit {
                password: true,
                numeric: false,
            },
            Self::DestName(_) => ExtraShape::Edit {
                password: false,
                numeric: false,
            },
            Self::CopyCount(_) => ExtraShape::Edit {
                password: false,
                numeric: true,
            },
            Self::MoveSelection(_)
            | Self::SkipSingleRoot(_)
            | Self::EnterCreatedDir(_)
            | Self::SeparateArchives(_)
            | Self::RelativeLink(_)
            | Self::VerifyAfterCopy(_)
            | Self::VerifyBeforeSourceDelete(_) => ExtraShape::Checkbox,
        }
    }

    /// The candidates listed in the dropdown (in declaration order). Empty for anything but a
    /// combo.
    fn items(&self) -> Vec<String> {
        match self {
            // The order is `ArchiveFormat::ALL` as it is. It is looked up back by index, so the
            // order is vital.
            Self::Format(_) => ArchiveFormat::ALL
                .iter()
                .map(|f| f.label().to_string())
                .collect(),
            // The level names are not proper nouns, so they are translated (unlike the format
            // names). The order stays weakest first.
            Self::Level { choices, .. } => choices
                .iter()
                .map(|level| crate::infrastructure::i18n::tr(level.label_key()))
                .collect(),
            Self::Size { choices, .. } => choices.clone(),
            // The order is `UnattendedPolicy::CHOICES` as it is (the same single source as the
            // "Unattended mode" combo of the settings dialog).
            Self::ConflictPolicy(_) => UnattendedPolicy::CHOICES
                .iter()
                .map(|choice| conflict_choice_label(*choice))
                .collect(),
            Self::Password(_)
            | Self::DestName(_)
            | Self::CopyCount(_)
            | Self::MoveSelection(_)
            | Self::SkipSingleRoot(_)
            | Self::EnterCreatedDir(_)
            | Self::SeparateArchives(_)
            | Self::RelativeLink(_)
            | Self::VerifyAfterCopy(_)
            | Self::VerifyBeforeSourceDelete(_) => Vec::new(),
            // The order is `LinkModeChoice::ALL` as it is. It is looked up back by index, so the
            // order is vital.
            Self::LinkMode(_) => LinkModeChoice::ALL
                .iter()
                .map(|choice| crate::infrastructure::i18n::tr(choice.label_key()))
                .collect(),
        }
    }

    /// The position of the candidate to select initially. `None` for kinds initialized by a
    /// string.
    fn initial_index(&self) -> Option<usize> {
        match self {
            Self::Format(selected) => ArchiveFormat::ALL.iter().position(|f| f == selected),
            Self::Level { selected, choices } => choices.iter().position(|l| l == selected),
            Self::ConflictPolicy(selected) => {
                UnattendedPolicy::CHOICES.iter().position(|c| c == selected)
            }
            Self::LinkMode(selected) => LinkModeChoice::ALL.iter().position(|c| c == selected),
            Self::Size { .. }
            | Self::Password(_)
            | Self::DestName(_)
            | Self::CopyCount(_)
            | Self::MoveSelection(_)
            | Self::SkipSingleRoot(_)
            | Self::EnterCreatedDir(_)
            | Self::SeparateArchives(_)
            | Self::RelativeLink(_)
            | Self::VerifyAfterCopy(_)
            | Self::VerifyBeforeSourceDelete(_) => None,
        }
    }

    /// The string to put in initially. `None` for kinds initialized by selecting a candidate.
    fn initial_text(&self) -> Option<&str> {
        match self {
            Self::Format(_)
            | Self::Level { .. }
            | Self::MoveSelection(_)
            | Self::SkipSingleRoot(_)
            | Self::EnterCreatedDir(_)
            | Self::SeparateArchives(_)
            | Self::ConflictPolicy(_)
            | Self::LinkMode(_)
            | Self::RelativeLink(_)
            | Self::VerifyAfterCopy(_)
            | Self::VerifyBeforeSourceDelete(_) => None,
            Self::Size { text, .. } => Some(text),
            Self::Password(text) | Self::DestName(text) | Self::CopyCount(text) => Some(text),
        }
    }

    /// The initial check state. `None` for kinds other than a check box.
    fn initial_check(&self) -> Option<bool> {
        match self {
            Self::MoveSelection(checked)
            | Self::SkipSingleRoot(checked)
            | Self::EnterCreatedDir(checked)
            | Self::SeparateArchives(checked)
            | Self::RelativeLink(checked)
            | Self::VerifyAfterCopy(checked)
            | Self::VerifyBeforeSourceDelete(checked) => Some(*checked),
            Self::Format(_)
            | Self::Level { .. }
            | Self::Size { .. }
            | Self::Password(_)
            | Self::DestName(_)
            | Self::CopyCount(_)
            | Self::ConflictPolicy(_)
            | Self::LinkMode(_) => None,
        }
    }

    /// Re-reads the current value from the control on confirmation. The value does not drift even
    /// if a `CBN_SELCHANGE` is missed.
    fn refresh_from(&mut self, control: HWND) {
        match self {
            Self::Format(selected) => {
                if let Some(current) = DialogState::selected_format(control) {
                    *selected = current;
                }
            }
            // When the candidates are empty (TAR), `CB_ERR` is returned, so the held value is left
            // as it is. The returned value is not used on the writing side (the format has no
            // compression).
            Self::Level { selected, choices } => {
                if let Some(current) =
                    DialogState::selected_index(control).and_then(|i| choices.get(i))
                {
                    *selected = *current;
                }
            }
            Self::ConflictPolicy(selected) => {
                if let Some(current) = DialogState::selected_index(control)
                    .and_then(|i| UnattendedPolicy::CHOICES.get(i))
                {
                    *selected = *current;
                }
            }
            Self::LinkMode(selected) => {
                if let Some(current) =
                    DialogState::selected_index(control).and_then(|i| LinkModeChoice::ALL.get(i))
                {
                    *selected = *current;
                }
            }
            // For kinds with an edit field, the string is the latest value whether a candidate was
            // chosen or the text was typed.
            Self::Size { text, .. } => *text = DialogState::get_edit_text(control),
            Self::Password(text) | Self::DestName(text) | Self::CopyCount(text) => {
                *text = DialogState::get_edit_text(control)
            }
            Self::MoveSelection(checked)
            | Self::SkipSingleRoot(checked)
            | Self::EnterCreatedDir(checked)
            | Self::SeparateArchives(checked)
            | Self::RelativeLink(checked)
            | Self::VerifyAfterCopy(checked)
            | Self::VerifyBeforeSourceDelete(checked) => {
                *checked = DialogState::is_checked(control)
            }
        }
    }
}

/// The display name of one choice of the conflict combo (#2017). It is looked up from the choice
/// itself, independently of the order.
///
/// The wording of the settings panel (`panel_unattended.rs`; "Overwrite without asking" and so
/// on) is not reused because that explains the default behavior "from now on", whereas this is a
/// choice for "this transfer only".
fn conflict_choice_label(choice: Option<UnattendedPolicy>) -> String {
    match choice {
        None => crate::fl!("op-transfer-conflict-ask"),
        Some(UnattendedPolicy::Overwrite) => crate::fl!("op-transfer-conflict-overwrite"),
        Some(UnattendedPolicy::Skip) => crate::fl!("op-transfer-conflict-skip"),
        Some(UnattendedPolicy::KeepBoth) => crate::fl!("op-transfer-conflict-keep-both"),
        Some(UnattendedPolicy::KeepNewer) => crate::fl!("op-transfer-conflict-newer"),
    }
}

/// The handles of a created optional row = `(label (only for rows that have one), body)`.
type ExtraRowHandles = (Option<HWND>, HWND);

/// The state of an optional row (the HWNDs are filled in by `on_create`).
struct ExtraRow {
    /// The label on the left. `None` for kinds that hold their own text (a check box).
    label: Option<HWND>,
    control: HWND,
    kind: ExtraRowKind,
}

/// The position of the "move the selected items" row (#1412). `None` for a dialog without it.
///
/// The Shift+Enter meaning (check this row and then confirm) and the assembly of the return value
/// **both go through this one predicate**. If they were enumerated separately, it would be
/// possible to build a form where Shift+Enter has a different outcome from a plain Enter in a
/// dialog without the row.
fn move_selection_row<'a>(kinds: impl IntoIterator<Item = &'a ExtraRowKind>) -> Option<usize> {
    kinds
        .into_iter()
        .position(|kind| matches!(kind, ExtraRowKind::MoveSelection(_)))
}

/// The position of the optional row that gets the focus when the dialog opens (#1473). `None` for
/// a dialog without it = the input field.
///
/// Only the name row matches. The focus is put first on a row that sits below the destination
/// input field because in copy / move under another name the typical case is that **the
/// destination stays the opposite pane and only the name changes**. The lookup is a predicate for
/// the same reason as [`move_selection_row`] (the position is not hard-coded).
fn initial_focus_row<'a>(kinds: impl IntoIterator<Item = &'a ExtraRowKind>) -> Option<usize> {
    kinds
        .into_iter()
        .position(|kind| matches!(kind, ExtraRowKind::DestName(_)))
}

/// The optional rows the new folder dialog carries (the move of #1412 / the entering of #1483).
///
/// The order is the screen order from top to bottom. **The move row only when there is a
/// selection, the enter row always** — the condition for showing differs per row, so the assembly
/// is put out here instead of being written inside [`FileOperationDialog::show_create_dir`] (for
/// the same reason as [`compress_rows`], so that it can be fixed as a pair with the reading side).
fn create_dir_rows(
    offer_move: bool,
    move_initially_checked: bool,
    enter_initially_checked: bool,
) -> Vec<ExtraRowKind> {
    let mut rows = Vec::new();
    if offer_move {
        rows.push(ExtraRowKind::MoveSelection(move_initially_checked));
    }
    rows.push(ExtraRowKind::EnterCreatedDir(enter_initially_checked));
    rows
}

/// The optional row the name input of a duplicate carries (the number of copies of #2677). It is
/// read by [`duplicate_count_value`].
fn duplicate_rows() -> Vec<ExtraRowKind> {
    vec![ExtraRowKind::CopyCount("1".to_string())]
}

/// Extracts the string of the number-of-copies field from the confirmed optional rows (the pair
/// of [`duplicate_rows`]).
fn duplicate_count_value(extra: Vec<ExtraRowKind>) -> String {
    extra
        .into_iter()
        .find_map(|kind| match kind {
            ExtraRowKind::CopyCount(text) => Some(text),
            _ => None,
        })
        .unwrap_or_default()
}

/// The optional rows the compress dialog carries (the format of #866 / the compression level of
/// #1454 / the password of #1650 / the separate archives of #1478).
///
/// The order is the screen order from top to bottom. The assembly and the reading
/// ([`compress_choice`]) are placed next to each other so that adding one row forces **both** to
/// be fixed.
fn compress_rows(
    initial_format: ArchiveFormat,
    initial_level: CompressionLevel,
) -> Vec<ExtraRowKind> {
    vec![
        ExtraRowKind::Format(initial_format),
        ExtraRowKind::Level {
            selected: initial_level,
            // The actual candidates are put in by `sync_level_row` to match the format. If the
            // ones for the initial format were assembled here, the same rule would live in two
            // places.
            choices: Vec::new(),
        },
        ExtraRowKind::Password(String::new()),
        // Unlike the format and the level, it **does not remember the previous state** (see
        // `ExtraRowKind::SeparateArchives`).
        ExtraRowKind::SeparateArchives(false),
    ]
}

/// **What the compression level row should be** for the format currently selected (#1454).
///
/// What it returns is `(candidates, level to select)`. If the candidates are empty, the field is
/// disabled (a format without compression), and then the level to select is also `None`.
///
/// It is separated from the Win32 calls so that the rules themselves — "the format decides the
/// candidates", "keep the selection as far as possible", "with no compression, disable the whole
/// field" — can be pinned by tests. [`sync_level_row`](DialogState::sync_level_row) only maps this
/// answer onto the control.
fn level_row_state(
    format: ArchiveFormat,
    selected: CompressionLevel,
) -> (&'static [CompressionLevel], Option<CompressionLevel>) {
    (format.compression_levels(), format.nearest_level(selected))
}

/// Assembles the compress dialog's answer from the confirmed optional rows (the pair of
/// [`compress_rows`]).
fn compress_choice(name: String, extra: Vec<ExtraRowKind>) -> CompressChoice {
    let mut format = None;
    let mut level = None;
    let mut password = String::new();
    let mut separate = false;
    for kind in extra {
        match kind {
            ExtraRowKind::Format(f) => format = Some(f),
            ExtraRowKind::Level { selected, .. } => level = Some(selected),
            ExtraRowKind::Password(p) => password = p,
            ExtraRowKind::SeparateArchives(checked) => separate = checked,
            ExtraRowKind::Size { .. }
            | ExtraRowKind::MoveSelection(_)
            | ExtraRowKind::SkipSingleRoot(_)
            | ExtraRowKind::EnterCreatedDir(_)
            | ExtraRowKind::ConflictPolicy(_)
            | ExtraRowKind::DestName(_)
            | ExtraRowKind::CopyCount(_)
            | ExtraRowKind::LinkMode(_)
            | ExtraRowKind::RelativeLink(_)
            | ExtraRowKind::VerifyAfterCopy(_)
            | ExtraRowKind::VerifyBeforeSourceDelete(_) => {}
        }
    }
    // There is no route by which a row disappears, but fall to the default (ZIP / Normal) to close
    // the hole by type.
    CompressChoice {
        name,
        format: format.unwrap_or_default(),
        level: level.unwrap_or_default(),
        password,
        separate,
    }
}

/// Extracts the answer to "move the selected items" from the confirmed values of the optional
/// rows (#1412). False if the row is absent.
fn move_selection_value(kinds: &[ExtraRowKind]) -> bool {
    kinds
        .iter()
        .any(|kind| matches!(kind, ExtraRowKind::MoveSelection(true)))
}

/// Extracts the answer to "Open the new folder after creating it" from the confirmed values of the
/// optional rows (#1483).
fn enter_created_dir_value(kinds: &[ExtraRowKind]) -> bool {
    kinds
        .iter()
        .any(|kind| matches!(kind, ExtraRowKind::EnterCreatedDir(true)))
}

/// The optional rows the destination input dialog of a copy / move carries (#2017 / #1473).
///
/// The order is "name (only for copy / move under another name) → conflict → verification (when
/// `initial_verify` is `Some`)". `initial_verify` is [`TransferVerifyRow::Copy`] (verify after
/// copying) for a copy and [`TransferVerifyRow::Move`] (verify before deleting the source, #2621)
/// for a move, and its value is the initial value of the verification check. With `None` the row
/// is not shown.
///
/// The name row is shown only when `rename_from` is present — if a name field appeared in a plain
/// `C` / `M`, a typo could cause an unintended rename. The assembly and the reading
/// ([`conflict_policy_value`] / [`dest_name_value`]) are placed next to each other (for the same
/// reason as [`compress_rows`]).
fn transfer_dest_rows(
    initial: Option<UnattendedPolicy>,
    rename_from: Option<&str>,
    initial_verify: Option<TransferVerifyRow>,
) -> Vec<ExtraRowKind> {
    let mut rows = Vec::with_capacity(3);
    if let Some(name) = rename_from {
        rows.push(ExtraRowKind::DestName(name.to_string()));
    }
    rows.push(ExtraRowKind::ConflictPolicy(initial));
    match initial_verify {
        Some(TransferVerifyRow::Copy(verify)) => rows.push(ExtraRowKind::VerifyAfterCopy(verify)),
        Some(TransferVerifyRow::Move(verify)) => {
            rows.push(ExtraRowKind::VerifyBeforeSourceDelete(verify));
        }
        None => {}
    }
    rows
}

/// Extracts the verification answer from the confirmed values of the optional rows (the pair of
/// [`transfer_dest_rows`], #1387 / #2621). It returns the value for either the copy's or the
/// move's row, and `None` if there is no row.
fn verify_value(kinds: &[ExtraRowKind]) -> Option<bool> {
    kinds.iter().find_map(|kind| match kind {
        ExtraRowKind::VerifyAfterCopy(v) | ExtraRowKind::VerifyBeforeSourceDelete(v) => Some(*v),
        _ => None,
    })
}

/// Extracts "the name to take at the destination" from the confirmed values of the optional rows
/// (the pair of [`transfer_dest_rows`], #1473). `None` if there is no row. **If the row exists it
/// is `Some` even for an empty string** — how to treat an empty one is the caller's rule (keep the
/// source's name), and folding it into `None` here would make it indistinguishable from "there was
/// no row".
fn dest_name_value(kinds: &[ExtraRowKind]) -> Option<String> {
    kinds.iter().find_map(|kind| match kind {
        ExtraRowKind::DestName(name) => Some(name.clone()),
        _ => None,
    })
}

/// Extracts "the conflict policy of this transfer" from the confirmed values of the optional rows
/// (the pair of [`transfer_dest_rows`]). If there is no row, `None`, equivalent to "Ask".
fn conflict_policy_value(kinds: &[ExtraRowKind]) -> Option<UnattendedPolicy> {
    kinds
        .iter()
        .find_map(|kind| match kind {
            ExtraRowKind::ConflictPolicy(p) => Some(*p),
            _ => None,
        })
        .flatten()
}

/// The optional rows the destination input dialog for creating a link carries (#1342). Fixed at
/// two rows: the "Type" combo and the "Store the target as a relative path (symbolic links only)"
/// check. The order, the assembly and the reading ([`link_mode_value`]) are placed next to each
/// other (for the same reason as [`compress_rows`]).
fn create_link_rows(initial: crate::domain::link::LinkMode) -> Vec<ExtraRowKind> {
    let (choice, relative) = match initial {
        crate::domain::link::LinkMode::Symbolic { relative } => {
            (LinkModeChoice::Symbolic, relative)
        }
        crate::domain::link::LinkMode::HardOrJunction => (LinkModeChoice::HardOrJunction, false),
    };
    vec![
        ExtraRowKind::LinkMode(choice),
        ExtraRowKind::RelativeLink(relative),
    ]
}

/// Extracts "the kind of link" from the confirmed values of the optional rows (the pair of
/// [`create_link_rows`], #1342). The value of the "Store the target as a relative path" check is
/// folded in only when the "Type" combo is `Symbolic`. If there is no row, `Symbolic { relative:
/// false }`.
fn link_mode_value(kinds: &[ExtraRowKind]) -> crate::domain::link::LinkMode {
    let choice = kinds.iter().find_map(|kind| match kind {
        ExtraRowKind::LinkMode(c) => Some(*c),
        _ => None,
    });
    let relative = kinds
        .iter()
        .any(|kind| matches!(kind, ExtraRowKind::RelativeLink(true)));
    match choice {
        Some(LinkModeChoice::HardOrJunction) => crate::domain::link::LinkMode::HardOrJunction,
        Some(LinkModeChoice::Symbolic) | None => {
            crate::domain::link::LinkMode::Symbolic { relative }
        }
    }
}

enum DialogMode {
    Normal,
    History { cursor: usize, saved_text: String },
    RegisteredFolder { cursor: usize, saved_text: String },
}

/// The origin of a rewrite of the input field (#2317). It decides whether to leave the cycling
/// mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditSource {
    /// Written by the cycling through history / bookmarks (and its restore by `Esc`). The writing
    /// side decides the mode.
    Cycling,
    /// The user's keystrokes.
    User,
    /// Selecting or confirming a completion candidate.
    Completion,
}

impl DialogMode {
    /// The mode after the input field is rewritten. A rewrite other than cycling leaves the
    /// cycling.
    ///
    /// Confirming during cycling returns the place chosen by the cycling, not the string in the
    /// input field (`on_command`), so without leaving it both the string the user typed and the
    /// candidate chosen by completion would be discarded, and the user would be carried to a place
    /// other than the visible destination.
    fn after_edit(&mut self, source: EditSource) {
        if source != EditSource::Cycling {
            *self = DialogMode::Normal;
        }
    }
}

/// Subfolder completion of the input field (#2317).
///
/// The state and rules are in [`PathCompletionSession`], the candidate window is
/// [`CandidatePopup`], and the enumeration is done by the main window (asked with
/// [`AppMessage::DialogPathCompletion`] and delivered with [`WM_NF_PATH_COMPLETION_LISTING`]).
/// This only connects them to the messages of the input field.
struct DialogCompletion {
    /// The main window asked to enumerate.
    main: HWND,
    session: PathCompletionSession,
    /// Created after the input field exists (`on_create`).
    popup: Option<CandidatePopup>,
}

struct DialogState {
    window: HWND,
    edit_handle: HWND,
    edit_old_proc: Option<isize>,
    result_path: Option<String>,
    history: Vec<String>,
    mode: DialogMode,
    initial_input: String,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    registered_folder_manager: Arc<RegisteredFolderManager>,
    /// Optional rows (the format choice of #866 / the split size of #868 / the password of #1650).
    /// They are lined up from the top in declaration order, and the layout grows by this many
    /// rows. If empty, the appearance is the same as before #866.
    extra_rows: Vec<ExtraRow>,
    /// Do not accept confirmation while the name field is empty (#1871). Only new folder creation
    /// ([`FileOperationDialog::show_create_dir`]) sets it to true.
    require_name: bool,
    /// Fold the paste of text containing line breaks into one line separated by `" | "` (#1365).
    /// Only new folder creation sets it to true — `|` and line breaks act as "folder name
    /// separators" only there, and for other inputs (paths, names) the paste is left to the input
    /// field's default as before.
    join_pasted_lines: bool,
    /// Whether the input field is being rewritten programmatically. It distinguishes the
    /// `EN_CHANGE` that arrives from the rewrite from keystrokes (it does not start completion
    /// and does not leave the cycling through history / bookmarks).
    programmatic_edit: bool,
    /// Subfolder completion (#2317). `Some` only for the entries with completion enabled.
    completion: Option<DialogCompletion>,
    /// The assist of a single rename (#2676). The name at the time the dialog was opened (the
    /// source of the `Alt+F/W/E` paste). Only [`FileOperationDialog::show_rename`] sets it to
    /// `Some`, and only then do the "Assist" button and the `Alt` keys work — they are not shown
    /// for inputs such as the duplicate name, the tab name or the destination.
    rename_assist: Option<String>,
    /// Whether the input field has not been edited yet since the dialog opened (#2676). Only while
    /// true is an insertion into a full selection read as "to the end of the stem"
    /// ([`insertion_range`]). It drops on a keystroke and on applying an assist.
    assist_pristine: bool,
}

/// Whether confirmation (OK / Enter / Shift+Enter) may be accepted (#1871).
///
/// If `require_name` is false it is always accepted — only new folder creation rejects an empty
/// name, and rename and the extract destination are handled by the caller as before.
fn accepts_confirmation(require_name: bool, name: &str) -> bool {
    !require_name || !name.is_empty()
}

impl DialogState {
    unsafe fn get_state_ptr(window: HWND) -> *const RefCell<DialogState> {
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<DialogState> }
    }

    fn get_edit_text(edit_handle: HWND) -> String {
        unsafe {
            let len = GetWindowTextLengthW(edit_handle);
            let mut buffer = vec![0u16; (len + 1) as usize];
            let _ = GetWindowTextW(edit_handle, &mut buffer);
            String::from_utf16_lossy(&buffer[..len as usize])
        }
    }

    fn set_edit_text(edit_handle: HWND, text: &str) {
        let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));
            let len = text.encode_utf16().count();
            let _ = SendMessageW(
                edit_handle,
                EM_SETSEL,
                Some(WPARAM(len)),
                Some(LPARAM(len as isize)),
            );
        }
    }

    /// Rewrites the input field programmatically (cycling through history / bookmarks, the restore
    /// by `Esc`).
    ///
    /// It writes after releasing the borrow, so the `EN_CHANGE` reaches `on_message` (to match the
    /// enabled / disabled state of OK). So that it is not taken for a keystroke,
    /// `programmatic_edit` is set only while writing.
    fn write_edit_programmatically(cell: &RefCell<DialogState>, text: &str) {
        let edit_handle = {
            let mut state = cell.borrow_mut();
            state.programmatic_edit = true;
            state.edit_handle
        };
        Self::set_edit_text(edit_handle, text);
        cell.borrow_mut().programmatic_edit = false;
    }

    /// Maps the effects of completion onto the screen and the main window (#2317).
    ///
    /// It writes while still borrowing `self`, so the `EN_CHANGE` of the `SetText` rewrite is
    /// rejected by the `try_borrow_mut` of `dialog_wnd_proc` and does not reach `on_message` (it
    /// does not come back to completion as a keystroke). The two things that `EN_CHANGE` would
    /// have done — leaving the cycling mode and the enabled / disabled state of OK — are done
    /// here.
    fn apply_completion(&mut self, window: HWND, effects: Vec<CompletionEffect>) {
        let (edit_handle, font) = (self.edit_handle, self.h_font);
        let Some(completion) = self.completion.as_mut() else {
            return;
        };
        let mut wrote = false;
        for effect in effects {
            match effect {
                CompletionEffect::SetText(text) => {
                    Self::set_edit_text(edit_handle, &text);
                    self.mode.after_edit(EditSource::Completion);
                    wrote = true;
                }
                CompletionEffect::Show { items, selected } => {
                    if let Some(popup) = completion.popup.as_mut() {
                        popup.show(&items, selected, font);
                    }
                }
                CompletionEffect::Select(index) => {
                    if let Some(popup) = completion.popup.as_ref() {
                        popup.select(index);
                    }
                }
                CompletionEffect::Hide => {
                    if let Some(popup) = completion.popup.as_ref() {
                        popup.hide();
                    }
                }
                // Send to the main window synchronously. The receiving side of the main window only
                // dispatches the enumeration and does not send anything back to this dialog (the
                // result arrives later from `TreeExpandComplete`).
                CompletionEffect::Request(parent_text) => {
                    send_app_message(
                        completion.main,
                        AppMessage::DialogPathCompletion(DialogPathCompletionRequest::Start {
                            dialog: window,
                            parent_text,
                            location_aliases: completion.session.location_aliases(),
                        }),
                    );
                }
                CompletionEffect::Cancel => {
                    send_app_message(
                        completion.main,
                        AppMessage::DialogPathCompletion(DialogPathCompletionRequest::Cancel {
                            dialog: window,
                        }),
                    );
                }
            }
        }
        if wrote {
            self.sync_ok_enabled(window);
        }
    }

    /// Applies one assist to the input field (#2676). Does nothing unless this is a rename entry.
    ///
    /// It writes with `EM_REPLACESEL` (WPARAM = TRUE), so `Ctrl+Z` can undo it. The caller still
    /// borrows `self`, so the `EN_CHANGE` of the rewrite is rejected by the borrow in
    /// `dialog_wnd_proc` and does not reach `on_message`. The "leave the cycling mode" that it
    /// would have done is done here — without it, when a cleanup is applied during cycling through
    /// the history, confirming would return the history item instead of the cleaned-up string.
    fn apply_assist(&mut self, window: HWND, action: AssistAction) {
        let Some(original) = self.rename_assist.as_deref() else {
            return;
        };
        let edit = self.edit_handle;
        let text = Self::get_edit_text(edit);
        let (mut start, mut end) = (0u32, 0u32);
        unsafe {
            let _ = SendMessageW(
                edit,
                EM_GETSEL,
                Some(WPARAM(&mut start as *mut u32 as usize)),
                Some(LPARAM(&mut end as *mut u32 as isize)),
            );
        }
        let plan = plan_assist(
            action,
            &text,
            (start as usize, end as usize),
            self.assist_pristine,
            original,
            &chrono::Local::now(),
        );
        if let Some(plan) = plan {
            let wide: Vec<u16> = plan.text.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    edit,
                    EM_SETSEL,
                    Some(WPARAM(plan.range.0)),
                    Some(LPARAM(plan.range.1 as isize)),
                );
                let _ = SendMessageW(
                    edit,
                    EM_REPLACESEL,
                    Some(WPARAM(1)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
                if let Some(caret) = plan.caret {
                    let _ = SendMessageW(
                        edit,
                        EM_SETSEL,
                        Some(WPARAM(caret)),
                        Some(LPARAM(caret as isize)),
                    );
                }
            }
            self.mode.after_edit(EditSource::User);
            self.assist_pristine = false;
            self.sync_ok_enabled(window);
        }
        unsafe {
            let _ = SetFocus(Some(edit));
        }
    }

    /// Shows the menu right below the "Assist" button and returns the chosen assist (#2676).
    fn pick_assist(window: HWND) -> Option<AssistAction> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for (index, entry) in AssistAction::MENU.iter().enumerate() {
                let Some(action) = entry else {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    continue;
                };
                let label = crate::infrastructure::i18n::tr(action.label_key());
                let text = match action.alt_key() {
                    Some(key) => format!("{label}\tAlt+{}", key as char),
                    None => label,
                };
                let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    ID_ASSIST_MENU_FIRST + index,
                    PCWSTR(wide.as_ptr()),
                );
            }
            let mut rect = RECT::default();
            if let Ok(button) = GetDlgItem(Some(window), ID_RENAME_ASSIST) {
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
            AssistAction::from_menu_id(usize::try_from(chosen.0).ok()?)
        }
    }

    /// Whether the candidates are open (#2317). The condition under which the meaning of `↑` /
    /// `↓` / `Tab` / `Esc` changes.
    fn completion_open(&self) -> bool {
        self.completion
            .as_ref()
            .is_some_and(|completion| completion.session.is_open())
    }

    /// Closes the candidates (focus loss, moving or deactivating the dialog). The list already
    /// fetched is kept.
    fn dismiss_completion(&mut self, window: HWND) {
        if let Some(effects) = self
            .completion
            .as_mut()
            .and_then(|completion| completion.session.dismiss())
        {
            self.apply_completion(window, effects);
        }
    }

    /// Keys while the candidates are open (#2317). Returns `true` if consumed.
    ///
    /// `↑` / `↓` select a candidate, `Tab` (without `Shift`) confirms and goes to the next level,
    /// and `Esc` closes only the candidates. If they are closed it does nothing and returns `false`
    /// (leaving the existing cycling through history / bookmarks, focus cycle and canceling
    /// the dialog).
    fn on_completion_key(&mut self, window: HWND, vk: u16) -> bool {
        let text = Self::get_edit_text(self.edit_handle);
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let Some(completion) = self.completion.as_mut() else {
            return false;
        };
        let effects = match vk {
            v if v == VK_DOWN.0 => completion.session.move_selection(true),
            v if v == VK_UP.0 => completion.session.move_selection(false),
            v if v == VK_TAB.0 && !shift => completion.session.accept(&text),
            v if v == VK_ESCAPE.0 => completion.session.dismiss(),
            _ => None,
        };
        let Some(effects) = effects else {
            return false;
        };
        self.apply_completion(window, effects);
        true
    }

    unsafe extern "system" fn edit_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let parent_hwnd =
            unsafe { HWND(GetWindowLongPtrW(window, GWLP_USERDATA) as *mut std::ffi::c_void) };
        let state_ptr = unsafe { Self::get_state_ptr(parent_hwnd) };
        if state_ptr.is_null() {
            unsafe {
                return DefWindowProcW(window, message, wparam, lparam);
            }
        }

        let old_proc = unsafe { GetPropW(window, w!("old_proc")).0 as isize };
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

        // Only while the candidates are open does the input field receive `Tab` and `Esc` (#2317).
        // The modal loop's `IsDialogMessageW` handles them without delivering them to the input
        // field (`Tab` is focus cycle, `Esc` is `IDCANCEL`), so writing only the `WM_KEYDOWN`
        // branch would never be reached (the same kind of problem as #1410).
        if message == WM_GETDLGCODE {
            let code = call_old(message, wparam, lparam);
            let msg = lparam.0 as *const MSG;
            let wants = !msg.is_null() && {
                let msg = unsafe { &*msg };
                let vk = msg.wParam.0 as u16;
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                msg.message == WM_KEYDOWN
                    && ((vk == VK_TAB.0 && !shift) || vk == VK_ESCAPE.0)
                    && unsafe { (*state_ptr).try_borrow() }
                        .is_ok_and(|state| state.completion_open())
            };
            return if wants {
                LRESULT(code.0 | DLGC_WANTMESSAGE as isize)
            } else {
                code
            };
        }

        // New folder creation (#1365): fold a multi-line paste into one line separated by
        // `" | "` and insert it. A single-line input field's default paste drops everything after
        // the line break / inserts it as a symbol, so the use of "pasting a newline-separated
        // list" to create one folder per line does not work. Text without a line break is left to
        // the default paste (the behavior of replacing the selection and of undo is not changed).
        if message == WM_PASTE
            && unsafe { (*state_ptr).try_borrow() }.is_ok_and(|state| state.join_pasted_lines)
            && let Some(text) =
                crate::presentation::itemviews::clipboard::get_clipboard_text(window)
            && crate::domain::bulk_dir_spec::contains_line_break(&text)
        {
            let joined = crate::domain::bulk_dir_spec::join_pasted_lines(&text);
            let wide: Vec<u16> = joined.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                // wParam = TRUE: lets undo (Ctrl+Z) return to before the paste.
                let _ = SendMessageW(
                    window,
                    EM_REPLACESEL,
                    Some(WPARAM(1)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
            return LRESULT(0);
        }

        if message == WM_KILLFOCUS
            && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
        {
            state.dismiss_completion(parent_hwnd);
        }

        // `Alt+F/W/E` of a single rename (#2676): paste the whole name / stem / extension at the
        // time the dialog was opened. `Alt` + letter reaches the input field as `WM_SYSKEYDOWN`
        // (bit 29 means `Alt` is pressed). The paired `WM_SYSCHAR` stays in the queue and, if left,
        // a beep sounds because of the mnemonic mismatch, so discard it.
        if message == WM_SYSKEYDOWN
            && lparam.0 & (1 << 29) != 0
            && unsafe { GetKeyState(VK_CONTROL.0 as i32) } >= 0
            && let Some(action) = AssistAction::from_alt_key(wparam.0 as u16)
            && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
            && state.rename_assist.is_some()
        {
            state.apply_assist(parent_hwnd, action);
            drop(state);
            let mut pending = MSG::default();
            unsafe {
                let _ = PeekMessageW(
                    &mut pending,
                    Some(window),
                    WM_SYSCHAR,
                    WM_SYSCHAR,
                    PM_REMOVE,
                );
            }
            return LRESULT(0);
        }

        if message == WM_KEYDOWN {
            let vk = wparam.0 as u16;

            if [VK_UP.0, VK_DOWN.0, VK_TAB.0, VK_ESCAPE.0].contains(&vk)
                && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
                && state.on_completion_key(parent_hwnd, vk)
            {
                drop(state);
                if vk == VK_TAB.0 || vk == VK_ESCAPE.0 {
                    // The paired `WM_CHAR` (`\t` / ESC) is spent. If it reaches the input field, a
                    // beep sounds.
                    let mut pending = MSG::default();
                    unsafe {
                        let _ =
                            PeekMessageW(&mut pending, Some(window), WM_CHAR, WM_CHAR, PM_REMOVE);
                    }
                }
                return LRESULT(0);
            }

            if vk == VK_RETURN.0 {
                unsafe {
                    let _ = SendMessageW(
                        parent_hwnd,
                        WM_COMMAND,
                        Some(WPARAM(crate::presentation::constants::id::ID_OK as usize)),
                        Some(LPARAM(0)),
                    );
                }
                return LRESULT(0);
            }

            if vk == VK_ESCAPE.0
                && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
            {
                let saved = match &state.mode {
                    DialogMode::Normal => None,
                    DialogMode::History { saved_text, .. } => Some(saved_text.clone()),
                    DialogMode::RegisteredFolder { saved_text, .. } => Some(saved_text.clone()),
                };
                if let Some(text) = saved {
                    state.mode = DialogMode::Normal;
                    drop(state);
                    Self::write_edit_programmatically(unsafe { &*state_ptr }, &text);
                    return LRESULT(0);
                }
            }

            if (vk == VK_UP.0 || vk == VK_DOWN.0)
                && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
            {
                let edit_handle = state.edit_handle;

                match &state.mode {
                    DialogMode::Normal => {
                        if vk == VK_UP.0 {
                            // Transition to history mode
                            if state.history.is_empty() {
                                return LRESULT(0);
                            }
                            let saved_text = Self::get_edit_text(edit_handle);
                            let first = state.history[0].clone();
                            let first_display = VirtualPath::from_string(&first).address_bar_path();
                            state.mode = DialogMode::History {
                                cursor: 0,
                                saved_text,
                            };
                            drop(state);
                            Self::write_edit_programmatically(
                                unsafe { &*state_ptr },
                                &first_display,
                            );
                        } else {
                            // Transition to bookmark mode
                            let folders = state.registered_folder_manager.get();
                            if folders.is_empty() {
                                return LRESULT(0);
                            }
                            let saved_text = Self::get_edit_text(edit_handle);
                            let first = folders[0].path.clone();
                            let first_display = VirtualPath::from_string(&first).address_bar_path();
                            state.mode = DialogMode::RegisteredFolder {
                                cursor: 0,
                                saved_text,
                            };
                            drop(state);
                            Self::write_edit_programmatically(
                                unsafe { &*state_ptr },
                                &first_display,
                            );
                        }
                    }

                    DialogMode::History { cursor, saved_text } => {
                        let cursor = *cursor;
                        let saved_text = saved_text.clone();
                        let history_len = state.history.len();

                        if vk == VK_UP.0 {
                            // To an older history entry (stops at the end)
                            if cursor + 1 < history_len {
                                let new_cursor = cursor + 1;
                                let path = state.history[new_cursor].clone();
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::History {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::write_edit_programmatically(unsafe { &*state_ptr }, &display);
                            }
                        } else {
                            // To a newer history entry, or back to Normal
                            if cursor == 0 {
                                state.mode = DialogMode::Normal;
                                drop(state);
                                Self::write_edit_programmatically(
                                    unsafe { &*state_ptr },
                                    &saved_text,
                                );
                            } else {
                                let new_cursor = cursor - 1;
                                let path = state.history[new_cursor].clone();
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::History {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::write_edit_programmatically(unsafe { &*state_ptr }, &display);
                            }
                        }
                    }

                    DialogMode::RegisteredFolder { cursor, saved_text } => {
                        let cursor = *cursor;
                        let saved_text = saved_text.clone();
                        let folders = state.registered_folder_manager.get();

                        if vk == VK_DOWN.0 {
                            // To the next bookmark (stops at the end)
                            if cursor + 1 < folders.len() {
                                let new_cursor = cursor + 1;
                                let path = folders[new_cursor].path.clone();
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::RegisteredFolder {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::write_edit_programmatically(unsafe { &*state_ptr }, &display);
                            }
                        } else {
                            // To the previous bookmark, or back to Normal
                            if cursor == 0 {
                                state.mode = DialogMode::Normal;
                                drop(state);
                                Self::write_edit_programmatically(
                                    unsafe { &*state_ptr },
                                    &saved_text,
                                );
                            } else {
                                let new_cursor = cursor - 1;
                                let path = folders[new_cursor].path.clone();
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::RegisteredFolder {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::write_edit_programmatically(unsafe { &*state_ptr }, &display);
                            }
                        }
                    }
                }

                return LRESULT(0);
            }
        }

        call_old(message, wparam, lparam)
    }

    /// The rectangle of the body control of an optional row (at the actual DPI). Both creation and
    /// a DPI change go through **the same expression**.
    ///
    /// A row without a label (a check box) extends left over the label column — it draws its text
    /// itself, so leaving the label column empty would make the row look shifted right by 64
    /// logical px.
    fn extra_control_rect(index: usize, shape: &ExtraShape, dpi: u32) -> (i32, i32, i32, i32) {
        let s = |v: i32| v * dpi as i32 / 96;
        let x = if shape.has_label() {
            s(DIALOG_MARGIN_X) + s(EXTRA_LABEL_W) + s(EXTRA_LABEL_GAP)
        } else {
            s(DIALOG_MARGIN_X)
        };
        // A check box takes the whole slot; the others sit in the middle of it (#2988).
        let inset = if matches!(shape, ExtraShape::Checkbox) {
            0
        } else {
            s(EXTRA_ROW_INSET)
        };
        (
            x,
            s(extra_row_y_96(index)) + inset,
            s(DIALOG_WIDTH) - s(DIALOG_MARGIN_X) - x,
            s(shape.create_h()),
        )
    }

    /// The rectangle of the label of an optional row (at the actual DPI).
    fn extra_label_rect(index: usize, dpi: u32) -> (i32, i32, i32, i32) {
        let s = |v: i32| v * dpi as i32 / 96;
        (
            s(DIALOG_MARGIN_X),
            // The label is lowered a little so that its text lines up with the body's text.
            s(extra_row_y_96(index)) + s(EXTRA_ROW_INSET) + s(4),
            s(EXTRA_LABEL_W),
            s(EXTRA_CONTROL_H),
        )
    }

    /// Creates row `index`. Returns the HWNDs of the label (only for rows that have one) and the
    /// body.
    unsafe fn create_extra_row(
        window: HWND,
        h_font: HFONT,
        dpi: u32,
        index: usize,
        kind: &ExtraRowKind,
    ) -> anyhow::Result<ExtraRowHandles> {
        let shape = kind.shape();
        let text = crate::infrastructure::i18n::tr(kind.text_key());
        let label = if shape.has_label() {
            let (label_x, label_y, label_w, label_h) = Self::extra_label_rect(index, dpi);
            Some(
                ControlBuilder::new(window, dpi)
                    .class(windows::core::w!("STATIC"))
                    .text(&text)
                    .style(WS_CHILD | WS_VISIBLE)
                    .rect_raw(label_x, label_y, label_w, label_h)
                    .id(id_extra_label(index))
                    .build()?,
            )
        } else {
            None
        };

        let (x, y, w, h) = Self::extra_control_rect(index, &shape, dpi);
        let mut builder = ControlBuilder::new(window, dpi)
            .rect_raw(x, y, w, h)
            .id(id_extra_control(index));
        builder = match &shape {
            // Only the size row is editable (`CBS_DROPDOWN`). The format accepts nothing but the
            // candidates.
            ExtraShape::Combo { editable } => {
                let combo_kind = if *editable {
                    CBS_DROPDOWN
                } else {
                    CBS_DROPDOWNLIST
                };
                builder
                    .class(windows::core::w!("COMBOBOX"))
                    .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(combo_kind as u32))
            }
            // Without `ES_AUTOHSCROLL`, a single-line EDIT discards key input at the right edge of
            // the display width (#985). Required because both a password and a name can be longer
            // than the display width.
            ExtraShape::Edit { password, numeric } => {
                let mut style = WS_CHILD
                    | WS_VISIBLE
                    | WINDOW_STYLE(windows::Win32::UI::WindowsAndMessaging::ES_AUTOHSCROLL as u32);
                if *password {
                    style |= WINDOW_STYLE(ES_PASSWORD as u32);
                }
                // The EDIT itself rejects keystrokes other than digits (a paste gets through, so
                // the validation of the value is on the caller).
                if *numeric {
                    style |=
                        WINDOW_STYLE(windows::Win32::UI::WindowsAndMessaging::ES_NUMBER as u32);
                }
                builder
                    .class(windows::core::w!("EDIT"))
                    .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                    .style(style)
            }
            // The button itself holds the text (no label is created on the left). `WS_TABSTOP` is
            // set from the class (#1682), so it is not specified here.
            ExtraShape::Checkbox => builder
                .class(windows::core::w!("BUTTON"))
                .text(&text)
                // `BS_MULTILINE` wraps a long caption (de needs two lines), and `BS_VCENTER` keeps
                // a one-line caption in the middle of the taller slot (#2988).
                .style(
                    WS_CHILD
                        | WS_VISIBLE
                        | WINDOW_STYLE(BS_AUTOCHECKBOX as u32)
                        | WINDOW_STYLE(BS_MULTILINE as u32)
                        | WINDOW_STYLE(BS_VCENTER as u32),
                ),
        };
        let control = builder.build()?;

        unsafe {
            for h in label.into_iter().chain(std::iter::once(control)) {
                let _ = SendMessageW(
                    h,
                    WM_SETFONT,
                    Some(WPARAM(h_font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }

            for item in kind.items() {
                let text: Vec<u16> = item.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = SendMessageW(
                    control,
                    CB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(text.as_ptr() as isize)),
                );
            }
            if let Some(index) = kind.initial_index() {
                let _ = SendMessageW(control, CB_SETCURSEL, Some(WPARAM(index)), Some(LPARAM(0)));
            }
            // Kinds initialized by a string (the editable combo, the password) do not use the
            // selection of a candidate (a value that is not among the candidates can also be the
            // initial value = an arbitrary size typed by hand can be shown as it is).
            // `set_edit_text` is not used because the `EM_SETSEL` it sends next is for EDIT only
            // and has no effect on a COMBOBOX (it would merely be ignored, but a form that sends
            // an ineffective message is not left in place).
            if let Some(text) = kind.initial_text() {
                let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = SetWindowTextW(control, PCWSTR(wide.as_ptr()));
            }
            if let Some(checked) = kind.initial_check() {
                Self::set_checked(control, checked);
            }
        }

        Ok((label, control))
    }

    /// The format the format row currently points at. `None` for a dialog without a format row.
    fn current_format(&self) -> Option<ArchiveFormat> {
        self.extra_rows.iter().find_map(|row| match row.kind {
            ExtraRowKind::Format(format) => Some(format),
            _ => None,
        })
    }

    /// Matches whether the password row is usable to the format currently selected (#1650).
    ///
    /// The row is expressed by **disabling** it rather than showing and hiding it because showing
    /// and hiding would move the dialog's height and the position of the rows below every time the
    /// format changes. With graying out, the layout stays still while it remains visible that
    /// "this format cannot use it".
    ///
    /// **When disabling it, the contents are cleared too.** A disabled `EDIT` cannot be retyped,
    /// so if the key were left in place and the format switched to a tar family, then after
    /// hitting the rejection at confirmation ([`CompressOptions::new`]) the user would be in a
    /// dead end where neither "delete the password" nor "choose a supported format" can be done on
    /// the spot (the only way to clear it is to switch the format back first). If it is cleared, a
    /// tar family passes through without a key as it is, and the rejection remains only on the
    /// route where **a tar extension is typed into the name field while the field is enabled**.
    ///
    /// For a dialog without a format row (split, rename) it does nothing — there is no password
    /// row either, so the scan ends as a no-op.
    ///
    /// [`CompressOptions::new`]: crate::domain::archive_format::CompressOptions::new
    fn sync_password_row_enabled(&mut self) {
        let Some(format) = self.current_format() else {
            return;
        };
        let enabled = format.supports_password();
        for row in self.extra_rows.iter_mut() {
            let ExtraRowKind::Password(text) = &mut row.kind else {
                continue;
            };
            unsafe {
                let _ = EnableWindow(row.control, enabled);
            }
            if !enabled {
                // The held `text` is re-read only at confirmation, so **do not judge by whether it
                // is empty**. Keystrokes exist only on the control side, and even if the held
                // value is empty something may remain in the field.
                text.clear();
                unsafe {
                    let _ = SetWindowTextW(row.control, w!(""));
                }
            }
        }
    }

    /// Whether the check box is checked now (#1412).
    fn is_checked(control: HWND) -> bool {
        let state = unsafe { SendMessageW(control, BM_GETCHECK, None, None) };
        state.0 as usize == BST_CHECKED
    }

    /// Sets the check state of the check box (#1412).
    fn set_checked(control: HWND, checked: bool) {
        let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
        unsafe {
            let _ = SendMessageW(control, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
        }
    }

    /// The position of the combo's current selection. `None` when there is no selection
    /// (`CB_ERR` = -1).
    fn selected_index(combo: HWND) -> Option<usize> {
        let index = unsafe { SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))) };
        usize::try_from(index.0).ok()
    }

    /// Looks up the format from the combo's current selection. `None` when there is no selection
    /// (`CB_ERR`).
    fn selected_format(combo: HWND) -> Option<ArchiveFormat> {
        Self::selected_index(combo).and_then(|i| ArchiveFormat::ALL.get(i).copied())
    }

    /// Swaps the candidates of the compression level row to match the format currently selected
    /// (#1454).
    ///
    /// The levels that can be chosen differ by format ([`ArchiveFormat::compression_levels`]), so
    /// merely switching enabled / disabled as with the password row is not enough — if "Store (no
    /// compression)" stayed in the list for `.tar.gz`, it could be selected. The contents are
    /// swapped wholesale.
    ///
    /// **The selection is kept as far as possible** ([`ArchiveFormat::nearest_level`]). If the
    /// user chose "Best" with ZIP and then moved to `.tar.xz`, being put back to "Normal" every
    /// time would force choosing again. For a level that falls out of the candidates ("Store (no
    /// compression)" of `.tar.gz`), the level it was moved to is also put into the held value —
    /// this dialog promises to return what is visible as it is, so it does not take the form where
    /// only the held value remembers the original value.
    ///
    /// For TAR, which has no compression, the candidates become empty and the field is disabled.
    /// The held level stays as it is, so switching the format back restores the original
    /// selection.
    fn sync_level_row(&mut self) {
        let Some(format) = self.current_format() else {
            return;
        };
        for row in self.extra_rows.iter_mut() {
            let ExtraRowKind::Level { selected, choices } = &mut row.kind else {
                continue;
            };
            let (levels, kept) = level_row_state(format, *selected);
            if let Some(level) = kept {
                *selected = level;
            }
            unsafe {
                let _ = EnableWindow(row.control, !levels.is_empty());
            }
            if choices.as_slice() == levels {
                continue;
            }
            *choices = levels.to_vec();

            unsafe {
                let _ = SendMessageW(row.control, CB_RESETCONTENT, None, None);
            }
            for level in levels {
                let text: Vec<u16> = crate::infrastructure::i18n::tr(level.label_key())
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                unsafe {
                    let _ = SendMessageW(
                        row.control,
                        CB_ADDSTRING,
                        Some(WPARAM(0)),
                        Some(LPARAM(text.as_ptr() as isize)),
                    );
                }
            }
            if let Some(index) = kept.and_then(|level| levels.iter().position(|l| *l == level)) {
                unsafe {
                    let _ = SendMessageW(
                        row.control,
                        CB_SETCURSEL,
                        Some(WPARAM(index)),
                        Some(LPARAM(0)),
                    );
                }
            }
        }
    }

    /// Matches the enabled / disabled state of the OK button to the contents of the name field
    /// (#1871).
    ///
    /// **This is appearance, not a gate.** What actually stops confirmation is the `ID_OK` branch
    /// of `on_command` ([`accepts_confirmation`]); this exists only so that looking at the button
    /// tells "why Enter does not work". It does nothing for a dialog whose `require_name` is
    /// false.
    fn sync_ok_enabled(&self, window: HWND) {
        if !self.require_name {
            return;
        }
        let name = Self::get_edit_text(self.edit_handle);
        unsafe {
            if let Ok(ok_btn) = GetDlgItem(Some(window), crate::presentation::constants::id::ID_OK)
            {
                let _ = EnableWindow(ok_btn, accepts_confirmation(self.require_name, &name));
            }
        }
    }

    /// The rectangle of the "Assist" button (at the actual DPI, #2676). Both creation and a DPI
    /// change go through the same expression. The vertical position and size match OK / Cancel,
    /// and the left edge matches the input field.
    fn assist_button_rect(rows: usize, dpi: u32) -> (i32, i32, i32, i32) {
        let s = |v: i32| v * dpi as i32 / 96;
        (
            s(DIALOG_MARGIN_X),
            s(button_y_96(rows)),
            s(ASSIST_BUTTON_W),
            s(BUTTON_HEIGHT),
        )
    }

    unsafe fn create_controls(
        window: HWND,
        h_font: HFONT,
        dpi: u32,
        extra: &[ExtraRowKind],
        rename_assist: bool,
    ) -> anyhow::Result<(HWND, Vec<ExtraRowHandles>)> {
        let s = |v: i32| v * dpi as i32 / 96;

        // Edit Box (the width is computed as DIALOG_WIDTH - DIALOG_MARGIN_X * 2 with each part
        // scaled individually)
        let edit_w = s(DIALOG_WIDTH) - s(DIALOG_MARGIN_X) * 2;
        // If it is dropped from the Tab order, once the focus has moved to another control the
        // keyboard cannot return here (a "go back" operation became necessary only after the
        // format combo #866 was added). `ControlBuilder` sets `WS_TABSTOP` from the class (#1682).
        let edit_h = ControlBuilder::new(window, dpi)
            .class(windows::core::w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WINDOW_STYLE(windows::Win32::UI::WindowsAndMessaging::ES_AUTOHSCROLL as u32),
            )
            .rect_raw(s(DIALOG_MARGIN_X), s(EDIT_Y), edit_w, s(EDIT_H))
            .build()?;

        unsafe {
            let _ = SendMessageW(
                edit_h,
                WM_SETFONT,
                Some(WPARAM(h_font.0 as usize)),
                Some(LPARAM(1)),
            );
        }

        // Rows are created in declaration order. The Tab cycle follows the creation order (Z
        // order), so it goes name field → each row → OK/Cancel.
        let mut extra_handles = Vec::with_capacity(extra.len());
        for (index, kind) in extra.iter().enumerate() {
            extra_handles
                .push(unsafe { Self::create_extra_row(window, h_font, dpi, index, kind)? });
        }

        use crate::presentation::constants::id;

        let button_y = s(button_y_96(extra.len()));
        // The "Assist" of a single rename (#2676) is at the left end of the button band. It adds no
        // row, so the height does not change. It is created before OK / Cancel, so the Tab cycle
        // goes input field → Assist → OK → Cancel.
        if rename_assist {
            let (x, y, w, h) = Self::assist_button_rect(extra.len(), dpi);
            let button = ControlBuilder::new(window, dpi)
                .class(windows::core::w!("BUTTON"))
                .text(&crate::fl!("op-rename-assist-button"))
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(x, y, w, h)
                .id(ID_RENAME_ASSIST)
                .build()?;
            unsafe {
                let _ = SendMessageW(
                    button,
                    WM_SETFONT,
                    Some(WPARAM(h_font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }

        // OK/Cancel Buttons (right-aligned)
        let x_positions = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH), 2, dpi);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_positions[0],
            button_y,
            x_positions[1],
            button_y,
            h_font,
            dpi,
        )?;

        DialogHelper::apply_font_to_controls(window, &[id::ID_OK, id::ID_CANCEL], h_font);
        Ok((edit_h, extra_handles))
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (h_font, initial_input, dpi) = (self.h_font, self.initial_input.clone(), self.dpi);
        let initial_extra: Vec<ExtraRowKind> =
            self.extra_rows.iter().map(|r| r.kind.clone()).collect();

        let controls_res = unsafe {
            Self::create_controls(
                window,
                h_font,
                dpi,
                &initial_extra,
                self.rename_assist.is_some(),
            )
        };
        let (edit_h, extra_handles) = match controls_res {
            Ok(v) => v,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                return LRESULT(-1);
            }
        };

        for (row, (label, control)) in self.extra_rows.iter_mut().zip(extra_handles) {
            row.label = label;
            row.control = control;
        }
        // Match the rows that depend on the format (password, compression level) to the initial
        // selection.
        self.sync_password_row_enabled();
        self.sync_level_row();

        self.window = window;
        self.edit_handle = edit_h;
        // Batch creation (#1365) pastes a whole copy of a folder structure. The input field's
        // default limit (about 30,000 characters) applies to `EM_REPLACESEL` just as it does to
        // keystrokes, and silently drops the excess **in the middle of a name** — the truncated
        // last item would be created as a folder with a different name. 0 removes the limit.
        if self.join_pasted_lines {
            unsafe {
                let _ = SendMessageW(edit_h, EM_SETLIMITTEXT, Some(WPARAM(0)), Some(LPARAM(0)));
            }
        }
        if let Some(completion) = self.completion.as_mut() {
            completion.popup = Some(CandidatePopup::new(window, edit_h));
        }

        // Subclass Edit control
        let old_proc = unsafe {
            SetWindowLongPtrW(
                edit_h,
                GWLP_WNDPROC,
                Self::edit_subclass_proc as *const () as usize as isize,
            )
        };
        self.edit_old_proc = Some(old_proc);
        unsafe {
            let _ = SetPropW(
                edit_h,
                w!("old_proc"),
                Some(windows::Win32::Foundation::HANDLE(old_proc as *mut _)),
            );
            SetWindowLongPtrW(edit_h, GWLP_USERDATA, window.0 as isize);
        }

        let edit_handle = edit_h;

        let text_wide: Vec<u16> = initial_input
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));
            let _ = SendMessageW(edit_handle, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        // The initial focus goes to the name row if there is one (#1473; what the user wants to
        // change is the name), otherwise to the input field as before. Both are fully selected, so
        // typing replaces them.
        let focus_target = initial_focus_row(self.extra_rows.iter().map(|r| &r.kind))
            .map(|index| self.extra_rows[index].control)
            .unwrap_or(edit_handle);
        unsafe {
            if focus_target != edit_handle {
                let _ = SendMessageW(focus_target, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
            let _ = SetFocus(Some(focus_target));
        }
        // New folder creation starts with an empty initial value, so OK starts disabled when the
        // dialog opens (#1871).
        self.sync_ok_enabled(window);

        LRESULT(0)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let s = |v: i32| v * new_dpi as i32 / 96;

        unsafe {
            use crate::presentation::constants::id as const_id;

            // Move the dialog itself to the suggested size and position
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
                    0x0004 | 0x0010, // SWP_NOZORDER | SWP_NOACTIVATE
                ),
            );

            // Recreate the font at the new DPI size and apply it to all controls
            if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
                if let Some(old) = self.owned_font.take() {
                    let _ = DeleteObject(old.into());
                }
                self.owned_font = Some(new_font);
                self.h_font = new_font;
                DialogHelper::apply_font_to_controls(
                    window,
                    &[const_id::ID_OK, const_id::ID_CANCEL, ID_RENAME_ASSIST],
                    new_font,
                );
                // Apply the font to the EditBox too
                let _ = SendMessageW(
                    self.edit_handle,
                    WM_SETFONT,
                    Some(WPARAM(new_font.0 as usize)),
                    Some(LPARAM(1)),
                );
                // The optional rows can be looked up by control ID (left to
                // `apply_font_to_controls`).
                let extra_ids: Vec<i32> = (0..self.extra_rows.len())
                    .flat_map(|i| [id_extra_label(i), id_extra_control(i)])
                    .collect();
                DialogHelper::apply_font_to_controls(window, &extra_ids, new_font);
            }

            // Reposition the EditBox (GWLP_USERDATA holds the parent HWND, so do not touch it)
            let _ = MoveWindow(
                self.edit_handle,
                s(DIALOG_MARGIN_X),
                s(EDIT_Y),
                s(DIALOG_WIDTH) - s(DIALOG_MARGIN_X) * 2,
                s(EDIT_H),
                true,
            );

            // Reposition the optional rows (built with **the same expression** as at creation. If
            // the way of deciding the position split into two places, fixing only one of them
            // would cause a shift only at the moment of crossing a DPI)
            for (index, row) in self.extra_rows.iter().enumerate() {
                if let Some(label) = row.label {
                    let (lx, ly, lw, lh) = Self::extra_label_rect(index, new_dpi);
                    let _ = MoveWindow(label, lx, ly, lw, lh, true);
                }
                let (cx, cy, cw, ch) = Self::extra_control_rect(index, &row.kind.shape(), new_dpi);
                let _ = MoveWindow(row.control, cx, cy, cw, ch, true);
            }

            // Reposition the OK/Cancel buttons
            let button_y = s(button_y_96(self.extra_rows.len()));
            let btn_w = new_dpi as i32; // dialog_helper::BUTTON_WIDTH (96) * new_dpi / 96
            let btn_h = s(BUTTON_HEIGHT);
            let x_positions = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH), 2, new_dpi);

            if let Ok(ok_btn) = GetDlgItem(Some(window), const_id::ID_OK) {
                let _ = MoveWindow(ok_btn, x_positions[0], button_y, btn_w, btn_h, true);
            }
            if let Ok(cancel_btn) = GetDlgItem(Some(window), const_id::ID_CANCEL) {
                let _ = MoveWindow(cancel_btn, x_positions[1], button_y, btn_w, btn_h, true);
            }
            if self.rename_assist.is_some()
                && let Ok(assist_btn) = GetDlgItem(Some(window), ID_RENAME_ASSIST)
            {
                let (x, y, w, h) = Self::assist_button_rect(self.extra_rows.len(), new_dpi);
                let _ = MoveWindow(assist_btn, x, y, w, h, true);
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

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        use crate::presentation::constants::id as const_id;

        if id == const_id::ID_OK {
            // Confirming while holding Shift checks the "move the selected items" row and then
            // confirms (#1412).
            //
            // **The judgment is placed here (the merge point of confirmation).** If it looked at
            // `VK_RETURN` of `WM_KEYDOWN` in the input field's subclass, it would never be reached
            // at runtime — the modal loop's `IsDialogMessageW` handles Enter first and posts
            // `WM_COMMAND`(ID_OK) without delivering `WM_KEYDOWN` to the input field (the same kind
            // of problem as #1410; the unit tests looked only at pure functions, so it could not be
            // noticed from either end). Here, Enter, Shift+Enter and a click on the OK button all
            // pass through.
            //
            // For a dialog without the row (rename, compress, split, extract destination),
            // [`move_selection_row`] returns `None`, so the outcome does not change with or
            // without Shift.
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            if shift
                && let Some(index) = move_selection_row(self.extra_rows.iter().map(|r| &r.kind))
            {
                Self::set_checked(self.extra_rows[index].control, true);
            }
            // During cycling through history / bookmarks, return nav_path (display_path form)
            let result = match &self.mode {
                DialogMode::History { cursor, .. } => self
                    .history
                    .get(*cursor)
                    .cloned()
                    .unwrap_or_else(|| Self::get_edit_text(self.edit_handle)),
                DialogMode::RegisteredFolder { cursor, .. } => self
                    .registered_folder_manager
                    .get()
                    .get(*cursor)
                    .map(|f| f.path.clone())
                    .unwrap_or_else(|| Self::get_edit_text(self.edit_handle)),
                DialogMode::Normal => Self::get_edit_text(self.edit_handle),
            };
            // If a name is required but empty, **do not confirm** (#1871). The judgment is placed
            // here for the same reason as Shift+Enter: it is the only merge point that Enter,
            // Shift+Enter and an OK click all pass through. If let through, the empty string would
            // reach `WritableFileSystem::create_dir` and fail differently on each FS (local gives
            // `AlreadyExists` for a name that was not typed, WebDAV gives 405). The FS side has a
            // gate too, but unless it is closed here neither a job nor a toast happens.
            if !accepts_confirmation(self.require_name, &result) {
                unsafe {
                    let _ = SetFocus(Some(self.edit_handle));
                }
                return LRESULT(0);
            }
            // Re-read from each row. The confirmed value does not drift even if a `CBN_SELCHANGE`
            // is missed.
            for row in self.extra_rows.iter_mut() {
                let control = row.control;
                row.kind.refresh_from(control);
            }
            self.result_path = Some(result);
            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            // Cancel
            self.result_path = None;
            DialogHelper::restore_parent_and_close(window);
        } else if id == ID_RENAME_ASSIST && self.rename_assist.is_some() {
            // Return to the input field even when canceled (if the focus stayed on the button,
            // Enter would reopen the assist).
            match Self::pick_assist(window) {
                Some(action) => self.apply_assist(window, action),
                None => unsafe {
                    let _ = SetFocus(Some(self.edit_handle));
                },
            }
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        let s = |v: i32| v * self.dpi as i32 / 96;
        Some(s(button_area_top_96(self.extra_rows.len())))
    }

    /// Picks up a selection change of the format combo (#866).
    ///
    /// **The notification code also reaches `on_command` (#1946), but this stays in
    /// `on_message`** — the name field has no control id and can be told apart only by the HWND
    /// carried in `LPARAM`, so it cannot be written in `on_command`, which receives only the id
    /// and the notification code. Anything other than `CBN_SELCHANGE` returns `None` and flows to
    /// the normal route.
    ///
    /// **Only the format row rewrites the name field.** Choosing a candidate in the size row
    /// (#868) does not change the output name — the size does not appear in the part names, so
    /// there is nothing to reflect in the name.
    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match message {
            // The enumeration result from the main window (#2317). The payload lives on the
            // sender's stack and can be read only while the send is in progress.
            WM_NF_PATH_COMPLETION_LISTING => {
                let listing = unsafe { &*(lparam.0 as *const DialogPathListing) };
                let text = Self::get_edit_text(self.edit_handle);
                // If the focus left the input field during the fetch, the candidates do not open
                // (the contract of `on_listing`).
                let focused = unsafe { GetFocus() } == self.edit_handle;
                if let Some(completion) = self.completion.as_mut() {
                    let effects = completion.session.on_listing(
                        &listing.parent_text,
                        listing.names.clone(),
                        &text,
                        focused,
                    );
                    self.apply_completion(window, effects);
                }
                return Some(LRESULT(0));
            }
            // A click on a candidate row (#2317). The focus stays in the input field.
            WM_NF_PATH_COMPLETION_PICK => {
                if let Some(effects) = self
                    .completion
                    .as_mut()
                    .and_then(|completion| completion.session.accept_index(wparam.0))
                {
                    self.apply_completion(window, effects);
                }
                return Some(LRESULT(0));
            }
            // The candidate window is placed at the input field's position and does not follow it,
            // so close it when the dialog moves or is deactivated.
            WM_MOVE => {
                self.dismiss_completion(window);
                return None;
            }
            WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                self.dismiss_completion(window);
                return None;
            }
            WM_COMMAND => {}
            _ => return None,
        }
        let notify = ((wparam.0 >> 16) & 0xFFFF) as u32;
        // Pick up edits of the name field and match the enabled / disabled state of OK (#1871).
        // The name field has no control id, so tell it by the HWND carried in `LPARAM`. Return
        // `None` so it also flows to the normal `WM_COMMAND` route — absorbing it here would stop
        // `ID_OK` and the like from arriving.
        if notify == EN_CHANGE && lparam.0 == self.edit_handle.0 as isize {
            self.sync_ok_enabled(window);
            if self.programmatic_edit {
                self.mode.after_edit(EditSource::Cycling);
            } else {
                self.mode.after_edit(EditSource::User);
                self.assist_pristine = false;
                let text = Self::get_edit_text(self.edit_handle);
                if let Some(completion) = self.completion.as_mut() {
                    let effects = completion.session.on_user_edit(&text);
                    self.apply_completion(window, effects);
                }
            }
            return None;
        }
        if notify != CBN_SELCHANGE {
            return None;
        }
        let index = extra_row_index((wparam.0 & 0xFFFF) as i32)?;
        let row = self.extra_rows.get_mut(index)?;
        let control = row.control;
        row.kind.refresh_from(control);
        let ExtraRowKind::Format(selected) = row.kind else {
            return Some(LRESULT(0));
        };

        // Whether the password row is usable (#1650) and the candidates of the compression level
        // (#1454) are decided by the format. Reflect them right after the format is changed.
        self.sync_password_row_enabled();
        self.sync_level_row();

        // Make the extension in the name field follow the chosen format. Even if the user has
        // edited the name part, only the extension is replaced, so what was entered is not lost.
        let edit_handle = self.edit_handle;
        let current = Self::get_edit_text(edit_handle);
        let updated = selected.replace_extension(&current);
        if updated != current {
            Self::set_edit_text(edit_handle, &updated);
        }

        Some(LRESULT(0))
    }
}

impl FileOperationDialog {
    pub fn new(
        parent: HWND,
        _history_manager: Arc<HistoryManager>,
        registered_folder_manager: Arc<RegisteredFolderManager>,
    ) -> Self {
        Self {
            parent,
            registered_folder_manager,
            path_completion: None,
            location_aliases: false,
        }
    }

    /// Makes completion also expand the parent of a folder alias (#1461). **Only the entries that
    /// also expand aliases on confirmation (the destination dialogs of move-to, copy / move,
    /// extract and link, #2706)** attach it. If attached to an entry that does not expand them,
    /// the place shown as a candidate and the place opened on confirmation would disagree.
    pub fn with_location_aliases(mut self) -> Self {
        self.location_aliases = true;
        self
    }

    /// Attaches subfolder completion to the input field (#2317). `main` is the main window asked
    /// to enumerate.
    ///
    /// It is attached only to the entries where a folder location is typed (move-to, the
    /// destination of copy / move, the extract destination, the link destination). The opening
    /// side must be in a segment that holds no borrow of `WindowState` (segment 2 of #1940) —
    /// every keystroke is sent synchronously to the main window, which builds a `&mut
    /// WindowState` there.
    pub fn with_path_completion(mut self, main: HWND) -> Self {
        self.path_completion = Some(main);
        self
    }

    pub fn show(
        &self,
        title: &str,
        initial_path: &str,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<String>> {
        Ok(self
            .show_inner(
                title,
                initial_path,
                history,
                h_font,
                Vec::new(),
                false,
                None,
            )?
            .map(|(name, _)| name))
    }

    /// Shows it as a single rename (#2676).
    ///
    /// The only differences from [`show`](Self::show) are that the "Assist..." button (inserting
    /// the date or date and time, pasting a part of the current name, removing "Copy" or digits)
    /// is attached at the left end of the button band, and that `Alt+F/W/E` (the whole name /
    /// without the extension / the extension only, as of when the dialog was opened) works in the
    /// input field. The return value is the string of the input field itself.
    pub fn show_rename(
        &self,
        title: &str,
        current_name: &str,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<String>> {
        Ok(self
            .show_inner(
                title,
                current_name,
                history,
                h_font,
                Vec::new(),
                false,
                Some(current_name.to_string()),
            )?
            .map(|(name, _)| name))
    }

    /// Shows it as new folder creation (#1412 / #1483).
    ///
    /// Only when `offer_move` is true does it add one row with the "Move the selected items into
    /// it" check box. `move_initially_checked` is its initial value, and it is true when the
    /// dialog is opened from the dedicated command (`IDM_DIR_NEW_WITH_SELECTION`).
    ///
    /// "Open the new folder after creating it" (#1483) is **always shown**. Whether the user wants
    /// to start working inside has nothing to do with whether there is a selection, and
    /// `enter_initially_checked` is the previous choice (the setting
    /// `last_create_dir_enter_created`).
    ///
    /// The return value is `(name, whether to move, whether to open)`. If there is no move row
    /// (`offer_move` is false), the second element is always false — Shift+Enter also has the same
    /// outcome as a plain Enter in that case.
    pub fn show_create_dir(
        &self,
        title: &str,
        history: Vec<String>,
        h_font: HFONT,
        offer_move: bool,
        move_initially_checked: bool,
        enter_initially_checked: bool,
    ) -> anyhow::Result<Option<(String, bool, bool)>> {
        let rows = create_dir_rows(offer_move, move_initially_checked, enter_initially_checked);
        Ok(self
            .show_inner(title, "", history, h_font, rows, true, None)?
            .map(|(name, extra)| {
                (
                    name,
                    move_selection_value(&extra),
                    enter_created_dir_value(&extra),
                )
            }))
    }

    /// Shows it with the number-of-copies field (only for duplicating a single item, #2677).
    ///
    /// The return value is the pair of "the name that was entered" and "the string of the
    /// number-of-copies field". It is returned as a string for the same reason as the split size
    /// ([`show_with_size`](Self::show_with_size)); how to handle a value that cannot be
    /// interpreted (notify with a toast) is the caller's responsibility.
    pub fn show_duplicate(
        &self,
        title: &str,
        initial_name: &str,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<(String, String)>> {
        Ok(self
            .show_inner(
                title,
                initial_name,
                history,
                h_font,
                duplicate_rows(),
                false,
                // The assist of a single rename (#2676) is not attached to a duplicate (the same as
                // the other calls). An argument that was missing when #2693 and #2691 went in
                // separately and were combined.
                None,
            )?
            .map(|(name, extra)| (name, duplicate_count_value(extra))))
    }

    /// Shows it with the split size combo (only for split, #868).
    ///
    /// The return value is the pair of "the base name of the parts that was entered" and "the
    /// string of the size field". It is returned as a string so that a preset chosen and a value
    /// typed by hand are both interpreted by the same single parser
    /// ([`parse_split_size`](crate::domain::split_size::parse_split_size)). How to handle a
    /// spelling that cannot be interpreted (notify with a toast) is the caller's responsibility.
    pub fn show_with_size(
        &self,
        title: &str,
        initial_name: &str,
        initial_size: &str,
        choices: &[String],
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<(String, String)>> {
        let kind = ExtraRowKind::Size {
            text: initial_size.to_string(),
            choices: choices.to_vec(),
        };
        Ok(self
            .show_inner(
                title,
                initial_name,
                history,
                h_font,
                vec![kind],
                false,
                None,
            )?
            .map(|(name, extra)| {
                let size = extra
                    .into_iter()
                    .find_map(|kind| match kind {
                        ExtraRowKind::Size { text, .. } => Some(text),
                        _ => None,
                    })
                    .unwrap_or_default();
                (name, size)
            }))
    }

    /// Shows it with the format combo, the compression level combo and the password field (only
    /// for compress, #866 / #1650 / #1454).
    ///
    /// `initial_level` cannot always be selected as it is (the candidates differ per format). A
    /// level that cannot be selected moves to the nearest one when the dialog opens
    /// ([`ArchiveFormat::nearest_level`]).
    ///
    /// The reconciliation when the name and the format disagree (such as typing `.7z` by hand
    /// while the combo stays at ZIP) is handled by [`ArchiveFormat::resolve_for_name`] — here
    /// **what is visible is returned as it is**. Matching the password with the format is also
    /// done by the caller for the same reason
    /// ([`CompressOptions::new`](crate::domain::archive_format::CompressOptions::new)).
    pub fn show_compress(
        &self,
        title: &str,
        initial_name: &str,
        initial_format: ArchiveFormat,
        initial_level: CompressionLevel,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<CompressChoice>> {
        Ok(self
            .show_inner(
                title,
                initial_name,
                history,
                h_font,
                compress_rows(initial_format, initial_level),
                false,
                None,
            )?
            .map(|(name, extra)| compress_choice(name, extra)))
    }

    /// Shows the extract destination input field with the "Skip the top folder if the archive
    /// contains only one" check attached (#1364).
    ///
    /// The return value is the pair of "the extract destination that was entered" and the check
    /// state at confirmation. **Deciding by looking at the contents of the archive is not done
    /// here** — whether the archive can be stripped is judged by the extract side
    /// (`SingleRootProbe`), so all this returns is the user's intent.
    ///
    /// A partial extract (the route that takes out a selection inside an archive) does not use
    /// this entry. There the user names the items explicitly, so silently stripping the chosen
    /// folder would go against the intent.
    pub fn show_extract(
        &self,
        title: &str,
        initial_path: &str,
        initially_checked: bool,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<(String, bool)>> {
        Ok(self
            .show_inner(
                title,
                initial_path,
                history,
                h_font,
                vec![ExtraRowKind::SkipSingleRoot(initially_checked)],
                false,
                None,
            )?
            .map(|(path, extra)| {
                let checked = extra
                    .iter()
                    .any(|kind| matches!(kind, ExtraRowKind::SkipSingleRoot(true)));
                (path, checked)
            }))
    }

    /// Shows the destination input of a copy / move with a combo for the policy on a same-name
    /// conflict for that one transfer only (#2017). The caller passes the initial value from the
    /// setting `[file_operations] unattended`.
    ///
    /// The second element of the return value is the policy that was selected in the combo at
    /// confirmation (`None` = ask), and **all this returns is the user's intent** — it is not
    /// written back to the settings (one time only). Both the one-pane copy / move and the
    /// two-pane case with `ask_transfer_destination` turned on use this entry.
    ///
    /// It is a separate entry from `show_input_dialog` (duplicate name, extract destination and so
    /// on) for the same reason as `show_create_dir`: to put this row **only on this use**.
    ///
    /// If `rename_from` is present, the "Name" row (#1473 copy / move under another name) is
    /// placed above the conflict combo, its initial value is that source name, and **the initial
    /// focus is also on that row** (what the user wants to change is the name, and the destination
    /// often stays the opposite pane). The returned `new_name` is the string of the name field at
    /// confirmation, and `None` if there is no row. How to treat an empty name or one equal to the
    /// source is the caller's rule.
    ///
    /// If `initial_verify` is `Some`, the verification check is placed below the conflict combo
    /// with that value as its initial value. A copy ([`TransferVerifyRow::Copy`], setting
    /// `verify_after_copy`) gets "Verify after copying" (#1387), and a move
    /// ([`TransferVerifyRow::Move`], setting `verify_after_move`) gets "Verify before deleting the
    /// source" (#2621). With `None` the row is not shown. The returned `verify` is the check state
    /// at confirmation, and `None` if there is no row.
    #[allow(clippy::too_many_arguments)]
    pub fn show_transfer_dest(
        &self,
        title: &str,
        initial_path: &str,
        initial_policy: Option<UnattendedPolicy>,
        rename_from: Option<&str>,
        initial_verify: Option<TransferVerifyRow>,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<TransferDestChoice>> {
        Ok(self
            .show_inner(
                title,
                initial_path,
                history,
                h_font,
                transfer_dest_rows(initial_policy, rename_from, initial_verify),
                false,
                None,
            )?
            .map(|(dest, extra)| TransferDestChoice {
                dest,
                policy: conflict_policy_value(&extra),
                new_name: dest_name_value(&extra),
                verify: verify_value(&extra),
            }))
    }

    /// The destination input for creating a link (#1342). It attaches the "Type" combo and the
    /// "Store the target as a relative path (symbolic links only)" check.
    pub fn show_create_link(
        &self,
        title: &str,
        initial_path: &str,
        initial_mode: crate::domain::link::LinkMode,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<CreateLinkChoice>> {
        Ok(self
            .show_inner(
                title,
                initial_path,
                history,
                h_font,
                create_link_rows(initial_mode),
                false,
                None,
            )?
            .map(|(dest, extra)| CreateLinkChoice {
                dest,
                mode: link_mode_value(&extra),
            }))
    }

    #[allow(clippy::too_many_arguments)]
    fn show_inner(
        &self,
        title: &str,
        initial_path: &str,
        history: Vec<String>,
        h_font: HFONT,
        initial_extra: Vec<ExtraRowKind>,
        require_name: bool,
        rename_assist: Option<String>,
    ) -> anyhow::Result<Option<(String, Vec<ExtraRowKind>)>> {
        let class_name = w!("NextFilerFileOperationDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let scale = |v: i32| v * dpi as i32 / 96;

        // Create state
        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            edit_handle: HWND(std::ptr::null_mut()),
            edit_old_proc: None,
            result_path: None,
            history,
            mode: DialogMode::Normal,
            initial_input: initial_path.to_string(),
            h_font,
            owned_font: None,
            dpi,
            registered_folder_manager: self.registered_folder_manager.clone(),
            // The HWNDs are filled in by `on_create`. Here only the order of the rows and their
            // initial values are held.
            extra_rows: initial_extra
                .iter()
                .cloned()
                .map(|kind| ExtraRow {
                    label: None,
                    control: HWND(std::ptr::null_mut()),
                    kind,
                })
                .collect(),
            require_name,
            // Only new folder creation requires a name and folds pastes (two properties of the same
            // entry).
            join_pasted_lines: require_name,
            programmatic_edit: false,
            completion: self.path_completion.map(|main| DialogCompletion {
                main,
                session: if self.location_aliases {
                    PathCompletionSession::with_location_aliases()
                } else {
                    PathCompletionSession::default()
                },
                popup: None,
            }),
            rename_assist,
            assist_pristine: true,
        }));

        // Raw pointer to pass to CreateWindow
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale(DIALOG_WIDTH),
                height: scale(dialog_height(initial_extra.len())),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        // Message loop
        DialogHelper::run_modal_loop(self.parent, handle);

        // Re-acquire Rc to get result
        let state = unsafe { Rc::from_raw(state_ptr) };
        // Cleanup of completion (#2317): cancel the enumeration in progress and empty the main
        // window's held data. It cannot be done in `on_destroy` — OK / Enter / Esc / × all make
        // `dialog_wnd_proc` call `DestroyWindow` while still borrowing the state (`on_command` /
        // `on_close`), so the `WM_DESTROY` that arrives there is rejected by the borrow and never
        // reaches `on_destroy`. Here, after leaving the loop, is always passed through whichever
        // way the dialog was closed.
        {
            let mut state = state.borrow_mut();
            if let Some(effects) = state
                .completion
                .as_mut()
                .map(|completion| completion.session.reset())
            {
                state.apply_completion(handle, effects);
            }
            state.completion = None;
        }
        let state = state.borrow();
        // Return the confirmed values of the optional rows in declaration order. A caller on a
        // route without rows discards the empty `Vec`.
        let extra: Vec<ExtraRowKind> = state.extra_rows.iter().map(|r| r.kind.clone()).collect();
        let res = state.result_path.clone().map(|name| (name, extra));
        Ok(res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every caption fits the control that shows it, in every catalog (#2988).
    ///
    /// The check boxes wrap (`BS_MULTILINE`) in the slot of a row, so a caption fits when it needs
    /// no more than two lines there; the labels, the combo faces and the Assist button do not wrap,
    /// so their width is what is measured.
    #[test]
    fn file_operation_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_combo_item_fits_in_every_catalog,
            assert_label_fits_in_every_catalog, assert_wrapping_check_fits_in_every_catalog,
        };

        let check_w = DIALOG_WIDTH - DIALOG_MARGIN_X * 2;
        for key in [
            "op-create-dir-move-selection",
            "op-create-dir-enter-created",
            "op-extract-skip-single-root",
            "op-compress-separate",
            "op-link-relative",
            "op-transfer-verify",
            "op-transfer-verify-move",
        ] {
            assert_wrapping_check_fits_in_every_catalog(key, check_w, EXTRA_ROW_H);
        }
        for key in [
            "op-compress-format-label",
            "op-compress-level-label",
            "op-split-size-label",
            "op-compress-password-label",
            "op-transfer-conflict-label",
            "op-transfer-as-name-label",
            "op-link-mode-label",
            "op-duplicate-count-label",
        ] {
            assert_label_fits_in_every_catalog(key, EXTRA_LABEL_W, EXTRA_CONTROL_H);
        }
        let combo_w =
            DIALOG_WIDTH - DIALOG_MARGIN_X - (DIALOG_MARGIN_X + EXTRA_LABEL_W + EXTRA_LABEL_GAP);
        for key in [
            "op-link-mode-symbolic",
            "op-link-mode-hard",
            "op-transfer-conflict-ask",
            "op-transfer-conflict-overwrite",
            "op-transfer-conflict-skip",
            "op-transfer-conflict-keep-both",
            "op-transfer-conflict-newer",
            "op-compress-level-store",
            "op-compress-level-fastest",
            "op-compress-level-fast",
            "op-compress-level-normal",
        ] {
            assert_combo_item_fits_in_every_catalog(key, combo_w);
        }
        assert_button_fits_in_every_catalog("op-rename-assist-button", ASSIST_BUTTON_W);
    }

    /// The tallest dialog (compress: format, level, password, separate archives) still fits the
    /// work area of a small screen (1366x768 at 125%, about 545 logical px of client height), so
    /// the OK button is not cut off (#2988: the rows got taller).
    #[test]
    fn file_operation_dialog_fits_small_work_area() {
        assert!(
            dialog_height(4) <= 545,
            "the compress dialog is {} px tall",
            dialog_height(4)
        );
    }

    /// Rows that alternate between a labeled input and a check box do not overlap, and every
    /// control stays inside the slot of its row (#2988).
    #[test]
    fn the_controls_of_a_row_stay_inside_its_slot() {
        let edit = ExtraShape::Edit {
            password: false,
            numeric: false,
        };
        let mut rects = Vec::new();
        for index in 0..4 {
            let top = extra_row_y_96(index);
            if index % 2 == 0 {
                let (lx, ly, lw, lh) = DialogState::extra_label_rect(index, 96);
                let (ex, ey, ew, eh) = DialogState::extra_control_rect(index, &edit, 96);
                for (y, h) in [(ly, lh), (ey, eh)] {
                    assert!(
                        y >= top && y + h <= top + EXTRA_ROW_H,
                        "row {index} leaves its slot"
                    );
                }
                rects.extend([(lx, ly, lw, lh), (ex, ey, ew, eh)]);
            } else {
                let (cx, cy, cw, ch) =
                    DialogState::extra_control_rect(index, &ExtraShape::Checkbox, 96);
                assert_eq!((cy, ch), (top, EXTRA_ROW_H));
                rects.push((cx, cy, cw, ch));
            }
        }
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&rects);
    }

    /// Typing during cycling, or choosing a candidate by completion, leaves the cycling (without
    /// leaving, confirming would return the place chosen by the cycling and carry the user to a
    /// place other than the visible destination). A rewrite by the cycling itself keeps the mode.
    #[test]
    fn edits_other_than_cycling_leave_the_cycling_mode() {
        let cycling = || DialogMode::History {
            cursor: 1,
            saved_text: "x".into(),
        };
        for source in [EditSource::User, EditSource::Completion] {
            let mut mode = cycling();
            mode.after_edit(source);
            assert!(matches!(mode, DialogMode::Normal), "{source:?}");
            let mut mode = DialogMode::RegisteredFolder {
                cursor: 0,
                saved_text: String::new(),
            };
            mode.after_edit(source);
            assert!(matches!(mode, DialogMode::Normal), "{source:?}");
        }
        let mut mode = cycling();
        mode.after_edit(EditSource::Cycling);
        assert!(matches!(mode, DialogMode::History { cursor: 1, .. }));
    }

    /// A dialog that requires a name (new folder creation) **does not confirm while it is empty**
    /// (#1871).
    ///
    /// A whitespace-only name is not rejected — it can be a real name on S3 or POSIX SFTP, and the
    /// grounds of the gate, "cannot exist on any FS", apply only to the empty string.
    #[test]
    fn a_dialog_that_requires_a_name_does_not_confirm_an_empty_one() {
        assert!(!accepts_confirmation(true, ""));
        assert!(accepts_confirmation(true, "New Folder"));
        assert!(accepts_confirmation(true, " "));
    }

    /// The behavior of dialogs that do not require a name (rename, compress, split, extract
    /// destination) is not changed (#1871).
    ///
    /// If an empty name were rejected uniformly here, it would overlap with the routes where the
    /// caller decides how to treat an empty one (`submit_single_rename` ignores an empty or
    /// unchanged name).
    #[test]
    fn the_other_dialogs_confirm_whatever_is_typed() {
        assert!(accepts_confirmation(false, ""));
        assert!(accepts_confirmation(false, "a.zip"));
    }

    /// With no optional rows, the derived layout constants return to the values from before #866
    /// (51 / 63 / 105). If they drift, the appearance of every dialog other than compress and
    /// split (rename, new creation, extract destination) changes.
    #[test]
    fn layout_without_the_extra_row_matches_the_pre_866_values() {
        assert_eq!(button_area_top_96(0), 51);
        assert_eq!(button_y_96(0), 63);
        assert_eq!(dialog_height(0), 105);
    }

    /// The "Assist..." button (#2676) sits at the left end of the button band at the same height as
    /// OK / Cancel and adds no row (the height of the rename dialog does not change with or
    /// without the assist). It is also checked that it does not overlap OK.
    #[test]
    fn the_assist_button_sits_left_in_the_button_row() {
        for dpi in [96, 144] {
            let (x, y, w, h) = DialogState::assist_button_rect(0, dpi);
            let s = |v: i32| v * dpi as i32 / 96;
            assert_eq!(y, s(button_y_96(0)));
            assert_eq!(h, s(BUTTON_HEIGHT));
            assert_eq!(x, s(DIALOG_MARGIN_X));
            let ok_x = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH), 2, dpi)[0];
            assert!(x + w < ok_x, "the Assist button overlaps OK at {dpi} DPI");
        }
        // Place it outside the ID space of the optional rows (labels from 300, bodies from 400; 100
        // IDs from the body base onward). If it were inside, the row detection of `CBN_SELCHANGE`
        // and the re-application of the font would mistake the Assist button for a row.
        let row_space_end = ID_EXTRA_CONTROL_BASE + (ID_EXTRA_CONTROL_BASE - ID_EXTRA_LABEL_BASE);
        assert!(ID_RENAME_ASSIST >= row_space_end);
    }

    /// The menu item IDs round-trip with the position in the order. A separator and an
    /// out-of-range ID do not become an assist.
    #[test]
    fn assist_menu_ids_round_trip() {
        for (index, entry) in AssistAction::MENU.iter().enumerate() {
            assert_eq!(
                AssistAction::from_menu_id(ID_ASSIST_MENU_FIRST + index),
                *entry
            );
        }
        assert_eq!(AssistAction::from_menu_id(0), None);
        assert_eq!(
            AssistAction::from_menu_id(ID_ASSIST_MENU_FIRST + AssistAction::MENU.len()),
            None
        );
    }

    /// `Alt+F/W/E` match only the three kinds of paste and are looked up from the same table as
    /// the menu's notation.
    #[test]
    fn alt_keys_name_only_the_paste_actions() {
        assert_eq!(
            AssistAction::from_alt_key(u16::from(b'F')),
            Some(AssistAction::Paste(NamePart::Whole))
        );
        assert_eq!(
            AssistAction::from_alt_key(u16::from(b'W')),
            Some(AssistAction::Paste(NamePart::Stem))
        );
        assert_eq!(
            AssistAction::from_alt_key(u16::from(b'E')),
            Some(AssistAction::Paste(NamePart::Extension))
        );
        // The button's mnemonic (`Alt+A`) is not intercepted in the input field.
        assert_eq!(AssistAction::from_alt_key(u16::from(b'A')), None);
    }

    fn fixed_now() -> chrono::DateTime<chrono::Local> {
        use chrono::TimeZone;
        chrono::Local
            .with_ymd_and_hms(2026, 10, 17, 9, 8, 7)
            .unwrap()
    }

    /// An insertion with everything selected (right after opening) does not erase the name and
    /// goes to the end of the stem, and the format is the same spelling as the date-time token of
    /// batch rename.
    #[test]
    fn inserting_into_a_freshly_opened_name_keeps_the_name() {
        let now = fixed_now();
        let text = "report.txt";
        let all = (0, 10);
        assert_eq!(
            plan_assist(AssistAction::InsertDate, text, all, true, text, &now),
            Some(AssistEdit {
                range: (6, 6),
                text: "2026-10-17".to_string(),
                caret: None
            })
        );
        assert_eq!(
            plan_assist(AssistAction::InsertDateTime, text, all, true, text, &now)
                .map(|edit| edit.text),
            Some("20261017_090807".to_string())
        );
        // At the caret position as it is. The paste source is the name at the time the dialog was
        // opened, not the input field.
        assert_eq!(
            plan_assist(
                AssistAction::Paste(NamePart::Stem),
                "x",
                (0, 0),
                true,
                "report.txt",
                &now
            ),
            Some(AssistEdit {
                range: (0, 0),
                text: "report".to_string(),
                caret: None
            })
        );
        // Selecting everything and pressing `Alt+F` restores the original name (it is not inserted
        // at the end of the stem).
        assert_eq!(
            plan_assist(
                AssistAction::Paste(NamePart::Whole),
                "typed.txt",
                (0, 9),
                true,
                "report.txt",
                &now
            ),
            Some(AssistEdit {
                range: (0, 9),
                text: "report.txt".to_string(),
                caret: None
            })
        );
        // A full selection after the user has edited is replaced normally, even for inserting a
        // date.
        assert_eq!(
            plan_assist(AssistAction::InsertDate, text, all, false, text, &now).map(|e| e.range),
            Some((0, 10))
        );
        // "Extension only" for a name without an extension does nothing.
        assert_eq!(
            plan_assist(
                AssistAction::Paste(NamePart::Extension),
                "x",
                (1, 1),
                true,
                "noext",
                &now
            ),
            None
        );
    }

    /// A cleanup replaces the whole current string of the input field and puts the caret at the
    /// end of the stem. If nothing changes, it does nothing.
    #[test]
    fn stripping_replaces_the_whole_text_and_parks_the_caret_at_the_stem_end() {
        let now = fixed_now();
        let text = "report - コピー (2).txt";
        assert_eq!(
            plan_assist(
                AssistAction::StripCopy,
                text,
                (0, 0),
                true,
                "orig.txt",
                &now
            ),
            Some(AssistEdit {
                range: (0, text.encode_utf16().count()),
                text: "report.txt".to_string(),
                caret: Some(6)
            })
        );
        assert_eq!(
            plan_assist(
                AssistAction::StripLeadingDigits,
                "001_a.jpg",
                (0, 0),
                true,
                "",
                &now
            )
            .map(|edit| edit.text),
            Some("a.jpg".to_string())
        );
        assert_eq!(
            plan_assist(
                AssistAction::StripTrailingDigits,
                "a.jpg",
                (0, 0),
                true,
                "",
                &now
            ),
            None
        );
    }

    /// The button band and the dialog height move down **in proportion to the number of rows** by
    /// the amount of the optional rows.
    ///
    /// If only the single-row case were pinned, an implementation in which the second and later
    /// rows do not push down the elements below (i.e. they overlap the buttons) would stay green
    /// with multiple rows.
    #[test]
    fn the_extra_rows_shift_everything_below_them_by_the_same_amount() {
        let unit = EXTRA_ROW_GAP + EXTRA_ROW_H;
        for rows in 0..=3 {
            let delta = unit * rows as i32;
            assert_eq!(extra_rows_h(rows), delta);
            assert_eq!(button_area_top_96(rows), button_area_top_96(0) + delta);
            assert_eq!(button_y_96(rows), button_y_96(0) + delta);
            assert_eq!(dialog_height(rows), dialog_height(0) + delta);
        }
    }

    /// Each row is placed below the bottom edge of the input field, does not overlap, and does not
    /// cut into the separator line of the button band.
    #[test]
    fn the_extra_rows_sit_between_the_edit_and_the_button_area() {
        const ROWS: usize = 3; // The compress dialog (format + compression level + password)
        assert!(extra_row_y_96(0) >= EDIT_Y + EDIT_H);
        for index in 0..ROWS {
            assert!(
                extra_row_y_96(index) + EXTRA_ROW_H <= button_area_top_96(ROWS),
                "row {index} cuts into the button band"
            );
            if index > 0 {
                assert!(
                    extra_row_y_96(index) >= extra_row_y_96(index - 1) + EXTRA_ROW_H,
                    "row {index} overlaps the row before it"
                );
            }
        }
    }

    /// The row number can be recovered from the control ID (the row detection of
    /// `CBN_SELCHANGE`). It also pins that the label's ID is not mistaken for the body's ID.
    #[test]
    fn control_ids_round_trip_to_their_row_index() {
        for index in 0..4 {
            assert_eq!(extra_row_index(id_extra_control(index)), Some(index));
            assert_ne!(id_extra_label(index), id_extra_control(index));
        }
    }

    /// How the controls are built differently per use. Only the size row (#868) is an editable
    /// combo, and its initial value goes in as a string rather than as a candidate selection (an
    /// arbitrary size that is not among the candidates can also be the initial value). The format
    /// row (#866) is the opposite, and the password row (#1650) is a masked EDIT.
    #[test]
    fn each_row_kind_builds_its_own_control() {
        crate::tests::i18n::init_i18n();
        let format = ExtraRowKind::Format(ArchiveFormat::SevenZ);
        assert!(matches!(
            format.shape(),
            ExtraShape::Combo { editable: false }
        ));
        assert_eq!(format.initial_text(), None);
        assert_eq!(
            format.initial_index(),
            ArchiveFormat::ALL
                .iter()
                .position(|f| *f == ArchiveFormat::SevenZ)
        );
        assert_eq!(format.items().len(), ArchiveFormat::ALL.len());
        assert_eq!(format.text_key(), "op-compress-format-label");
        assert_eq!(format.initial_check(), None);

        let size = ExtraRowKind::Size {
            text: "10 MB".to_string(),
            choices: vec!["1440 KB".to_string(), "10 MB".to_string()],
        };
        assert!(matches!(size.shape(), ExtraShape::Combo { editable: true }));
        assert_eq!(size.initial_text(), Some("10 MB"));
        assert_eq!(size.initial_index(), None);
        assert_eq!(size.items(), vec!["1440 KB", "10 MB"]);
        assert_eq!(size.text_key(), "op-split-size-label");
        assert_eq!(size.initial_check(), None);

        // The compression level row (#1454) is a choose-only combo like the format row, but the
        // row holds the candidates.
        let level = ExtraRowKind::Level {
            selected: CompressionLevel::Best,
            choices: ArchiveFormat::TarGz.compression_levels().to_vec(),
        };
        assert!(matches!(
            level.shape(),
            ExtraShape::Combo { editable: false }
        ));
        assert_eq!(level.initial_text(), None);
        assert_eq!(
            level.initial_index(),
            ArchiveFormat::TarGz
                .compression_levels()
                .iter()
                .position(|l| *l == CompressionLevel::Best)
        );
        assert_eq!(
            level.items(),
            ArchiveFormat::TarGz
                .compression_levels()
                .iter()
                .map(|l| crate::infrastructure::i18n::tr(l.label_key()))
                .collect::<Vec<_>>(),
            "the candidates are the levels the format offers, in weakest-first order as they are"
        );
        assert_eq!(level.text_key(), "op-compress-level-label");
        assert_eq!(level.initial_check(), None);

        let password = ExtraRowKind::Password("hunter2".to_string());
        assert!(matches!(
            password.shape(),
            ExtraShape::Edit {
                password: true,
                numeric: false
            }
        ));
        assert_eq!(password.initial_text(), Some("hunter2"));
        assert_eq!(password.initial_index(), None);
        assert!(password.items().is_empty());
        assert_eq!(password.text_key(), "op-compress-password-label");
        assert_eq!(password.initial_check(), None);

        // Whether to move (#1412) is a check box. It is initialized by the check state, not by a
        // string or a candidate.
        let move_selection = ExtraRowKind::MoveSelection(true);
        assert!(matches!(move_selection.shape(), ExtraShape::Checkbox));
        assert_eq!(move_selection.initial_text(), None);
        assert_eq!(move_selection.initial_index(), None);
        assert!(move_selection.items().is_empty());
        assert_eq!(move_selection.text_key(), "op-create-dir-move-selection");
        assert_eq!(move_selection.initial_check(), Some(true));

        // Whether to enter (#1483) is also a check box.
        let enter = ExtraRowKind::EnterCreatedDir(true);
        assert!(matches!(enter.shape(), ExtraShape::Checkbox));
        assert_eq!(enter.initial_text(), None);
        assert_eq!(enter.initial_index(), None);
        assert!(enter.items().is_empty());
        assert_eq!(enter.text_key(), "op-create-dir-enter-created");
        assert_eq!(enter.initial_check(), Some(true));
        assert_eq!(
            ExtraRowKind::EnterCreatedDir(false).initial_check(),
            Some(false)
        );

        // Separate archives (#1478) is also a check box. **The initial value is checked as true**
        // because pinning it to the same value as the default (false) would let a "does not read
        // the initial value" mutation pass through.
        let separate = ExtraRowKind::SeparateArchives(true);
        assert!(matches!(separate.shape(), ExtraShape::Checkbox));
        assert_eq!(separate.initial_text(), None);
        assert_eq!(separate.initial_index(), None);
        assert!(separate.items().is_empty());
        assert_eq!(separate.text_key(), "op-compress-separate");
        assert_eq!(separate.initial_check(), Some(true));
        assert_eq!(
            ExtraRowKind::SeparateArchives(false).initial_check(),
            Some(false)
        );

        // Conflict (#2017) is a choose-only combo like the format and the level, but the candidates
        // are built from `UnattendedPolicy::CHOICES`.
        let conflict = ExtraRowKind::ConflictPolicy(Some(UnattendedPolicy::Overwrite));
        assert!(matches!(
            conflict.shape(),
            ExtraShape::Combo { editable: false }
        ));
        assert_eq!(conflict.initial_text(), None);
        assert_eq!(
            conflict.initial_index(),
            UnattendedPolicy::CHOICES
                .iter()
                .position(|c| *c == Some(UnattendedPolicy::Overwrite))
        );
        assert_eq!(conflict.items().len(), UnattendedPolicy::CHOICES.len());
        assert_eq!(conflict.text_key(), "op-transfer-conflict-label");
        assert_eq!(conflict.initial_check(), None);
    }

    /// The rows of new folder creation are in the order move (only when there is a selection) →
    /// enter (always) (#1412 / #1483).
    ///
    /// The point is to pin the "always" side here — if the implementation were to show it tied to
    /// `offer_move`, a user who presses `K` with no selection would never see the check box and
    /// would have no way to switch the remembered setting.
    #[test]
    fn the_create_dir_dialog_always_offers_entering_the_new_folder() {
        let with_selection = create_dir_rows(true, true, false);
        assert_eq!(with_selection.len(), 2);
        assert!(matches!(
            with_selection[0],
            ExtraRowKind::MoveSelection(true)
        ));
        assert!(matches!(
            with_selection[1],
            ExtraRowKind::EnterCreatedDir(false)
        ));

        let without_selection = create_dir_rows(false, true, true);
        assert_eq!(
            without_selection.len(),
            1,
            "with no selection only the enter row appears"
        );
        assert!(matches!(
            without_selection[0],
            ExtraRowKind::EnterCreatedDir(true)
        ));
    }

    /// The `Shift+Enter` meaning exists only on the move row (#1412). Each time a row is added,
    /// this re-pins that adding the enter row (#1483) does not carry it over.
    ///
    /// It is looked at by position, so **even if the enter row comes first**, what is picked must
    /// be the move row.
    #[test]
    fn shift_enter_still_names_only_the_move_row() {
        let rows = create_dir_rows(true, false, false);
        assert_eq!(move_selection_row(&rows), Some(0));

        let enter_only = create_dir_rows(false, false, false);
        assert_eq!(
            move_selection_row(&enter_only),
            None,
            "Shift+Enter must not mean anything in a dialog with only the enter row"
        );

        // Even if the enter row is mixed into the confirmed values, the move answer is built from
        // the move row alone.
        assert!(!move_selection_value(&[ExtraRowKind::EnterCreatedDir(
            true
        )]));
        assert!(!enter_created_dir_value(&[ExtraRowKind::MoveSelection(
            true
        )]));
    }

    /// The rows of the compress dialog are four: "format → compression level → password →
    /// separate archives" (#866 / #1454 / #1650 / #1478).
    ///
    /// The order is the screen order from top to bottom, so if it is swapped the correspondence
    /// between fields and labels changes.
    #[test]
    fn the_compress_dialog_stacks_format_level_and_password() {
        let rows = compress_rows(ArchiveFormat::SevenZ, CompressionLevel::Best);
        assert_eq!(rows.len(), 4);
        assert!(matches!(
            rows[0],
            ExtraRowKind::Format(ArchiveFormat::SevenZ)
        ));
        assert!(matches!(
            rows[1],
            ExtraRowKind::Level {
                selected: CompressionLevel::Best,
                ..
            }
        ));
        assert!(matches!(&rows[2], ExtraRowKind::Password(p) if p.is_empty()));
        // Unlike the format and the level, separate archives **always opens unchecked** (it is not
        // remembered in the settings).
        assert!(matches!(rows[3], ExtraRowKind::SeparateArchives(false)));

        // The candidates of the level row are put in after opening to match the format (building
        // them here would put the rule in two places).
        assert!(
            matches!(&rows[1], ExtraRowKind::Level { choices, .. } if choices.is_empty()),
            "the candidates should be decided in one place only, sync_level_row"
        );
    }

    /// What happens to the level row when the format is switched (#1454). `sync_level_row` only
    /// maps this answer onto the control, so the rule side is pinned here.
    #[test]
    fn the_level_row_follows_the_format() {
        // For a format without compression, the candidates are empty = the field is disabled and
        // there is no level to select.
        let (levels, kept) = level_row_state(ArchiveFormat::Tar, CompressionLevel::Best);
        assert!(levels.is_empty(), "TAR must have no candidates");
        assert_eq!(kept, None);

        // A level that can be selected is kept as it is (being put back to the default every time
        // would force choosing again).
        let (levels, kept) = level_row_state(ArchiveFormat::TarXz, CompressionLevel::Best);
        assert_eq!(levels, CompressionLevel::WITHOUT_STORE);
        assert_eq!(kept, Some(CompressionLevel::Best));

        // A level that cannot be selected (no compression in a tar family) moves to the nearest
        // one.
        let (levels, kept) = level_row_state(ArchiveFormat::TarGz, CompressionLevel::Store);
        assert_eq!(levels, CompressionLevel::WITHOUT_STORE);
        assert_eq!(kept, Some(CompressionLevel::Fastest));

        // The level it moves to is always among the candidates (from whichever format and
        // whichever level).
        for format in ArchiveFormat::ALL {
            for selected in CompressionLevel::ALL {
                let (levels, kept) = level_row_state(*format, *selected);
                match kept {
                    Some(level) => assert!(
                        levels.contains(&level),
                        "{format:?}/{selected:?}: selects {level:?}, which is not a candidate"
                    ),
                    None => assert!(
                        levels.is_empty(),
                        "{format:?}/{selected:?}: selects nothing although there are candidates"
                    ),
                }
            }
        }
    }

    /// The direction of assembling the answer from the confirmed rows (#1454). It pins **which row
    /// becomes which field** — of the three, two are a string and an enum, and a mix-up would
    /// still pass the type check.
    #[test]
    fn the_compress_answer_takes_each_field_from_its_own_row() {
        let choice = compress_choice(
            "backup.7z".to_string(),
            vec![
                ExtraRowKind::Format(ArchiveFormat::SevenZ),
                ExtraRowKind::Level {
                    selected: CompressionLevel::Store,
                    choices: CompressionLevel::ALL.to_vec(),
                },
                ExtraRowKind::Password("hunter2".to_string()),
                ExtraRowKind::SeparateArchives(true),
            ],
        );
        assert_eq!(choice.name, "backup.7z");
        assert_eq!(choice.format, ArchiveFormat::SevenZ);
        assert_eq!(choice.level, CompressionLevel::Store);
        assert_eq!(choice.password, "hunter2");
        assert!(
            choice.separate,
            "the separate archives check does not reach the answer"
        );

        // An assembly with missing rows (a form that should not occur) falls to the default. An
        // empty key = no encryption.
        let fallback = compress_choice("plain.zip".to_string(), Vec::new());
        assert_eq!(fallback.format, ArchiveFormat::default());
        assert_eq!(fallback.level, CompressionLevel::default());
        assert!(fallback.password.is_empty());
        assert!(!fallback.separate, "with no row it is one combined archive");
    }

    /// The destination input dialog carries only one row, the "Conflict" combo (#2017).
    ///
    /// The candidates, the order and the initial position are taken as they are from
    /// `UnattendedPolicy::CHOICES` — if a different order were made here, the correspondence of
    /// choices with the "Unattended mode" combo of the settings dialog would drift.
    #[test]
    fn the_transfer_dest_dialog_stacks_the_conflict_row() {
        let rows = transfer_dest_rows(Some(UnattendedPolicy::KeepNewer), None, None);
        assert_eq!(rows.len(), 1);
        assert!(matches!(
            rows[0],
            ExtraRowKind::ConflictPolicy(Some(UnattendedPolicy::KeepNewer))
        ));
        assert!(matches!(
            rows[0].shape(),
            ExtraShape::Combo { editable: false }
        ));
        assert_eq!(rows[0].items().len(), UnattendedPolicy::CHOICES.len());
        assert_eq!(
            rows[0].initial_index(),
            UnattendedPolicy::CHOICES
                .iter()
                .position(|c| *c == Some(UnattendedPolicy::KeepNewer))
        );
        assert_eq!(
            transfer_dest_rows(None, None, None)[0].initial_index(),
            Some(0),
            "\"Ask\" is the first of CHOICES"
        );
        assert_eq!(rows[0].initial_text(), None);
        assert_eq!(rows[0].initial_check(), None);
    }

    /// The direction of extracting the answer from the confirmed rows (the pair of
    /// [`transfer_dest_rows`], #2017).
    #[test]
    fn the_transfer_answer_takes_the_policy_from_its_row() {
        assert_eq!(
            conflict_policy_value(&[ExtraRowKind::ConflictPolicy(Some(UnattendedPolicy::Skip))]),
            Some(UnattendedPolicy::Skip)
        );
        assert_eq!(
            conflict_policy_value(&[ExtraRowKind::ConflictPolicy(None)]),
            None,
            "the row exists but \"Ask\" is selected"
        );
        assert_eq!(
            conflict_policy_value(&[]),
            None,
            "with no row it is equivalent to \"Ask\""
        );
        assert_eq!(
            conflict_policy_value(&[ExtraRowKind::SkipSingleRoot(true)]),
            None,
            "with only unrelated rows it is also equivalent to \"Ask\""
        );
    }

    /// The conflict combo has no Shift+Enter meaning (#2017).
    ///
    /// The modifier is looked up only by [`move_selection_row`], so even if combo rows are added,
    /// Shift+Enter in the destination input dialog must not turn into something else.
    #[test]
    fn the_conflict_row_does_not_claim_shift_enter() {
        assert_eq!(
            move_selection_row(transfer_dest_rows(None, None, None).iter()),
            None
        );
    }

    /// The separate archives check has no Shift+Enter meaning (#1478).
    ///
    /// The modifier is looked up only by [`move_selection_row`], and that looks at **the kind of
    /// row by name**. If it were judged by the presence or position of rows, the moment a row with
    /// a check box was added, Shift+Enter in the compress dialog would turn into something else.
    #[test]
    fn the_separate_archives_row_does_not_claim_shift_enter() {
        assert_eq!(
            move_selection_row(&compress_rows(
                ArchiveFormat::Zip,
                CompressionLevel::default()
            )),
            None
        );
        assert_eq!(
            move_selection_row(&[ExtraRowKind::SeparateArchives(true)]),
            None
        );
        assert_eq!(
            move_selection_row(&[ExtraRowKind::MoveSelection(false)]),
            Some(0)
        );
    }

    /// Only the check box row does not use the label column and uses the whole width of the row
    /// (#1412).
    ///
    /// If the left edge stayed shifted for a kind that creates no label, the row, which draws its
    /// text itself, would look pushed 64 logical px to the right. It also pins that creation and a
    /// DPI change go through **the same expression**.
    #[test]
    fn only_the_checkbox_row_spans_the_label_column() {
        assert!(ExtraShape::Combo { editable: false }.has_label());
        assert!(
            ExtraShape::Edit {
                password: true,
                numeric: false
            }
            .has_label()
        );
        assert!(
            ExtraShape::Edit {
                password: false,
                numeric: false
            }
            .has_label()
        );
        assert!(!ExtraShape::Checkbox.has_label());

        for dpi in [96, 144] {
            let s = |v: i32| v * dpi / 96;
            let (cx, _, cw, _) =
                DialogState::extra_control_rect(0, &ExtraShape::Checkbox, dpi as u32);
            assert_eq!(cx, s(DIALOG_MARGIN_X));
            assert_eq!(cw, s(DIALOG_WIDTH) - s(DIALOG_MARGIN_X) - cx);

            let (px, _, _, _) = DialogState::extra_control_rect(
                0,
                &ExtraShape::Edit {
                    password: true,
                    numeric: false,
                },
                dpi as u32,
            );
            assert!(
                px > cx,
                "a row with a label starts to the right by the label column"
            );
            let (nx, _, _, _) = DialogState::extra_control_rect(
                0,
                &ExtraShape::Edit {
                    password: false,
                    numeric: false,
                },
                dpi as u32,
            );
            assert_eq!(
                nx, px,
                "the name row has the same rectangle regardless of masking"
            );
        }
    }

    /// The lookup of the "Move the selected items into it" row and the reading of its confirmed
    /// value (#1412).
    ///
    /// It must not be true in a dialog without the row — both the Shift+Enter meaning and the
    /// return value go through the same predicate, so if this loosens, Shift+Enter in rename turns
    /// into something else.
    #[test]
    fn the_move_selection_row_is_found_only_when_it_is_there() {
        let without = [
            ExtraRowKind::Format(ArchiveFormat::Zip),
            ExtraRowKind::Password(String::new()),
        ];
        assert_eq!(move_selection_row(&without), None);
        assert!(!move_selection_value(&without));
        assert_eq!(move_selection_row(&[]), None);
        assert!(!move_selection_value(&[]));

        let unchecked = [ExtraRowKind::MoveSelection(false)];
        assert_eq!(move_selection_row(&unchecked), Some(0));
        assert!(!move_selection_value(&unchecked));

        let checked = [ExtraRowKind::MoveSelection(true)];
        assert_eq!(move_selection_row(&checked), Some(0));
        assert!(move_selection_value(&checked));

        // The position of the row is not hard-coded (it is found even if a use is added where
        // other rows come before it, as in compress).
        let after_others = [
            ExtraRowKind::Format(ArchiveFormat::Zip),
            ExtraRowKind::MoveSelection(true),
        ];
        assert_eq!(move_selection_row(&after_others), Some(1));
        assert!(move_selection_value(&after_others));
    }

    /// Only a COMBOBOX has its creation height interpreted as the "height when open" (an EDIT
    /// takes the row height as it is). If they were made the same, the combo's dropdown would open
    /// only one row tall.
    #[test]
    fn only_the_combo_asks_for_the_dropped_down_height() {
        assert_eq!(
            ExtraShape::Combo { editable: false }.create_h(),
            EXTRA_COMBO_DROPPED_H
        );
        assert_eq!(
            ExtraShape::Combo { editable: true }.create_h(),
            EXTRA_COMBO_DROPPED_H
        );
        assert_eq!(
            ExtraShape::Edit {
                password: true,
                numeric: false
            }
            .create_h(),
            EXTRA_CONTROL_H
        );
        assert_eq!(
            ExtraShape::Edit {
                password: false,
                numeric: false
            }
            .create_h(),
            EXTRA_CONTROL_H
        );
    }

    /// The name row is placed above the conflict combo only when `rename_from` is present
    /// (#1473).
    ///
    /// Fails when: the name row appears for `None` (the name field leaks into a plain `C` / `M`,
    /// leaving room for an unintended rename through a typo), or for `Some` the order is not
    /// "name → conflict" (the observation on a real machine that assumes ids of `400+index` and
    /// the row of the initial focus drift apart).
    #[test]
    fn transfer_dest_rows_add_the_name_row_only_when_renaming() {
        let plain = transfer_dest_rows(Some(UnattendedPolicy::Skip), None, None);
        assert_eq!(plain.len(), 1);
        assert!(matches!(
            plain[0],
            ExtraRowKind::ConflictPolicy(Some(UnattendedPolicy::Skip))
        ));
        assert_eq!(
            initial_focus_row(&plain),
            None,
            "without a name row, the focus goes to the input field"
        );

        let renaming = transfer_dest_rows(None, Some("a.txt"), None);
        assert_eq!(renaming.len(), 2);
        assert!(matches!(&renaming[0], ExtraRowKind::DestName(name) if name == "a.txt"));
        assert!(matches!(renaming[1], ExtraRowKind::ConflictPolicy(None)));
        assert_eq!(
            initial_focus_row(&renaming),
            Some(0),
            "the initial focus is on the name row"
        );

        let name = ExtraRowKind::DestName("a.txt".to_string());
        assert!(matches!(
            name.shape(),
            ExtraShape::Edit {
                password: false,
                numeric: false
            }
        ));
        assert_eq!(name.initial_text(), Some("a.txt"));
        assert_eq!(name.initial_index(), None);
        assert_eq!(name.initial_check(), None);
        assert!(name.items().is_empty());
        assert_eq!(name.text_key(), "op-transfer-as-name-label");
    }

    /// The verification row, for both a copy (`op-transfer-verify`) and a move
    /// (`op-transfer-verify-move`), is placed after the conflict combo with the given initial
    /// value (#1387 / #2621). It is not shown for `None`.
    ///
    /// Fails when: the row does not appear for a move, the wording keys get mixed between copy and
    /// move, the row appears for `None`, the initial value disagrees with the value passed in, or
    /// even with a name row the order stops being "name → conflict → verification".
    #[test]
    fn transfer_dest_rows_has_verify_for_copy_and_move() {
        for initial in [true, false] {
            let copy = transfer_dest_rows(None, None, Some(TransferVerifyRow::Copy(initial)));
            assert_eq!(copy.len(), 2);
            assert!(matches!(copy[0], ExtraRowKind::ConflictPolicy(None)));
            assert!(matches!(copy[1], ExtraRowKind::VerifyAfterCopy(v) if v == initial));
            assert_eq!(copy[1].initial_check(), Some(initial));
            assert!(matches!(copy[1].shape(), ExtraShape::Checkbox));
            assert_eq!(copy[1].text_key(), "op-transfer-verify");

            let renaming =
                transfer_dest_rows(None, Some("a.txt"), Some(TransferVerifyRow::Copy(initial)));
            assert_eq!(renaming.len(), 3);
            assert!(matches!(renaming[2], ExtraRowKind::VerifyAfterCopy(v) if v == initial));

            let moving = transfer_dest_rows(None, None, Some(TransferVerifyRow::Move(initial)));
            assert_eq!(moving.len(), 2);
            assert!(matches!(moving[0], ExtraRowKind::ConflictPolicy(None)));
            assert!(matches!(moving[1], ExtraRowKind::VerifyBeforeSourceDelete(v) if v == initial));
            assert_eq!(moving[1].initial_check(), Some(initial));
            assert!(matches!(moving[1].shape(), ExtraShape::Checkbox));
            assert_eq!(moving[1].text_key(), "op-transfer-verify-move");

            let renaming_move =
                transfer_dest_rows(None, Some("a.txt"), Some(TransferVerifyRow::Move(initial)));
            assert_eq!(renaming_move.len(), 3);
            assert!(
                matches!(renaming_move[2], ExtraRowKind::VerifyBeforeSourceDelete(v) if v == initial)
            );
        }
        let none = transfer_dest_rows(None, None, None);
        assert!(
            !none.iter().any(|kind| matches!(
                kind,
                ExtraRowKind::VerifyAfterCopy(_) | ExtraRowKind::VerifyBeforeSourceDelete(_)
            )),
            "a verification row appears"
        );
    }

    /// The confirmed value of verification is the check state of the row if there is one, and
    /// `None` otherwise (#1387).
    ///
    /// Fails when: it returns `Some` although there is no row, or it folds false into `None` (the
    /// caller could no longer tell "a move with no row" from "unchecked").
    #[test]
    fn verify_value_round_trips_the_row() {
        for v in [true, false] {
            assert_eq!(
                verify_value(&transfer_dest_rows(
                    None,
                    None,
                    Some(TransferVerifyRow::Copy(v))
                )),
                Some(v)
            );
            assert_eq!(
                verify_value(&transfer_dest_rows(
                    None,
                    None,
                    Some(TransferVerifyRow::Move(v))
                )),
                Some(v)
            );
        }
        assert_eq!(verify_value(&transfer_dest_rows(None, None, None)), None);
        assert_eq!(verify_value(&[]), None);
    }

    /// The confirmed value of the name field is `None` if there is no row, and `Some` even when
    /// empty if the row exists (#1473).
    ///
    /// Fails when: it returns `Some` although there is no row, or it folds an empty string into
    /// `None` (the caller could no longer tell "there was no row" from "it was emptied").
    #[test]
    fn dest_name_value_is_none_without_the_row() {
        assert_eq!(dest_name_value(&transfer_dest_rows(None, None, None)), None);
        assert_eq!(dest_name_value(&[]), None);
        assert_eq!(
            dest_name_value(&transfer_dest_rows(None, Some("a.txt"), None)),
            Some("a.txt".to_string())
        );
        assert_eq!(
            dest_name_value(&[ExtraRowKind::DestName(String::new())]),
            Some(String::new())
        );
        assert_eq!(
            conflict_policy_value(&transfer_dest_rows(
                Some(UnattendedPolicy::KeepBoth),
                Some("a"),
                None
            )),
            Some(UnattendedPolicy::KeepBoth),
            "the conflict value can be found even with the name row placed before it"
        );
    }

    #[test]
    fn duplicate_rows_are_a_numeric_count_edit_starting_at_one() {
        // #2677: The name input of a duplicate carries only one row, the number of copies. It is a
        // digits-only EDIT with a label, and the initial value is 1 (confirming without touching
        // it gives one copy as before). It is read as the typed string.
        // Fails when: the row count drifts, the digits-only restriction is lifted, the initial
        // value is not 1, or the read-back picks up a different row.
        let rows = duplicate_rows();
        assert_eq!(rows.len(), 1);
        assert!(matches!(
            rows[0].shape(),
            ExtraShape::Edit {
                password: false,
                numeric: true
            }
        ));
        assert!(rows[0].shape().has_label());
        assert_eq!(rows[0].text_key(), "op-duplicate-count-label");
        assert_eq!(rows[0].initial_text(), Some("1"));
        assert_eq!(rows[0].initial_check(), None);
        assert_eq!(
            duplicate_count_value(vec![
                ExtraRowKind::DestName("x".to_string()),
                ExtraRowKind::CopyCount("12".to_string()),
            ]),
            "12"
        );
        assert_eq!(duplicate_count_value(Vec::new()), "");
    }

    /// The destination input for creating a link is fixed at two rows: the "Type" combo and the
    /// "Store the target as a relative path (symbolic links only)" check (#1342).
    ///
    /// Fails when: the row count drifts, the combo becomes editable (`CBS_DROPDOWN`), the number
    /// of candidates does not match `LinkModeChoice::ALL`, or the initial selection disagrees
    /// with the `initial` passed in.
    #[test]
    fn create_link_rows_are_a_combo_and_a_checkbox() {
        let rows = create_link_rows(crate::domain::link::LinkMode::Symbolic { relative: false });
        assert_eq!(rows.len(), 2);
        assert!(matches!(
            rows[0],
            ExtraRowKind::LinkMode(LinkModeChoice::Symbolic)
        ));
        assert!(matches!(
            rows[0].shape(),
            ExtraShape::Combo { editable: false }
        ));
        assert_eq!(rows[0].items().len(), 2);
        assert_eq!(rows[0].initial_index(), Some(0));
        assert!(matches!(rows[1], ExtraRowKind::RelativeLink(false)));
        assert!(matches!(rows[1].shape(), ExtraShape::Checkbox));
        assert_eq!(rows[1].initial_check(), Some(false));

        let hard = create_link_rows(crate::domain::link::LinkMode::HardOrJunction);
        assert_eq!(hard[0].initial_index(), Some(1));
    }

    /// The "Store the target as a relative path" check is folded into `LinkMode` only when the
    /// combo is `Symbolic` (#1342). When it is `HardOrJunction`, the check's value is ignored.
    #[test]
    fn link_mode_value_folds_the_relative_checkbox_into_symbolic() {
        assert_eq!(
            link_mode_value(&[
                ExtraRowKind::LinkMode(LinkModeChoice::Symbolic),
                ExtraRowKind::RelativeLink(true),
            ]),
            crate::domain::link::LinkMode::Symbolic { relative: true }
        );
        assert_eq!(
            link_mode_value(&[
                ExtraRowKind::LinkMode(LinkModeChoice::HardOrJunction),
                ExtraRowKind::RelativeLink(true),
            ]),
            crate::domain::link::LinkMode::HardOrJunction
        );
        assert_eq!(
            link_mode_value(&[]),
            crate::domain::link::LinkMode::Symbolic { relative: false }
        );
    }

    /// The rows for creating a link have no Shift+Enter meaning even though they borrow the same
    /// check box form as moving the selected items (#1412) (only the row that
    /// [`move_selection_row`] looks up by name is special).
    #[test]
    fn create_link_rows_have_no_shift_enter_meaning() {
        let rows = create_link_rows(crate::domain::link::LinkMode::HardOrJunction);
        assert_eq!(move_selection_row(&rows), None);
    }
}
