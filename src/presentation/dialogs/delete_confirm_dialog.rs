use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyImage, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GetDlgItem, HICON, IDI_WARNING,
    IMAGE_ICON, LB_ADDSTRING, LR_COPYDELETEORG, LR_SHARED, LoadImageW, MoveWindow, SM_CXICON,
    STM_SETICON, SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

const ID_LABEL: i32 = 101;
const ID_LISTBOX: i32 = 102;

// List box height (at 96 DPI)
const LISTBOX_HEIGHT: i32 = 148;

// Top margin inside the button area (at 96 DPI)
const BUTTON_TOP_MARGIN: i32 = 12;

// Icon placement constants (at 96 DPI; they match the fixed position in create_icon_control)
const ICON_X: i32 = 12;
const ICON_Y: i32 = 12;
const ICON_LABEL_GAP: i32 = 16; // Gap from the right edge of the icon to the left edge of the label
const LABEL_HEIGHT: i32 = 24;
const LABEL_RIGHT_MARGIN: i32 = 12;

// Margin constants (at 96 DPI; the margin below the icon equals ICON_Y, the margin above it)
const ICON_LISTBOX_MARGIN: i32 = ICON_Y; // Bottom edge of the icon to top edge of the list box
const ICON_BUTTON_MARGIN: i32 = ICON_Y; // Icon bottom to button area top (single item)
const LISTBOX_BUTTON_MARGIN: i32 = 12; // List box bottom to button area top (at 96 DPI)

// Margin below the buttons (at 96 DPI)
const BUTTON_BOTTOM_MARGIN: i32 = 12;

fn calc_label_x(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(ICON_X) + icon_size + scale(ICON_LABEL_GAP)
}

/// Height of the label (at 96 DPI). Permanent deletion (#862) adds the "This cannot be undone."
/// warning, so the sentence is too long for one line and two lines are reserved (a STATIC wraps
/// by default). The heading (`summary`) of a conditional deletion (#2240) packs the count, the
/// condition and a note into one sentence, so it is longer still and four lines are reserved.
///
/// With a file name in it the plain sentence wraps as well, and the permanent one takes four lines
/// in de (#2988), so these are the rows for a name of about 30 characters, pinned by
/// `delete_confirm_text_fits_every_catalog`. A longer name can still lose the end of the sentence.
fn label_height(permanent: bool, has_summary: bool) -> i32 {
    if has_summary || permanent {
        LABEL_HEIGHT * 4
    } else {
        LABEL_HEIGHT * 3
    }
}

/// Whether the label takes the taller form of [`label_height`], which moves what is below it.
fn is_tall_label(permanent: bool, has_summary: bool) -> bool {
    permanent || has_summary
}

/// Top edge of the label. A label no taller than the icon is vertically centered on it.
///
/// With a heading (`summary`, #2240), or whenever the label is taller than the icon (#2988), it is
/// **aligned to the top edge of the icon**. With center alignment the top edge would go negative
/// and the first line (the count) would be cut off, while the bottom edge would run into the list
/// box.
fn calc_label_y(
    icon_size: i32,
    permanent: bool,
    has_summary: bool,
    scale: &impl Fn(i32) -> i32,
) -> i32 {
    let height = scale(label_height(permanent, has_summary));
    if has_summary || height > icon_size {
        return scale(ICON_Y);
    }
    scale(ICON_Y) + icon_size / 2 - height / 2
}

fn calc_label_width(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(DIALOG_WIDTH) - calc_label_x(icon_size, scale) - scale(LABEL_RIGHT_MARGIN)
}

/// The lower of the icon's bottom edge and the label's bottom edge.
fn calc_content_bottom(icon_size: i32, tall_label: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    let icon_bottom = scale(ICON_Y) + icon_size;
    let label_bottom =
        calc_label_y(icon_size, tall_label, false, scale) + scale(label_height(tall_label, false));
    icon_bottom.max(label_bottom)
}

/// Top edge of the list box. It goes below the lower of the icon's bottom edge and the label's
/// bottom edge.
fn calc_listbox_y(icon_size: i32, tall_label: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    calc_content_bottom(icon_size, tall_label, scale) + scale(ICON_LISTBOX_MARGIN)
}

/// Whether to show the list box. By default it is shown only for multiple items, but when the
/// heading of a conditional deletion (#2240) is attached (`summary` is `Some`) it is shown even
/// for one item — it lists the relative notation (`rel_dir\name`) so that it does not disagree
/// with the count in the heading.
fn show_listbox(item_count: usize, has_summary: bool) -> bool {
    has_summary || item_count > 1
}

fn calc_button_area_top(
    icon_size: i32,
    multi: bool,
    tall_label: bool,
    scale: &impl Fn(i32) -> i32,
) -> i32 {
    if multi {
        calc_listbox_y(icon_size, tall_label, scale)
            + scale(LISTBOX_HEIGHT)
            + scale(LISTBOX_BUTTON_MARGIN)
    } else {
        calc_content_bottom(icon_size, tall_label, scale) + scale(ICON_BUTTON_MARGIN)
    }
}

fn calc_dialog_height(
    icon_size: i32,
    multi: bool,
    tall_label: bool,
    scale: &impl Fn(i32) -> i32,
) -> i32 {
    calc_button_area_top(icon_size, multi, tall_label, scale)
        + scale(BUTTON_TOP_MARGIN)
        + scale(BUTTON_HEIGHT)
        + scale(BUTTON_BOTTOM_MARGIN)
}

use crate::presentation::dialogs::control_builder::{ControlBuilder, NoTabStop};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, scale_to_dpi,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::DIALOG_WIDTH;
use std::cell::RefCell;
use std::rc::Rc;

pub struct DeleteConfirmDialog {
    parent: HWND,
}

struct DialogState {
    result: bool,
    items: Vec<String>,
    /// Whether this is a permanent deletion that bypasses the Recycle Bin (#862). It switches the
    /// warning text and the label height.
    permanent: bool,
    /// Heading of a conditional deletion (#2240). When `Some`, it is shown instead of the default
    /// heading.
    summary: Option<String>,
    h_font: HFONT,
    owned_font: Option<HFONT>, // Font created on a DPI change (released in on_destroy)
    icon_size: i32,
    icon_hwnd: HWND,
    dpi: u32,
}

impl DialogState {
    unsafe fn create_controls(
        window: HWND,
        items: &[String],
        permanent: bool,
        summary: Option<&str>,
        h_font: HFONT,
        dpi: u32,
    ) -> anyhow::Result<(i32, HWND)> {
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let has_summary = summary.is_some();

        // Warning icon (its size is based on GetSystemMetricsForDpi(SM_CXICON, dpi))
        let (icon_ctrl, icon_size) = DialogHelper::create_icon_control(window, IDI_WARNING, dpi)?;

        // Label (vertically centered on the icon). A `summary` takes precedence over the default
        // heading (conditional deletion, #2240).
        let label_text = match (summary, permanent, items.len() == 1) {
            (Some(summary), _, _) => summary.to_string(),
            (None, false, true) => {
                crate::fl!("confirmation-delete-single", name = items[0].as_str())
            }
            (None, false, false) => {
                crate::fl!("confirmation-delete-multiple", count = items.len())
            }
            (None, true, true) => crate::fl!(
                "confirmation-delete-permanent-single",
                name = items[0].as_str()
            ),
            (None, true, false) => crate::fl!(
                "confirmation-delete-permanent-multiple",
                count = items.len()
            ),
        };
        // The heading (conditional deletion, #2240) is a **read-only multi-line EDIT**. The name
        // and the condition expression of a saved filter have no length limit, and in a
        // fixed-height STATIC the latter part would be silently cut off, so the whole condition
        // could not be read (PR#2242 review P2). With an EDIT the overflow can be read by scrolling
        // and can also be selected and copied. The count is at the start of the sentence, so it is
        // always visible without scrolling.
        let label = ControlBuilder::new(window, dpi).text(&label_text);
        let label = if has_summary {
            label
                .class(w!("EDIT"))
                .style(
                    WS_CHILD
                        | WS_VISIBLE
                        | WS_VSCROLL
                        | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
                )
                .no_tab_stop(NoTabStop::ReadOnlyText)
        } else {
            label
        };
        label
            .rect_raw(
                calc_label_x(icon_size, &scale),
                calc_label_y(icon_size, permanent, has_summary, &scale),
                calc_label_width(icon_size, &scale),
                scale(label_height(permanent, has_summary)),
            )
            .id(ID_LABEL)
            .build()?;

        // List box (shown only when [`show_listbox`] is true: otherwise WS_VISIBLE is not set /
        // LBS_NOSEL=0x4000)
        let listbox_style = if show_listbox(items.len(), has_summary) {
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(0x4000)
        } else {
            WS_CHILD | WS_VSCROLL | WINDOW_STYLE(0x4000)
        };
        let listbox = ControlBuilder::new(window, dpi)
            .class(w!("LISTBOX"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .no_tab_stop(NoTabStop::ReadOnlyList)
            .style(listbox_style)
            .rect_raw(
                scale(20),
                calc_listbox_y(icon_size, is_tall_label(permanent, has_summary), &scale),
                scale(360),
                scale(LISTBOX_HEIGHT),
            )
            .id(ID_LISTBOX)
            .build()?;

        // Add the items to the list box. Only a conditional deletion (with a heading) turns the
        // tail into "…and N more" once [`LISTBOX_ITEM_CAP`] is exceeded — an ordinary deletion is
        // exactly the number of items the user selected, so the way they are listed does not
        // change.
        let rows = if has_summary {
            capped_items(items, LISTBOX_ITEM_CAP)
        } else {
            items.to_vec()
        };
        for item in &rows {
            let wide: Vec<u16> = item.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    listbox,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }

        // Apply font to controls
        DialogHelper::apply_font_to_controls(window, &[ID_LABEL, ID_LISTBOX], h_font);

        // Reposition the list box after the font is applied.
        // A LISTBOX with LBS_NOSEL automatically rounds its height to an integer multiple of the
        // item height after the font change, so call MoveWindow again after WM_SETFONT to make
        // sure the correct item height is used.
        unsafe {
            let _ = MoveWindow(
                listbox,
                scale(20),
                calc_listbox_y(icon_size, is_tall_label(permanent, has_summary), &scale),
                scale(360),
                scale(LISTBOX_HEIGHT),
                false,
            );
        }

        // OK / Cancel buttons (right-aligned)
        let button_area_top = calc_button_area_top(
            icon_size,
            show_listbox(items.len(), has_summary),
            is_tall_label(permanent, has_summary),
            &scale,
        );
        let x_positions = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, dpi);
        let button_y = button_area_top + scale(BUTTON_TOP_MARGIN);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_positions[0],
            button_y,
            x_positions[1],
            button_y,
            h_font,
            dpi,
        )?;

        Ok((icon_size, icon_ctrl))
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (items, h_font, dpi) = (self.items.clone(), self.h_font, self.dpi);
        let summary = self.summary.clone();
        match unsafe {
            Self::create_controls(
                window,
                &items,
                self.permanent,
                summary.as_deref(),
                h_font,
                dpi,
            )
        } {
            Ok((icon_size, icon_hwnd)) => {
                self.icon_size = icon_size;
                self.icon_hwnd = icon_hwnd;
                LRESULT(0)
            }
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                LRESULT(-1)
            }
        }
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let scale = |v: i32| scale_to_dpi(v, new_dpi);
        let new_icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, new_dpi) };
        self.icon_size = new_icon_size;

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

            // Recreate the font at the new DPI size and apply it to all controls first.
            // A LISTBOX with LBS_NOSEL automatically rounds its height to an integer multiple of
            // the item height in effect at the time of MoveWindow. Applying the font before
            // MoveWindow makes the item height for the correct new_dpi be used.
            if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
                // Release the font created by the previous DPI change
                if let Some(old) = self.owned_font.take() {
                    let _ = windows::Win32::Graphics::Gdi::DeleteObject(old.into());
                }
                self.owned_font = Some(new_font);
                self.h_font = new_font;
                DialogHelper::apply_font_to_controls(
                    window,
                    &[ID_LABEL, ID_LISTBOX, const_id::ID_OK, const_id::ID_CANCEL],
                    new_font,
                );
            }

            // Load the icon at the new DPI size and swap it in
            if let Ok(shared) = LoadImageW(None, IDI_WARNING, IMAGE_ICON, 0, 0, LR_SHARED)
                && let Ok(resized) = CopyImage(
                    shared,
                    IMAGE_ICON,
                    new_icon_size,
                    new_icon_size,
                    LR_COPYDELETEORG,
                )
            {
                SendMessageW(
                    self.icon_hwnd,
                    STM_SETICON,
                    Some(WPARAM(HICON(resized.0).0 as usize)),
                    None,
                );
            }
            // Reposition the icon control
            let _ = MoveWindow(
                self.icon_hwnd,
                scale(ICON_X),
                scale(ICON_Y),
                new_icon_size,
                new_icon_size,
                true,
            );

            // Reposition the label
            if let Ok(label) = GetDlgItem(Some(window), ID_LABEL) {
                let _ = MoveWindow(
                    label,
                    calc_label_x(new_icon_size, &scale),
                    calc_label_y(
                        new_icon_size,
                        self.permanent,
                        self.summary.is_some(),
                        &scale,
                    ),
                    calc_label_width(new_icon_size, &scale),
                    scale(label_height(self.permanent, self.summary.is_some())),
                    true,
                );
            }

            // Reposition the list box (the font is already applied, so the automatic rounding uses
            // the correct item height for new_dpi)
            if let Ok(listbox) = GetDlgItem(Some(window), ID_LISTBOX) {
                let _ = MoveWindow(
                    listbox,
                    scale(20),
                    calc_listbox_y(
                        new_icon_size,
                        is_tall_label(self.permanent, self.summary.is_some()),
                        &scale,
                    ),
                    scale(360),
                    scale(LISTBOX_HEIGHT),
                    true,
                );
            }

            // Reposition the OK / Cancel buttons
            let multi = show_listbox(self.items.len(), self.summary.is_some());
            let button_area_top = calc_button_area_top(
                new_icon_size,
                multi,
                is_tall_label(self.permanent, self.summary.is_some()),
                &scale,
            );
            let x_positions =
                DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, new_dpi);
            let button_y = button_area_top + scale(BUTTON_TOP_MARGIN);
            let btn_w = scale(BUTTON_WIDTH);
            let btn_h = scale(BUTTON_HEIGHT);
            if let Ok(ok_btn) = GetDlgItem(Some(window), const_id::ID_OK) {
                let _ = MoveWindow(ok_btn, x_positions[0], button_y, btn_w, btn_h, true);
            }
            if let Ok(cancel_btn) = GetDlgItem(Some(window), const_id::ID_CANCEL) {
                let _ = MoveWindow(cancel_btn, x_positions[1], button_y, btn_w, btn_h, true);
            }

            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    /// Only OK / Cancel (including `IDCANCEL` from Esc) close the dialog.
    ///
    /// It used to close on any `WM_COMMAND` without looking at the id. While there was only a
    /// STATIC heading and a list without `LBS_NOTIFY`, no notification was sent and the problem
    /// stayed hidden, but the heading of a conditional deletion (#2240) is a scrollable EDIT, and
    /// every notification from scrolling (`EN_VSCROLL`) or clicking (`EN_SETFOCUS`) **closed the
    /// dialog as if canceled** (reproduced on a real machine). Trying to read a long condition
    /// made the confirmation disappear.
    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        if !is_closing_command(id) {
            return LRESULT(0);
        }
        if id == const_id::ID_OK {
            self.result = true;
        }
        DialogHelper::restore_parent_and_close(window);
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        let scale = |v: i32| scale_to_dpi(v, self.dpi);
        Some(calc_button_area_top(
            self.icon_size,
            show_listbox(self.items.len(), self.summary.is_some()),
            is_tall_label(self.permanent, self.summary.is_some()),
            &scale,
        ))
    }
}

/// Whether the dialog closes for this `WM_COMMAND` id (only OK / Cancel).
fn is_closing_command(id: i32) -> bool {
    use crate::presentation::constants::id as const_id;
    id == const_id::ID_OK || id == const_id::ID_CANCEL
}

/// The display names the dialog holds (#1987). Bidirectional control characters are expanded to
/// the `<U+202E>` spelling.
///
/// [`DialogState::items`] is the material for **both** the `{$name}` of the heading and the list
/// box of the list, so it is passed through once before being held. This is **the last screen
/// for confirming what will be deleted**, and it must not let the user press "OK" while
/// `photo\u{202E}gnp.exe` looks like `photoexe.png`.
///
/// The deletion itself uses the real path the caller holds, not this string.
fn display_items(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|name| crate::domain::suspicious_name::display_safe(name).into_owned())
        .collect()
}

/// Limits the rows listed in the list box to `cap` (conditional deletion, #2240).
///
/// A conditional deletion can cover every file under a folder, so without a cap on the count tens
/// of thousands of rows would be piled into the list box. The excess is replaced by a last row
/// "…and N more" that conveys only the count — the names of the excess items are no help for the
/// confirmation.
fn capped_items(items: &[String], cap: usize) -> Vec<String> {
    if items.len() <= cap {
        return items.to_vec();
    }
    let mut shown: Vec<String> = items[..cap].to_vec();
    let remaining = items.len() - cap;
    shown.push(crate::fl!("confirmation-delete-more", count = remaining));
    shown
}

/// Maximum number of rows listed in the list box.
const LISTBOX_ITEM_CAP: usize = 500;

impl DeleteConfirmDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(
        &self,
        items: &[String],
        h_font: HFONT,
        permanent: bool,
        summary: Option<&str>,
    ) -> bool {
        let class_name = w!("NextFilerDeleteConfirmDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) };
        let dialog_height = calc_dialog_height(
            icon_size,
            show_listbox(items.len(), summary.is_some()),
            is_tall_label(permanent, summary.is_some()),
            &scale,
        );

        let state = Rc::new(RefCell::new(DialogState {
            result: false,
            items: display_items(items),
            permanent,
            summary: summary.map(str::to_string),
            h_font,
            owned_font: None,
            icon_size: 0,               // Updated in on_create
            icon_hwnd: HWND::default(), // Updated in on_create
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let title = if permanent {
            crate::fl!("confirmation-title-delete-permanent")
        } else {
            crate::fl!("confirmation-title")
        };
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: scale(DIALOG_WIDTH),
                height: dialog_height,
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

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DIALOG_WIDTH, ICON_LABEL_GAP, ICON_X, ID_LABEL, ID_LISTBOX, LABEL_RIGHT_MARGIN,
        LISTBOX_ITEM_CAP, calc_button_area_top, calc_label_y, calc_listbox_y, capped_items,
        display_items, is_closing_command, is_tall_label, label_height,
    };

    /// The sentence of every plain and permanent deletion fits the label, in every catalog
    /// (#2988). The label is three lines high; the width is what is left of the dialog beside the
    /// icon (32 px at 96 DPI). The "...and N more" row is measured on one line of the list box
    /// (360 px).
    ///
    /// Two limits of the helper: a placeable spelled `{$name}` (no spaces) is measured as the
    /// literal, not as a name of 40 characters, and the multi-line (select) values of
    /// `confirmation-delete-multiple` / `confirmation-delete-permanent-multiple` in de cannot be
    /// read by `ftl_message`, so those two keys are left out.
    #[test]
    fn delete_confirm_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::assert_label_with_samples_fits_in_every_catalog;

        let label_w = DIALOG_WIDTH - ICON_X - 32 - ICON_LABEL_GAP - LABEL_RIGHT_MARGIN;
        for (key, permanent) in [
            ("confirmation-delete-single", false),
            ("confirmation-delete-permanent-single", true),
        ] {
            assert_label_with_samples_fits_in_every_catalog(
                key,
                &[("name", "a-file-of-thirty-characters.txt")],
                label_w,
                label_height(permanent, false),
            );
        }
        assert_label_with_samples_fits_in_every_catalog("confirmation-delete-more", &[], 360, 24);
    }

    /// The tallest variant (a heading with a list box) still fits the work area of a small screen
    /// (about 545 logical px of client height at 1366x768 and 125%), so the buttons are not cut
    /// off (#2988: the label got taller).
    #[test]
    fn delete_confirm_fits_small_work_area() {
        use super::calc_dialog_height;
        let identity = |v: i32| v;
        for tall_label in [false, true] {
            let height = calc_dialog_height(32, true, tall_label, &identity);
            assert!(height <= 545, "tall_label={tall_label}: {height} px tall");
        }
    }

    /// The label of a single-item deletion stays inside the dialog and above the button area, at
    /// each DPI with the icon size of each (#2988).
    #[test]
    fn the_label_of_one_item_stays_above_the_buttons() {
        for (dpi, icon_size) in [(96, 32), (120, 40), (144, 48), (192, 64)] {
            let scale = |v: i32| scale_to_dpi(v, dpi);
            for permanent in [false, true] {
                let top = calc_label_y(icon_size, permanent, false, &scale);
                let bottom = top + scale(label_height(permanent, false));
                assert!(top >= 0, "dpi={dpi}: top edge {top}");
                assert!(
                    bottom <= calc_button_area_top(icon_size, false, permanent, &scale),
                    "dpi={dpi}: the label runs into the button area"
                );
            }
        }
    }

    /// #2240: Only OK / Cancel close the dialog. The notifications sent by the heading's EDIT
    /// (`EN_VSCROLL` / `EN_SETFOCUS`, whose id is the heading itself) must not close it.
    ///
    /// Fails when: any `WM_COMMAND` closes the dialog without looking at the id (scrolling makes
    /// the confirmation disappear).
    #[test]
    fn only_ok_and_cancel_close_the_dialog() {
        use crate::presentation::constants::id as const_id;
        assert!(is_closing_command(const_id::ID_OK));
        assert!(is_closing_command(const_id::ID_CANCEL));
        assert!(!is_closing_command(ID_LABEL));
        assert!(!is_closing_command(ID_LISTBOX));
    }
    use crate::presentation::dialogs::dialog_helper::scale_to_dpi;

    /// #2240: The label does not stick out above the client area and does not run into the list
    /// box.
    ///
    /// The heading of a conditional deletion is taller than the icon, so with center alignment
    /// the top edge would go negative and the first line (the count) would be cut off, while the
    /// bottom edge would overlap the list box (self-review high). It pins the combinations of
    /// heading present or absent and permanent deletion at 96 / 144 / 192 DPI with the icon size
    /// of each.
    #[test]
    fn the_label_stays_inside_and_above_the_list() {
        for (dpi, icon_size) in [(96, 32), (144, 48), (192, 64)] {
            let scale = |v: i32| scale_to_dpi(v, dpi);
            for (permanent, has_summary) in [(false, false), (true, false), (false, true)] {
                let top = calc_label_y(icon_size, permanent, has_summary, &scale);
                let bottom = top + scale(label_height(permanent, has_summary));
                assert!(
                    top >= 0,
                    "dpi={dpi} permanent={permanent} summary={has_summary}: top edge {top}"
                );
                assert!(
                    bottom
                        <= calc_listbox_y(icon_size, is_tall_label(permanent, has_summary), &scale),
                    "dpi={dpi} permanent={permanent} summary={has_summary}: bottom {bottom} overlaps the list"
                );
            }
        }
    }

    /// #1987: Expands bidirectional control characters on the screen that confirms what will be
    /// deleted.
    ///
    /// [`DialogState::items`] is the material for **both** the `{$name}` of the heading for one
    /// item and the list box for multiple items. It is passed through once before being held, so
    /// both routes show the same spelling.
    #[test]
    fn the_names_shown_before_deleting_open_bidi_controls() {
        let shown = display_items(&["photo\u{202E}gnp.exe".to_string(), "notes.txt".to_string()]);
        assert_eq!(shown, vec!["photo<U+202E>gnp.exe", "notes.txt"]);
    }

    /// At or below the cap, no item is dropped (#2240).
    #[test]
    fn capped_items_leaves_short_lists_untouched() {
        let items: Vec<String> = (0..10).map(|i| format!("f{i}")).collect();
        assert_eq!(capped_items(&items, 500), items);
    }

    /// Above the cap, the list is fitted into 500 rows plus one "…and N more" row (#2240).
    ///
    /// Fails when: the row count is not 501, or the names of the excess items remain as they are.
    #[test]
    fn capped_items_caps_long_lists_with_a_summary_row() {
        let items: Vec<String> = (0..(LISTBOX_ITEM_CAP + 37))
            .map(|i| format!("f{i}"))
            .collect();
        let shown = capped_items(&items, LISTBOX_ITEM_CAP);
        assert_eq!(
            shown.len(),
            LISTBOX_ITEM_CAP + 1,
            "expected 500 rows plus 1 guide row"
        );
        assert_eq!(&shown[..LISTBOX_ITEM_CAP], &items[..LISTBOX_ITEM_CAP]);
        assert!(
            !shown[LISTBOX_ITEM_CAP].is_empty(),
            "the last row should be the \"…and N more\" guide row"
        );
    }
}
