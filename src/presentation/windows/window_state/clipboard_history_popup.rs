//! The clipboard history list popup (#1433).
//!
//! Opened from the command `clipboard-paste-history` (the Edit menu, the margin menu, the command
//! palette), it lines up the
//! [`ClipboardHistory`](crate::presentation::itemviews::clipboard::history::ClipboardHistory)
//! newest first. Choosing one puts that generation back on the clipboard and pastes it into the
//! active pane's current folder ([`FileOperationController::paste_from_history`]).
//!
//! The rows are numbered from the top, starting at 0 ([`numbered_label`] attaches a digit key
//! accelerator only to the first 9). If the history is empty, a disabled item says "No clipboard
//! history" — the command is grayed out when the history is empty, but the `[keybindings]` keys do
//! not pass through that judgment.
//!
//! # Division of the borrow into sections, and the check (#1725)
//!
//! It is opened the same way as [`history_popup`](super::history_popup), and
//! [`popup_host::with_state`] divides the borrow across the menu's modal loop into 3 sections. The
//! history may move while the menu is open (the paste of a cut completes and the generation is
//! consumed; an entry put in from another entrance pushes out an old generation), so each row
//! carries the **generation's id** ([`HistoryEntry::id`]), which is looked up again by id after
//! closing. If it is not found, nothing is done — giving up is more correct than pasting a
//! generation different from the row that was shown.
//!
//! [`HistoryEntry::id`]: crate::presentation::itemviews::clipboard::history::HistoryEntry::id
//! [`numbered_label`]: crate::presentation::components::menu_builder::numbered_label

use super::popup_host::{self, PopupRequest};
use super::{FileOperationController, WindowState};
use crate::presentation::itemviews::clipboard::history::{HistoryEntry, time_label};
use windows::Win32::Foundation::HWND;

/// The ids of the generations lined up at the time of opening (in display order. The menu's command
/// value is index + 1).
struct Shown {
    ids: Vec<u64>,
}

/// Opens the clipboard history list popup (#1433).
///
/// # Safety
///
/// Call it from the UI thread. `window` must be the main window.
pub unsafe fn open(window: HWND) {
    unsafe {
        popup_host::with_state(
            window,
            |state| build(state, window),
            |state, cmd, shown| {
                if cmd > 0
                    && let Some(&id) = shown.ids.get(cmd - 1)
                {
                    FileOperationController::paste_from_history(state, window, id);
                }
                || {}
            },
        );
    }
}

/// The wording of a row (time, name, kind).
fn row_text(entry: &HistoryEntry, now: &chrono::DateTime<chrono::Local>) -> String {
    let (name, others) = entry.payload.display_names();
    let items = crate::fl!("clipboard-history-items", name = name, others = others);
    let kind = if entry.payload.is_cut() {
        crate::fl!("clipboard-history-kind-cut")
    } else {
        crate::fl!("clipboard-history-kind-copy")
    };
    crate::fl!(
        "clipboard-history-row",
        time = time_label(&entry.at, now),
        items = items,
        kind = kind
    )
}

/// Builds the menu (section 1; #1725).
fn build(state: &mut WindowState, window: HWND) -> Option<PopupRequest<Shown>> {
    use crate::presentation::components::menu_builder::{
        MenuBuilder, MenuIconStyle, numbered_label,
    };
    use crate::presentation::components::popup_menu::MenuPopupStyle;
    use crate::presentation::glyph_icon::glyph;

    let anchor = popup_host::active_list_anchor(state, window);
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    // If the number of generations was reduced in the settings, trim here (the recording side does
    // not trim until the next time something is put in).
    let limit = super::file_operation_controller::clipboard_history_size(state);
    state.ui.clipboard.history_mut().truncate(limit);
    let entries = state.ui.clipboard.history().entries();
    if entries.is_empty() {
        builder = builder.add_disabled_item(0, &crate::fl!("clipboard-history-empty"));
    }
    let now = chrono::Local::now();
    for (i, entry) in entries.iter().enumerate() {
        let glyph = if entry.payload.is_cut() {
            glyph::CUT
        } else {
            glyph::COPY
        };
        builder = builder.add_icon_item(i + 1, &numbered_label(i, &row_text(entry, &now)), glyph);
    }
    let shown = Shown {
        ids: entries.iter().map(|e| e.id).collect(),
    };

    Some(PopupRequest::new(builder, window, anchor).with_data(shown))
}
