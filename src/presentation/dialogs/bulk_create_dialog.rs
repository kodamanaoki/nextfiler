//! The dialog of batch file creation (#2678).
//!
//! It asks for the type (an empty file or a ShellNew template), the format of the counter (prefix,
//! start value, digits, suffix), the extension and the count, and rebuilds the preview (names and
//! statuses) on every input. It does not perform the creation itself (`CreateFilesFromTemplateJob`
//! does it in the background).
//!
//! **OK cannot be pressed if even one row of the preview is anything other than "Create"**
//! ([`is_executable`]). If it were made to create only what can be created, the preview the user
//! saw and the result would diverge, and a counter with gaps in its numbers would silently remain.
//! Names that already exist are judged by the set the caller passes
//! ([`BulkCreateRequest::existing`]), and no I/O is done here (the module doc of
//! `application::bulk_create`).
//!
//! The chosen settings are not saved, and it starts from the defaults every time (the same
//! decision as checksum creation, #1391).
//!
//! [`is_executable`]: crate::application::bulk_create::is_executable

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_INSERTCOLUMNW, LVM_INSERTITEMW,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_NOSORTHEADER, LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EN_CHANGE, ES_AUTOHSCROLL, ES_NUMBER, GetDlgItem, GetWindowTextLengthW, GetWindowTextW,
    SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETREDRAW, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::application::batch_rename::MAX_ZERO_PAD_WIDTH;
use crate::application::bulk_create::{
    BulkCreateSpec, BulkCreateSpecError, BulkNamePlanEntry, BulkNameStatus, ExistingNames,
    MAX_BULK_CREATE_COUNT, is_executable, normalize_extension, plan,
};
use crate::domain::shell_new::{ShellNewContent, ShellNewTemplate};
use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;
use std::cell::RefCell;
use std::rc::Rc;

/// One option of the type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BulkCreateKind {
    /// The name shown in the combo.
    pub label: String,
    /// The base name used for the default prefix (`新しいテキスト ドキュメント` etc.).
    pub stem: String,
    /// The content to create. `None` is an empty file (the user types the extension).
    pub template: Option<ShellNewTemplate>,
}

/// The material handed to the dialog (fixed at the moment of the press).
#[derive(Clone, Debug)]
pub struct BulkCreateRequest {
    /// The options of the type. The first is the empty file.
    pub kinds: Vec<BulkCreateKind>,
    /// The names that already exist at the destination (all items the pane holds, before the
    /// filter).
    pub existing: ExistingNames,
}

/// What was confirmed with OK.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BulkCreateChoice {
    /// The content to create (for an empty file, a `NullFile` template with the user's
    /// extension).
    pub template: ShellNewTemplate,
    /// The names to create (in numeric order).
    pub names: Vec<String>,
}

/// The input of the screen (still as strings).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkCreateInputs {
    pub prefix: String,
    pub suffix: String,
    pub extension: String,
    pub start: String,
    pub width: String,
    pub count: String,
}

/// The reason the input cannot be accepted as a format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BulkInputError {
    /// The start value is not a number (including empty).
    Start,
    /// The digits are not a number or exceed the limit.
    Width,
    /// The count is not a number or is outside 1 to the limit.
    Count,
    /// Advancing from the start value by the count makes the number overflow.
    StartTooLarge,
}

/// The pure-function part that builds the format from the input.
pub fn parse_spec(inputs: &BulkCreateInputs) -> Result<BulkCreateSpec, BulkInputError> {
    let start = inputs
        .start
        .trim()
        .parse::<u64>()
        .map_err(|_| BulkInputError::Start)?;
    let width = match inputs.width.trim() {
        "" => 0,
        w => w.parse::<usize>().map_err(|_| BulkInputError::Width)?,
    };
    if width > MAX_ZERO_PAD_WIDTH {
        return Err(BulkInputError::Width);
    }
    let count = inputs
        .count
        .trim()
        .parse::<usize>()
        .map_err(|_| BulkInputError::Count)?;
    if count == 0 || count > MAX_BULK_CREATE_COUNT {
        return Err(BulkInputError::Count);
    }
    // A start value for which the last number overflows (`NumberOverflow` of
    // `BulkCreateSpec::names`). To name the reason, it is refused here before the preview is built.
    if start.checked_add(count as u64 - 1).is_none() {
        return Err(BulkInputError::StartTooLarge);
    }
    Ok(BulkCreateSpec {
        prefix: inputs.prefix.clone(),
        suffix: inputs.suffix.clone(),
        extension: normalize_extension(&inputs.extension),
        start,
        width,
        count,
    })
}

/// The content to create for the chosen type. For an empty file, it synthesizes a `NullFile`
/// template with the extension from the input.
pub fn template_for(kind: &BulkCreateKind, extension: &str) -> ShellNewTemplate {
    match &kind.template {
        Some(t) => t.clone(),
        None => ShellNewTemplate {
            extension: normalize_extension(extension),
            display_name: kind.label.clone(),
            item_name: None,
            content: ShellNewContent::NullFile,
        },
    }
}

/// The default prefix (one space between the base name and the number, close to the look of
/// Explorer's `新しいフォルダー (2)`).
pub fn default_prefix(stem: &str) -> String {
    format!("{stem} ")
}

/// The one line shown below the preview.
pub fn summary_text(result: &Result<Vec<BulkNamePlanEntry>, BulkInputError>) -> String {
    match result {
        Err(BulkInputError::Start) => crate::fl!("bulk-create-error-start"),
        Err(BulkInputError::StartTooLarge) => crate::fl!("bulk-create-error-start-too-large"),
        Err(BulkInputError::Width) => {
            crate::fl!("bulk-create-error-width", max = MAX_ZERO_PAD_WIDTH)
        }
        Err(BulkInputError::Count) => {
            crate::fl!("bulk-create-error-count", max = MAX_BULK_CREATE_COUNT)
        }
        Ok(rows) => {
            let exists = rows
                .iter()
                .filter(|r| r.status == BulkNameStatus::Exists)
                .count();
            let invalid = rows
                .iter()
                .filter(|r| r.status == BulkNameStatus::Invalid)
                .count();
            if exists == 0 && invalid == 0 {
                crate::fl!("bulk-create-summary-ok", count = rows.len())
            } else {
                crate::fl!(
                    "bulk-create-summary-blocked",
                    exists = exists,
                    invalid = invalid
                )
            }
        }
    }
}

fn status_text(status: BulkNameStatus) -> String {
    match status {
        BulkNameStatus::Create => crate::fl!("bulk-create-status-create"),
        BulkNameStatus::Exists => crate::fl!("bulk-create-status-exists"),
        BulkNameStatus::Invalid => crate::fl!("bulk-create-status-invalid"),
    }
}

const ID_KIND_LABEL: i32 = 101;
const ID_KIND_COMBO: i32 = 102;
const ID_PREFIX_LABEL: i32 = 103;
const ID_PREFIX_EDIT: i32 = 104;
const ID_SUFFIX_LABEL: i32 = 105;
const ID_SUFFIX_EDIT: i32 = 106;
const ID_START_LABEL: i32 = 107;
const ID_START_EDIT: i32 = 108;
const ID_WIDTH_LABEL: i32 = 109;
const ID_WIDTH_EDIT: i32 = 110;
const ID_COUNT_LABEL: i32 = 111;
const ID_COUNT_EDIT: i32 = 112;
const ID_EXT_LABEL: i32 = 113;
const ID_EXT_EDIT: i32 = 114;
const ID_PREVIEW: i32 = 115;
const ID_SUMMARY: i32 = 116;

/// BS_DEFPUSHBUTTON: the default button, fired by Enter.
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);
const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;
const CBN_SELCHANGE: u32 = 1;

// Layout (based on 96 DPI).
const DIALOG_WIDTH: i32 = 520;
const MARGIN_X: i32 = 16;
const CONTENT_W: i32 = DIALOG_WIDTH - MARGIN_X * 2;
const ROW_H: i32 = 22;
const EDIT_H: i32 = 24;
const ROW_STEP: i32 = 32;
/// The width of the labels. The left column (type, prefix, extension). Wide enough for the longest
/// of every catalog (#2988); pinned by `bulk_create_labels_fit_every_catalog`.
const LABEL_W: i32 = 96;
/// The width of the labels of the right column (suffix, digits). 68 for the fr `Chiffres :` and `Nombre :` (#3020).
const LABEL2_W: i32 = 68;
/// The width of one column of a row laid out in 2 columns (including the label).
const HALF_W: i32 = CONTENT_W / 2;
/// The width of one column of a row laid out in 3 columns (start value, digits, count), including
/// the label.
const THIRD_W: i32 = CONTENT_W / 3;
const KIND_Y: i32 = 14;
/// The height of the combo includes the drop-down (the `CBS_DROPDOWNLIST` convention).
const KIND_COMBO_H: i32 = 240;
const NAME_Y: i32 = KIND_Y + ROW_STEP;
const NUMBER_Y: i32 = NAME_Y + ROW_STEP;
const EXT_Y: i32 = NUMBER_Y + ROW_STEP;
const PREVIEW_Y: i32 = EXT_Y + ROW_STEP + 4;
const PREVIEW_H: i32 = 220;
const SUMMARY_Y: i32 = PREVIEW_Y + PREVIEW_H + 6;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 4;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;
/// The column widths of the preview (name, status). The total is the content width minus the
/// scroll bar.
const PREVIEW_COL_WIDTHS: [i32; 2] = [330, 130];

fn all_control_ids() -> [i32; 18] {
    [
        ID_KIND_LABEL,
        ID_KIND_COMBO,
        ID_PREFIX_LABEL,
        ID_PREFIX_EDIT,
        ID_SUFFIX_LABEL,
        ID_SUFFIX_EDIT,
        ID_START_LABEL,
        ID_START_EDIT,
        ID_WIDTH_LABEL,
        ID_WIDTH_EDIT,
        ID_COUNT_LABEL,
        ID_COUNT_EDIT,
        ID_EXT_LABEL,
        ID_EXT_EDIT,
        ID_PREVIEW,
        ID_SUMMARY,
        ID_OK,
        ID_CANCEL,
    ]
}

fn set_enabled(window: HWND, ctrl_id: i32, enabled: bool) {
    unsafe {
        if let Ok(c) = GetDlgItem(Some(window), ctrl_id) {
            let _ = EnableWindow(c, enabled);
        }
    }
}

fn get_text(window: HWND, ctrl_id: i32) -> String {
    let Ok(ctrl) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
        return String::new();
    };
    unsafe {
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

struct DialogState {
    request: BulkCreateRequest,
    /// The type that was selected just before (the source of the prefix replacement).
    kind: usize,
    /// Whether `on_create` has finished putting in the initial values. A flag so that the
    /// `EN_CHANGE` raised by the initial `SetWindowTextW` does not draw a half-built preview.
    ready: bool,
    result: Option<BulkCreateChoice>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn selected_kind(window: HWND) -> usize {
        unsafe {
            GetDlgItem(Some(window), ID_KIND_COMBO)
                .map(|c| SendMessageW(c, CB_GETCURSEL, None, None).0)
                .ok()
                .filter(|&i| i >= 0)
                .map(|i| i as usize)
                .unwrap_or(0)
        }
    }

    fn inputs(window: HWND) -> BulkCreateInputs {
        BulkCreateInputs {
            prefix: get_text(window, ID_PREFIX_EDIT),
            suffix: get_text(window, ID_SUFFIX_EDIT),
            extension: get_text(window, ID_EXT_EDIT),
            start: get_text(window, ID_START_EDIT),
            width: get_text(window, ID_WIDTH_EDIT),
            count: get_text(window, ID_COUNT_EDIT),
        }
    }

    fn current_plan(
        &self,
        window: HWND,
    ) -> Result<(BulkCreateSpec, Vec<BulkNamePlanEntry>), BulkInputError> {
        let spec = parse_spec(&Self::inputs(window))?;
        // The count and the number overflow have been checked by `parse_spec`, so `plan` does not
        // fail, but they are mapped anyway so that the reason is not mixed up even if the rule
        // changes on only one side.
        let rows = plan(&spec, &self.request.existing).map_err(|e| match e {
            BulkCreateSpecError::CountOutOfRange => BulkInputError::Count,
            BulkCreateSpecError::NumberOverflow => BulkInputError::StartTooLarge,
        })?;
        Ok((spec, rows))
    }

    /// Rebuilds the preview, the summary and whether OK is available from the current input.
    fn refresh(&self, window: HWND) {
        if !self.ready {
            return;
        }
        let result = self.current_plan(window).map(|(_, rows)| rows);
        let rows: &[BulkNamePlanEntry] = result.as_deref().unwrap_or(&[]);
        // SAFETY: Replaces the contents of the ListView created as a child of `window`.
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_PREVIEW) {
                // Up to 1000 rows are rebuilt on every keystroke, so drawing is stopped during the
                // replacement (to avoid flicker and the input lag of redrawing row by row).
                SendMessageW(lv, WM_SETREDRAW, Some(WPARAM(0)), None);
                SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
                for (row_index, row) in rows.iter().enumerate() {
                    for (col_index, text) in [row.name.clone(), status_text(row.status)]
                        .iter()
                        .enumerate()
                    {
                        let mut wide: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        let mut item = LVITEMW {
                            mask: LVIF_TEXT,
                            iItem: row_index as i32,
                            iSubItem: col_index as i32,
                            pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                            cchTextMax: wide.len() as i32,
                            ..Default::default()
                        };
                        let msg = if col_index == 0 {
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
                SendMessageW(lv, WM_SETREDRAW, Some(WPARAM(1)), None);
                let _ = InvalidateRect(Some(lv), None, true);
            }
        }
        set_text(window, ID_SUMMARY, &summary_text(&result));
        set_enabled(window, ID_OK, is_executable(rows));
    }

    /// Updates the fields when the type is switched. The extension is fixed (dimmed) for a
    /// template and can be typed for an empty file. The prefix is replaced with the new type's
    /// default **if it is still the previous type's default** (a prefix the user typed themselves
    /// is not broken; the same decision as `swap_extension` of checksum creation).
    fn apply_kind(&mut self, window: HWND, kind: usize) {
        let Some(new_kind) = self.request.kinds.get(kind) else {
            return;
        };
        let old_default = self
            .request
            .kinds
            .get(self.kind)
            .map(|k| default_prefix(&k.stem));
        let prefix = get_text(window, ID_PREFIX_EDIT);
        if old_default.as_deref() == Some(prefix.as_str()) || !self.ready {
            set_text(window, ID_PREFIX_EDIT, &default_prefix(&new_kind.stem));
        }
        match &new_kind.template {
            Some(t) => {
                set_text(window, ID_EXT_EDIT, &t.extension);
                set_enabled(window, ID_EXT_EDIT, false);
            }
            None => {
                // When switching to an empty file, the extension starts empty (leaving the previous
                // template's extension makes it easy to create a broken file such as a `.docx`
                // with no content).
                if self.ready {
                    set_text(window, ID_EXT_EDIT, "");
                }
                set_enabled(window, ID_EXT_EDIT, true);
            }
        }
        self.kind = kind;
    }

    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        // SAFETY: Initializes the common controls. Calling it several times is harmless.
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        let label = |id: i32, text: &str, x: i32, y: i32, w: i32| {
            ControlBuilder::new(window, dpi)
                .text(text)
                .rect(x, y + 4, w, ROW_H)
                .id(id)
                .build()
        };
        // `ES_AUTOHSCROLL`: without it, a single-line EDIT discards key input at the right edge of
        // the display width (#985).
        let edit = |id: i32, x: i32, y: i32, w: i32, number: bool| {
            let mut style = WS_CHILD.0 | WS_VISIBLE.0 | ES_AUTOHSCROLL as u32;
            if number {
                style |= ES_NUMBER as u32;
            }
            ControlBuilder::new(window, dpi)
                .class(w!("EDIT"))
                .style(WINDOW_STYLE(style))
                .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                .rect(x, y, w, EDIT_H)
                .id(id)
                .build()
        };

        label(
            ID_KIND_LABEL,
            &crate::fl!("bulk-create-kind-label"),
            MARGIN_X,
            KIND_Y,
            LABEL_W,
        )?;
        let combo = ControlBuilder::new(window, dpi)
            .class(w!("COMBOBOX"))
            .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST))
            .rect(
                MARGIN_X + LABEL_W,
                KIND_Y,
                CONTENT_W - LABEL_W,
                KIND_COMBO_H,
            )
            .id(ID_KIND_COMBO)
            .build()?;
        for kind in &self.request.kinds {
            let wide: Vec<u16> = kind
                .label
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: Passes to the combo just created a null-terminated string that lives only
            // for the duration of the call.
            unsafe {
                SendMessageW(
                    combo,
                    CB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }

        // Prefix | Suffix
        label(
            ID_PREFIX_LABEL,
            &crate::fl!("bulk-create-prefix-label"),
            MARGIN_X,
            NAME_Y,
            LABEL_W,
        )?;
        edit(
            ID_PREFIX_EDIT,
            MARGIN_X + LABEL_W,
            NAME_Y,
            HALF_W - LABEL_W - 8,
            false,
        )?;
        label(
            ID_SUFFIX_LABEL,
            &crate::fl!("bulk-create-suffix-label"),
            MARGIN_X + HALF_W,
            NAME_Y,
            LABEL2_W,
        )?;
        edit(
            ID_SUFFIX_EDIT,
            MARGIN_X + HALF_W + LABEL2_W,
            NAME_Y,
            HALF_W - LABEL2_W,
            false,
        )?;

        // Start | Digits | Count
        let number_edit_w = THIRD_W - LABEL2_W - 8;
        for (column, (label_id, edit_id, text)) in [
            (
                ID_START_LABEL,
                ID_START_EDIT,
                crate::fl!("bulk-create-start-label"),
            ),
            (
                ID_WIDTH_LABEL,
                ID_WIDTH_EDIT,
                crate::fl!("bulk-create-width-label"),
            ),
            (
                ID_COUNT_LABEL,
                ID_COUNT_EDIT,
                crate::fl!("bulk-create-count-label"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let x = MARGIN_X + THIRD_W * column as i32;
            label(label_id, &text, x, NUMBER_Y, LABEL2_W)?;
            edit(edit_id, x + LABEL2_W, NUMBER_Y, number_edit_w, true)?;
        }

        label(
            ID_EXT_LABEL,
            &crate::fl!("bulk-create-ext-label"),
            MARGIN_X,
            EXT_Y,
            LABEL_W,
        )?;
        edit(ID_EXT_EDIT, MARGIN_X + LABEL_W, EXT_Y, 120, false)?;

        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | LVS_REPORT
                    | LVS_SHOWSELALWAYS
                    | LVS_NOSORTHEADER,
            ))
            .rect(MARGIN_X, PREVIEW_Y, CONTENT_W, PREVIEW_H)
            .id(ID_PREVIEW)
            .build()?;
        // SAFETY: Sends the initialization messages to the ListView just created.
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_PREVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("bulk-create-col-name"),
                    crate::fl!("bulk-create-col-status"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH,
                        cx: s(PREVIEW_COL_WIDTHS[index], dpi),
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    SendMessageW(
                        lv,
                        LVM_INSERTCOLUMNW,
                        Some(WPARAM(index)),
                        Some(LPARAM(&mut col as *mut _ as isize)),
                    );
                }
            }
        }

        ControlBuilder::new(window, dpi)
            .rect(MARGIN_X, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        let buttons = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        for (index, (id, text, style)) in [
            (
                ID_OK,
                crate::fl!("common-ok"),
                WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON,
            ),
            (
                ID_CANCEL,
                crate::fl!("common-cancel"),
                WS_CHILD | WS_VISIBLE,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&text)
                .style(style)
                .rect_raw(
                    buttons[index],
                    s(BUTTON_Y, dpi),
                    s(BUTTON_WIDTH, dpi),
                    s(BUTTON_HEIGHT, dpi),
                )
                .id(id);
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(window, &all_control_ids(), self.h_font);
        Ok(())
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        // Start from the first one (the empty file). It is an option every PC has, so the default
        // look does not wobble even if the order of the templates changes in the registry.
        let initial = 0;
        // SAFETY: Sets the selection of the combo that has been created.
        unsafe {
            if let Ok(c) = GetDlgItem(Some(window), ID_KIND_COMBO) {
                SendMessageW(c, CB_SETCURSEL, Some(WPARAM(initial)), None);
            }
        }
        self.apply_kind(window, initial);
        set_text(window, ID_SUFFIX_EDIT, "");
        set_text(window, ID_START_EDIT, "1");
        set_text(window, ID_WIDTH_EDIT, "2");
        set_text(window, ID_COUNT_EDIT, "10");
        self.ready = true;
        self.refresh(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        match id {
            ID_OK => {
                let Ok((spec, rows)) = self.current_plan(window) else {
                    return LRESULT(0);
                };
                // OK is stopped by dimming, but Enter (the default button) may not go through the
                // dimming, so check here too.
                if !is_executable(&rows) {
                    return LRESULT(0);
                }
                let Some(kind) = self.request.kinds.get(Self::selected_kind(window)) else {
                    return LRESULT(0);
                };
                self.result = Some(BulkCreateChoice {
                    template: template_for(kind, &spec.extension),
                    names: rows.into_iter().map(|r| r.name).collect(),
                });
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            ID_KIND_COMBO if code == CBN_SELCHANGE => {
                let kind = Self::selected_kind(window);
                self.apply_kind(window, kind);
                self.refresh(window);
            }
            ID_PREFIX_EDIT | ID_SUFFIX_EDIT | ID_START_EDIT | ID_WIDTH_EDIT | ID_COUNT_EDIT
            | ID_EXT_EDIT
                if code == EN_CHANGE =>
            {
                self.refresh(window)
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct BulkCreateDialog {
    parent: HWND,
}

impl BulkCreateDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Asks for the content of the batch creation. `None` is an abort (Cancel or close).
    pub fn show(&self, request: &BulkCreateRequest, h_font: HFONT) -> Option<BulkCreateChoice> {
        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = initial_font.unwrap_or(h_font);

        let state = Rc::new(RefCell::new(DialogState {
            request: request.clone(),
            kind: 0,
            ready: false,
            result: None,
            h_font: effective_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = crate::fl!("bulk-create-title");
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerBulkCreateDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                if let Some(f) = initial_font {
                    unsafe {
                        let _ = DeleteObject(f.into());
                    }
                }
                return None;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        if let Some(f) = initial_font {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::layout_constants::assert_label_fits_in_every_catalog;

    /// Every caption fits the label it is drawn in, in every catalog (#2988). The extension caption
    /// of de ran a pixel past the old width.
    #[test]
    fn bulk_create_labels_fit_every_catalog() {
        for key in [
            "bulk-create-kind-label",
            "bulk-create-prefix-label",
            "bulk-create-ext-label",
        ] {
            assert_label_fits_in_every_catalog(key, LABEL_W, ROW_H);
        }
        for key in [
            "bulk-create-suffix-label",
            "bulk-create-start-label",
            "bulk-create-width-label",
            "bulk-create-count-label",
        ] {
            assert_label_fits_in_every_catalog(key, LABEL2_W, ROW_H);
        }
    }

    fn inputs(start: &str, width: &str, count: &str) -> BulkCreateInputs {
        BulkCreateInputs {
            prefix: "memo_".into(),
            suffix: String::new(),
            extension: "txt".into(),
            start: start.into(),
            width: width.into(),
            count: count.into(),
        }
    }

    #[test]
    fn parse_spec_reads_numbers_and_normalizes_the_extension() {
        let spec = parse_spec(&inputs(" 7 ", "3", "5")).unwrap();
        assert_eq!(
            (spec.start, spec.width, spec.count, spec.extension.as_str()),
            (7, 3, 5, ".txt")
        );
        // Empty digits mean 0 (no zero padding).
        assert_eq!(parse_spec(&inputs("1", "", "1")).unwrap().width, 0);
    }

    #[test]
    fn parse_spec_rejects_each_field_by_name() {
        assert_eq!(
            parse_spec(&inputs("", "2", "1")),
            Err(BulkInputError::Start)
        );
        assert_eq!(
            parse_spec(&inputs("1", &(MAX_ZERO_PAD_WIDTH + 1).to_string(), "1")),
            Err(BulkInputError::Width)
        );
        assert_eq!(
            parse_spec(&inputs("1", "2", "0")),
            Err(BulkInputError::Count)
        );
        // A start value for which the last number overflows is refused with the reason named, even
        // though it can be read as a number.
        assert_eq!(
            parse_spec(&inputs(&(u64::MAX - 1).to_string(), "2", "3")),
            Err(BulkInputError::StartTooLarge)
        );
        assert!(parse_spec(&inputs(&(u64::MAX - 1).to_string(), "2", "2")).is_ok());
        assert_eq!(
            parse_spec(&inputs("1", "2", &(MAX_BULK_CREATE_COUNT + 1).to_string())),
            Err(BulkInputError::Count)
        );
    }

    /// An empty file synthesizes a `NullFile` with the extension from the input, and a template is
    /// used as is (the input's extension is not looked at — so that the value of the dimmed field
    /// does not make the content and the extension disagree).
    #[test]
    fn template_for_synthesizes_only_the_empty_file() {
        let empty = BulkCreateKind {
            label: "Empty".into(),
            stem: "New File".into(),
            template: None,
        };
        let t = template_for(&empty, "md");
        assert_eq!(t.extension, ".md");
        assert_eq!(t.content, ShellNewContent::NullFile);

        let zip = ShellNewTemplate {
            extension: ".zip".into(),
            display_name: "Zip".into(),
            item_name: None,
            content: ShellNewContent::Data(vec![0x50, 0x4b]),
        };
        let kind = BulkCreateKind {
            label: "Zip".into(),
            stem: "New Zip".into(),
            template: Some(zip.clone()),
        };
        assert_eq!(template_for(&kind, ".txt"), zip);
    }

    /// The preview's columns fit inside the content width (if they stick out, a horizontal scroll
    /// bar appears and hides the status column).
    #[test]
    fn preview_columns_fit_inside_the_list() {
        assert!(PREVIEW_COL_WIDTHS.iter().sum::<i32>() < CONTENT_W - 20);
    }
}
