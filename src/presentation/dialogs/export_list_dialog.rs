//! The options dialog of the CSV/TSV export of a list (#1366) and the choice of the save location.
//!
//! The dispatch target of `export-list` (`ListExportController::open`) opens them in this order:
//!
//! 1. [`ExportListDialog`] — picks the format (CSV / TSV), the BOM, the columns and the subfolders.
//! 2. [`choose_export_path`] — picks the destination with `IFileSaveDialog` (the OS shows the
//!    overwrite confirmation).
//!
//! Both are called through `DialogService` (tests answer with a mock). The export itself is not
//! done here — the job (`ExportListJob`) scans and writes in the background.

use windows::Win32::Foundation::{HWND, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, GetDlgItem, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::list_export::{ExportColumn, ExportFormat, ExportOptions};
use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

/// The description of the target handed to the dialog (fixed at the moment the command was
/// invoked).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportDialogRequest {
    /// The number of (top-level) rows to export.
    pub item_count: usize,
    /// Whether these are the checked rows (`false` means every row being shown).
    pub from_checked: bool,
    /// Whether the target contains folders. Without any, "Include the contents of subfolders" is
    /// meaningless, so it is disabled.
    pub has_dirs: bool,
    /// Whether "Include the contents of subfolders" can be chosen. If not, the reason.
    pub recursion: Recursion,
}

/// Whether "Include the contents of subfolders" can be chosen (assuming there are folders).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recursion {
    Available,
    /// The file system to descend into could not be resolved for even one row (a cross-FS
    /// aggregated listing, or a list of section headings). Descending only into what could be
    /// resolved would silently leave the contents out of some of the folders only.
    Unresolvable,
    /// A list of search results. Its rows are a collection of what was hit by scanning the
    /// contents recursively to begin with, and rows hit under a folder are lined up as well —
    /// descending would output the same item twice (a PR review finding).
    SearchResults,
}

const ID_TARGET: i32 = 101;
const ID_FORMAT_LABEL: i32 = 102;
const ID_CSV: i32 = 103;
const ID_TSV: i32 = 104;
const ID_BOM: i32 = 105;
const ID_COLUMNS_LABEL: i32 = 106;
const ID_RECURSIVE: i32 = 107;
const ID_RECURSIVE_NOTE: i32 = 108;
/// The column check boxes are numbered from this id in the order of [`ExportColumn::ALL`].
const ID_COLUMN_FIRST: i32 = 120;

/// BS_DEFPUSHBUTTON: the default button, fired by Enter.
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);
const BST_CHECKED: usize = 1;

// Layout constants (relative to 96 DPI).
const DIALOG_WIDTH: i32 = 440;
const MARGIN_X: i32 = 16;
const CONTENT_W: i32 = DIALOG_WIDTH - MARGIN_X * 2;
const ROW_H: i32 = 22;
const ROW_STEP: i32 = 26;
const TARGET_Y: i32 = 14;
const FORMAT_Y: i32 = TARGET_Y + ROW_STEP + 6;
const FORMAT_LABEL_W: i32 = 80;
const RADIO_W: i32 = 90;
const BOM_Y: i32 = FORMAT_Y + ROW_STEP;
const COLUMNS_LABEL_Y: i32 = BOM_Y + ROW_STEP + 8;
const COLUMNS_Y: i32 = COLUMNS_LABEL_Y + ROW_STEP;
/// The column check boxes are laid out in 2 columns.
const COLUMN_W: i32 = CONTENT_W / 2;
const COLUMN_ROWS: i32 = (ExportColumn::ALL.len() as i32 + 1) / 2;
const RECURSIVE_Y: i32 = COLUMNS_Y + COLUMN_ROWS * ROW_STEP + 8;
const RECURSIVE_NOTE_Y: i32 = RECURSIVE_Y + ROW_STEP;
/// The note can wrap onto 2 lines in ja, so room for 2 lines is reserved (STATIC wraps by default;
/// #967).
const RECURSIVE_NOTE_H: i32 = ROW_H * 2;
const BUTTON_AREA_TOP: i32 = RECURSIVE_NOTE_Y + RECURSIVE_NOTE_H + 4;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

/// The id of the check box of column `index` (its position in [`ExportColumn::ALL`]).
fn column_id(index: usize) -> i32 {
    ID_COLUMN_FIRST + index as i32
}

fn column_label(column: ExportColumn) -> String {
    column.header_label()
}

/// The placements relative to 96 DPI (the id and x, y, w, h). The buttons are right-aligned, so
/// they are handled separately.
fn placements() -> Vec<(i32, (i32, i32, i32, i32))> {
    let mut places = vec![
        (ID_TARGET, (MARGIN_X, TARGET_Y, CONTENT_W, ROW_H)),
        (
            ID_FORMAT_LABEL,
            (MARGIN_X, FORMAT_Y + 3, FORMAT_LABEL_W, ROW_H),
        ),
        (
            ID_CSV,
            (MARGIN_X + FORMAT_LABEL_W, FORMAT_Y, RADIO_W, ROW_H),
        ),
        (
            ID_TSV,
            (
                MARGIN_X + FORMAT_LABEL_W + RADIO_W,
                FORMAT_Y,
                RADIO_W,
                ROW_H,
            ),
        ),
        (ID_BOM, (MARGIN_X, BOM_Y, CONTENT_W, ROW_H)),
        (
            ID_COLUMNS_LABEL,
            (MARGIN_X, COLUMNS_LABEL_Y, CONTENT_W, ROW_H),
        ),
    ];
    for index in 0..ExportColumn::ALL.len() {
        let row = (index / 2) as i32;
        let col = (index % 2) as i32;
        places.push((
            column_id(index),
            (
                MARGIN_X + col * COLUMN_W,
                COLUMNS_Y + row * ROW_STEP,
                COLUMN_W,
                ROW_H,
            ),
        ));
    }
    places.push((ID_RECURSIVE, (MARGIN_X, RECURSIVE_Y, CONTENT_W, ROW_H)));
    places.push((
        ID_RECURSIVE_NOTE,
        (
            MARGIN_X + 18,
            RECURSIVE_NOTE_Y,
            CONTENT_W - 18,
            RECURSIVE_NOTE_H,
        ),
    ));
    places
}

fn all_control_ids() -> Vec<i32> {
    let mut ids: Vec<i32> = placements().into_iter().map(|(id, _)| id).collect();
    ids.extend([ID_OK, ID_CANCEL]);
    ids
}

/// Reads the real state of a check box / radio button (an auto-check has already toggled by the
/// time of the notification).
fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        GetDlgItem(Some(window), ctrl_id)
            .map(|c| SendMessageW(c, BM_GETCHECK, None, None).0 as usize == BST_CHECKED)
            .unwrap_or(false)
    }
}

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

fn set_enabled(window: HWND, ctrl_id: i32, enabled: bool) {
    unsafe {
        if let Ok(c) = GetDlgItem(Some(window), ctrl_id) {
            let _ = EnableWindow(c, enabled);
        }
    }
}

/// The reason "Include the contents of subfolders" is disabled. `None` if it is enabled.
///
/// No reason is shown when there are no folders (that it cannot be chosen is self-evident, and the
/// note would be noise).
fn recursion_note(request: &ExportDialogRequest) -> Option<String> {
    if !request.has_dirs {
        return None;
    }
    match request.recursion {
        Recursion::Available => None,
        Recursion::Unresolvable => Some(crate::fl!("export-list-recursive-unavailable")),
        Recursion::SearchResults => Some(crate::fl!("export-list-recursive-search")),
    }
}

/// Whether "Include the contents of subfolders" can be chosen.
fn can_recurse(request: &ExportDialogRequest) -> bool {
    request.has_dirs && request.recursion == Recursion::Available
}

struct DialogState {
    request: ExportDialogRequest,
    initial: ExportOptions,
    /// The settings confirmed with OK. They stay `None` on cancel or close.
    result: Option<ExportOptions>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    /// Reads the settings from the state of the screen. The columns are in the order of
    /// [`ExportColumn::ALL`].
    fn read_options(window: HWND) -> ExportOptions {
        let columns = ExportColumn::ALL
            .iter()
            .enumerate()
            .filter(|(index, _)| is_checked(window, column_id(*index)))
            .map(|(_, column)| *column)
            .collect();
        ExportOptions {
            format: if is_checked(window, ID_TSV) {
                ExportFormat::Tsv
            } else {
                ExportFormat::Csv
            },
            bom: is_checked(window, ID_BOM),
            columns,
            recursive: is_checked(window, ID_RECURSIVE),
        }
    }

    /// Disables OK when no column is selected (the file would be empty apart from the heading).
    fn update_ok(window: HWND) {
        let any = (0..ExportColumn::ALL.len()).any(|index| is_checked(window, column_id(index)));
        set_enabled(window, ID_OK, any);
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        let dpi = self.dpi;
        let places = placements();
        let rect_of = |id: i32| {
            places
                .iter()
                .find(|(pid, _)| *pid == id)
                .map(|(_, r)| *r)
                .unwrap_or_default()
        };
        let checkbox = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);

        let target_text = if self.request.from_checked {
            crate::fl!(
                "export-list-target-checked",
                count = self.request.item_count
            )
        } else {
            crate::fl!("export-list-target-all", count = self.request.item_count)
        };
        let statics = [
            (ID_TARGET, target_text),
            (ID_FORMAT_LABEL, crate::fl!("export-list-format-label")),
            (ID_COLUMNS_LABEL, crate::fl!("export-list-columns-label")),
            (
                ID_RECURSIVE_NOTE,
                recursion_note(&self.request).unwrap_or_default(),
            ),
        ];
        for (id, text) in statics {
            let (x, y, w, h) = rect_of(id);
            let _ = ControlBuilder::new(window, dpi)
                .text(&text)
                .rect(x, y, w, h)
                .id(id)
                .build();
        }

        let radio = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32);
        for (index, (id, text)) in [(ID_CSV, "CSV"), (ID_TSV, "TSV")].into_iter().enumerate() {
            let (x, y, w, h) = rect_of(id);
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(radio)
                .rect(x, y, w, h)
                .id(id);
            let _ = if index == 0 {
                builder.build()
            } else {
                builder.group_member(GroupMember::Radio).build()
            };
        }

        let (x, y, w, h) = rect_of(ID_BOM);
        let _ = ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("export-list-bom"))
            .style(checkbox)
            .rect(x, y, w, h)
            .id(ID_BOM)
            .build();

        for (index, column) in ExportColumn::ALL.iter().enumerate() {
            let (x, y, w, h) = rect_of(column_id(index));
            let _ = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&column_label(*column))
                .style(checkbox)
                .rect(x, y, w, h)
                .id(column_id(index))
                .build();
        }

        let (x, y, w, h) = rect_of(ID_RECURSIVE);
        let _ = ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("export-list-recursive"))
            .style(checkbox)
            .rect(x, y, w, h)
            .id(ID_RECURSIVE)
            .build();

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
            let _ = if index == 0 {
                builder.build()
            } else {
                builder.group_member(GroupMember::Button).build()
            };
        }

        DialogHelper::apply_font_to_controls(window, &all_control_ids(), self.h_font);

        // Initial state. `BM_SETCHECK` does not make radio buttons exclusive, so both are set
        // explicitly.
        let initial = self.initial.clone();
        set_checked(window, ID_CSV, initial.format == ExportFormat::Csv);
        set_checked(window, ID_TSV, initial.format == ExportFormat::Tsv);
        set_checked(window, ID_BOM, initial.bom);
        for (index, column) in ExportColumn::ALL.iter().enumerate() {
            set_checked(window, column_id(index), initial.columns.contains(column));
        }
        let can_recurse = can_recurse(&self.request);
        set_checked(window, ID_RECURSIVE, can_recurse && initial.recursive);
        set_enabled(window, ID_RECURSIVE, can_recurse);
        DialogState::update_ok(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        // Look at the id before closing (a lesson from #2240, which exposed an existing dialog
        // that closed without looking at the id).
        match id {
            ID_OK => {
                let mut options = Self::read_options(window);
                // Do not descend even if a disabled check is left set (the initial value is built
                // not to set it, but just in case).
                options.recursive &= can_recurse(&self.request);
                if options.columns.is_empty() {
                    return LRESULT(0);
                }
                self.result = Some(options);
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ if (ID_COLUMN_FIRST..column_id(ExportColumn::ALL.len())).contains(&id) => {
                Self::update_ok(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        // Cleanup of the font created on a DPI change (`show` deletes only the first font).
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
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
            self.h_font = new_font;
        }

        let scale = |v: i32| s(v, new_dpi);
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
            for (id, (x, y, w, h)) in placements() {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        scale(x),
                        scale(y),
                        scale(w),
                        scale(h),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let buttons = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, new_dpi);
            for (index, id) in [ID_OK, ID_CANCEL].into_iter().enumerate() {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        buttons[index],
                        scale(BUTTON_Y),
                        scale(BUTTON_WIDTH),
                        scale(BUTTON_HEIGHT),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }
}

pub struct ExportListDialog {
    parent: HWND,
}

impl ExportListDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Asks for the export settings. `None` means abort (cancel or close).
    ///
    /// `initial` is used as the initial state (the caller passes the defaults — the settings are
    /// not saved).
    pub fn show(
        &self,
        request: &ExportDialogRequest,
        initial: &ExportOptions,
        h_font: HFONT,
    ) -> Option<ExportOptions> {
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
            initial: initial.clone(),
            result: None,
            h_font: effective_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = crate::fl!("export-list-title");
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerExportListDialog"),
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

/// The extension of each format (without the leading dot).
pub fn extension_for(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::Csv => "csv",
        ExportFormat::Tsv => "tsv",
    }
}

/// The default file name of the save dialog. It is fixed ASCII with a date (the order is visible
/// when generations are lined up, and translating it and branching on the language is not worth
/// it — the same decision as the settings export `nextfiler-settings-YYYYMMDD.zip`).
pub fn default_file_name(format: ExportFormat, now: chrono::DateTime<chrono::Local>) -> String {
    format!(
        "filelist-{}.{}",
        now.format("%Y%m%d-%H%M%S"),
        extension_for(format)
    )
}

/// Lets the user pick the export destination with `IFileSaveDialog`. Cancel gives `None`.
///
/// The overwrite confirmation when an existing file is chosen is shown by the OS (the default
/// `FOS_OVERWRITEPROMPT` of `FileSaveDialog`). Only a path on the file system is returned
/// (`SIGDN_FILESYSPATH`) — because the export is written with the local `std::fs`.
pub fn choose_export_path(parent: HWND, format: ExportFormat) -> Option<PathBuf> {
    let (label, spec) = match format {
        ExportFormat::Csv => (crate::fl!("export-list-filter-csv"), "*.csv"),
        ExportFormat::Tsv => (crate::fl!("export-list-filter-tsv"), "*.tsv"),
    };
    choose_save_path(
        parent,
        &SaveFileSpec {
            title: &crate::fl!("export-list-save-title"),
            filter_label: &label,
            filter_spec: spec,
            extension: extension_for(format),
            default_name: &default_file_name(format, chrono::Local::now()),
        },
    )
}

/// The contents of the save dialog handed to [`choose_save_path`].
pub struct SaveFileSpec<'a> {
    pub title: &'a str,
    /// The display name of the file type (such as "CSV files").
    pub filter_label: &'a str,
    /// The pattern of the file type (`*.csv`).
    pub filter_spec: &'a str,
    /// The extension to supply when the name is typed without an extension (without the dot).
    pub extension: &'a str,
    pub default_name: &'a str,
}

/// Lets the user pick the save location with `IFileSaveDialog`. Cancel gives `None`.
///
/// Shared by the list export (#1366) and the operation log export (#1449). The overwrite
/// confirmation and the restriction to real paths are as described in the doc of
/// [`choose_export_path`].
pub fn choose_save_path(parent: HWND, spec: &SaveFileSpec<'_>) -> Option<PathBuf> {
    use crate::infrastructure::com_scope::ComScope;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FileSaveDialog, IFileSaveDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    // `SetFileTypes` / `SetTitle` / `SetFileName` only borrow the strings, so keep them alive
    // until `Show` returns.
    let label = wide(spec.filter_label);
    let pattern = wide(spec.filter_spec);
    let extension = wide(spec.extension);
    let title = wide(spec.title);
    let default_name = wide(spec.default_name);

    unsafe {
        let filters = [COMDLG_FILTERSPEC {
            pszName: PCWSTR(label.as_ptr()),
            pszSpec: PCWSTR(pattern.as_ptr()),
        }];
        let _com = ComScope::new();
        (|| -> Option<PathBuf> {
            let dialog: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            // Do not let the user choose a place without a real path (a library, a virtual
            // network folder, and so on). If it could be chosen, `SIGDN_FILESYSPATH` would fail
            // and it would silently be treated as a cancel.
            if let Ok(options) = dialog.GetOptions() {
                let _ = dialog.SetOptions(options | FOS_FORCEFILESYSTEM);
            }
            let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
            let _ = dialog.SetFileTypes(&filters);
            // Supply the extension when the name is typed without one.
            let _ = dialog.SetDefaultExtension(PCWSTR(extension.as_ptr()));
            let _ = dialog.SetFileName(PCWSTR(default_name.as_ptr()));
            dialog.Show(Some(parent)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = pwstr.to_string().ok();
            CoTaskMemFree(Some(pwstr.0 as *const _));
            path.map(PathBuf::from)
        })()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(has_dirs: bool, recursion: Recursion) -> ExportDialogRequest {
        ExportDialogRequest {
            item_count: 3,
            from_checked: false,
            has_dirs,
            recursion,
        }
    }

    /// The note appears only when "there are folders but they cannot be descended into", and its
    /// wording differs per reason. Showing it when there are no folders would mislead about the
    /// reason it cannot be chosen (there is nothing to descend into; it is not that the means is
    /// missing).
    #[test]
    fn recursion_note_only_when_dirs_exist_but_cannot_descend() {
        let unresolvable = recursion_note(&request(true, Recursion::Unresolvable));
        let search = recursion_note(&request(true, Recursion::SearchResults));
        assert!(unresolvable.is_some());
        assert!(search.is_some());
        assert_ne!(unresolvable, search, "the wording should differ per reason");
        assert!(recursion_note(&request(true, Recursion::Available)).is_none());
        assert!(recursion_note(&request(false, Recursion::Unresolvable)).is_none());
    }

    /// Recursion can be chosen only when there are folders and they can be descended into.
    #[test]
    fn recursion_is_selectable_only_when_available_with_folders() {
        assert!(can_recurse(&request(true, Recursion::Available)));
        assert!(!can_recurse(&request(false, Recursion::Available)));
        assert!(!can_recurse(&request(true, Recursion::Unresolvable)));
        assert!(!can_recurse(&request(true, Recursion::SearchResults)));
    }

    /// The ids of the column check boxes do not overlap each other or collide with the ids of the
    /// other parts.
    #[test]
    fn control_ids_are_unique() {
        let ids = all_control_ids();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "duplicate ids: {ids:?}");
    }

    /// The default file name ends with the extension of the format (it matches the filter of the
    /// save dialog).
    #[test]
    fn default_file_name_uses_format_extension() {
        use chrono::TimeZone;
        let now = chrono::Local
            .with_ymd_and_hms(2026, 9, 25, 13, 4, 5)
            .single()
            .expect("an unambiguous local time");
        assert_eq!(
            default_file_name(ExportFormat::Csv, now),
            "filelist-20260925-130405.csv"
        );
        assert_eq!(
            default_file_name(ExportFormat::Tsv, now),
            "filelist-20260925-130405.tsv"
        );
    }
}
