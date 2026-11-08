use std::cell::{Cell, RefCell};
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{EDITBALLOONTIP, EM_SHOWBALLOONTIP, TTI_WARNING};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, GetDlgItem, LB_ADDSTRING, LB_DELETESTRING, LB_GETCURSEL, LB_INSERTSTRING,
    LB_RESETCONTENT, LB_SETCURSEL, LBN_SELCHANGE, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetWindowPos, SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::HSTRING;

use crate::application::registered_folder_manager::{
    AliasRejection, BookmarkEdit, RegisteredFolderManager,
};
use crate::domain::config::{AppConfig as Config, RegisteredFolder};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::settings_dialog::category::executable_prefix::read_edit;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_BM_LISTBOX: i32 = 700;
pub const ID_BM_BTN_ADD: i32 = 701;
pub const ID_BM_BTN_DELETE: i32 = 702;
pub const ID_BM_BTN_UP: i32 = 703;
pub const ID_BM_BTN_DOWN: i32 = 704;
pub const ID_BM_CASCADE: i32 = 705;
pub const ID_BM_ALIAS_LABEL: i32 = 706;
pub const ID_BM_ALIAS_EDIT: i32 = 707;

/// Notification codes of EDIT (winuser.h; the `windows` crate does not expose them).
const EN_CHANGE: u32 = 0x0300;
const EN_KILLFOCUS: u32 = 0x0200;

// The `windows` crate does not expose the button style and message constants, so they are
// defined here as in the other panels (the values are from winuser.h).
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BN_CLICKED: u32 = 0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The tail of the display label that tells, in the list, the folders that are expanded as a
/// cascading menu (#1359).
const CASCADE_MARK: &str = " ▸";

const BM_LISTBOX_X: i32 = CONTENT_X;
const BM_LISTBOX_Y: i32 = 12;
// `layout::CONTENT_W` (568)
const BM_LISTBOX_W: i32 = CONTENT_W;
const BM_LISTBOX_H: i32 = 250;
const BM_BTN_Y: i32 = BM_LISTBOX_Y + BM_LISTBOX_H + 12; // 274
const BM_BTN_H: i32 = 30;
const BM_BTN_ADD_X: i32 = CONTENT_X;
const BM_BTN_ADD_W: i32 = 96;
const BM_BTN_DELETE_X: i32 = BM_BTN_ADD_X + BM_BTN_ADD_W + 8; // 120
const BM_BTN_DELETE_W: i32 = 96;
const BM_BTN_UP_X: i32 = BM_BTN_DELETE_X + BM_BTN_DELETE_W + 8; // 224
const BM_BTN_UP_W: i32 = 40;
const BM_BTN_DOWN_X: i32 = BM_BTN_UP_X + BM_BTN_UP_W + 8; // 272
const BM_BTN_DOWN_W: i32 = 40;
const BM_CASCADE_Y: i32 = BM_BTN_Y + BM_BTN_H + 10;
const BM_CASCADE_W: i32 = 320;
const BM_CASCADE_H: i32 = 24;
const BM_ALIAS_Y: i32 = BM_CASCADE_Y + BM_CASCADE_H + 8;
const BM_ALIAS_H: i32 = 24;
const BM_ALIAS_LABEL_W: i32 = 96;
const BM_ALIAS_EDIT_X: i32 = BM_BTN_ADD_X + BM_ALIAS_LABEL_W + 8;
const BM_ALIAS_EDIT_W: i32 = 200;

const ALL_IDS: [i32; 8] = [
    ID_BM_LISTBOX,
    ID_BM_BTN_ADD,
    ID_BM_BTN_DELETE,
    ID_BM_BTN_UP,
    ID_BM_BTN_DOWN,
    ID_BM_CASCADE,
    ID_BM_ALIAS_LABEL,
    ID_BM_ALIAS_EDIT,
];

/// The panel of the Bookmarks category.
///
/// Unlike the other panels, the source that holds the values is a `RegisteredFolderManager`, not
/// `config`. The panel edits a private **draft** copy of the shared manager and records each
/// accepted change as a [`BookmarkEdit`], so Cancel leaves the shared list untouched (#3002).
///
/// On OK the recorded edits are applied to the shared manager's **current** list - not by
/// replacing it with the draft, which would undo a bookmark registered from another window while
/// the dialog was open (the same reason as #2947). `write_to_config` writes the previewed result
/// into the config, and only after the save succeeded does `after_save` apply the same edits.
pub struct BookmarkPanel {
    container: HWND,
    listbox: HWND,
    cascade_check: HWND,
    alias_edit: HWND,
    /// Which row the alias field is currently mirroring (#1461). The target of the reflection is
    /// **this row**, not the list's current selection — so that it does not depend on which
    /// arrives first when another row is clicked, the edit's focus loss or the list's selection
    /// change.
    alias_row: Cell<Option<usize>>,
    /// Whether the alias field is being rewritten by the program. Validation is not done on that
    /// `EN_CHANGE`. At present the synchronous `EN_CHANGE` is dropped by the `try_borrow_mut` in
    /// `dialogs/handler.rs` and does not reach the panel, but this keeps, regardless of that
    /// route, the rule that "a write-back is not regarded as a keystroke".
    writing_alias: Cell<bool>,
    /// The private copy every handler edits and the list shows. The shared manager is never
    /// touched by an edit.
    draft: RegisteredFolderManager,
    /// The edits accepted since the open (or since the last successful save), in order. Each one
    /// names its row by path, so it can be applied to a list that changed elsewhere meanwhile.
    edits: RefCell<Vec<BookmarkEdit>>,
    /// The main window's manager. Read in `write_to_config`, written only in `after_save`.
    shared: Arc<RegisteredFolderManager>,
}

/// Creates the controls of the Bookmarks panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    shared: Arc<RegisteredFolderManager>,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let draft = RegisteredFolderManager::new();
    draft.load_state(&shared.get());

    let listbox = ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("LISTBOX"))
        .ex_style(windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(
            WS_EX_CLIENTEDGE.0,
        ))
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
        .rect(BM_LISTBOX_X, BM_LISTBOX_Y, BM_LISTBOX_W, BM_LISTBOX_H)
        .id(ID_BM_LISTBOX)
        .build()?;

    populate(listbox, &draft);

    ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("settings-bookmarks-btn-add"))
        .rect(BM_BTN_ADD_X, BM_BTN_Y, BM_BTN_ADD_W, BM_BTN_H)
        .id(ID_BM_BTN_ADD)
        .build()?;
    // From here on, the second and later in the same band. This keeps the Win32 convention that
    // lets the arrow keys move to the neighboring button (#1697).
    ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("dialog-registered-folders-btn-delete"))
        .group_member(GroupMember::Button)
        .rect(BM_BTN_DELETE_X, BM_BTN_Y, BM_BTN_DELETE_W, BM_BTN_H)
        .id(ID_BM_BTN_DELETE)
        .build()?;
    ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("dialog-registered-folders-btn-up"))
        .group_member(GroupMember::Button)
        .rect(BM_BTN_UP_X, BM_BTN_Y, BM_BTN_UP_W, BM_BTN_H)
        .id(ID_BM_BTN_UP)
        .build()?;
    ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("dialog-registered-folders-btn-down"))
        .group_member(GroupMember::Button)
        .rect(BM_BTN_DOWN_X, BM_BTN_Y, BM_BTN_DOWN_W, BM_BTN_H)
        .id(ID_BM_BTN_DOWN)
        .build()?;
    let cascade_check = ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("BUTTON"))
        .text(&crate::fl!("settings-bookmarks-cascade"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(BM_BTN_ADD_X, BM_CASCADE_Y, BM_CASCADE_W, BM_CASCADE_H)
        .id(ID_BM_CASCADE)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-bookmarks-alias"))
        .rect(BM_BTN_ADD_X, BM_ALIAS_Y + 4, BM_ALIAS_LABEL_W, BM_ALIAS_H)
        .id(ID_BM_ALIAS_LABEL)
        .build()?;
    let alias_edit = ControlBuilder::new(parent, dpi)
        .class(windows::core::w!("EDIT"))
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(BM_ALIAS_EDIT_X, BM_ALIAS_Y, BM_ALIAS_EDIT_W, BM_ALIAS_H)
        .id(ID_BM_ALIAS_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    let panel = BookmarkPanel {
        container: parent,
        listbox,
        cascade_check,
        alias_edit,
        alias_row: Cell::new(None),
        writing_alias: Cell::new(false),
        draft,
        edits: RefCell::new(Vec::new()),
        shared,
    };
    panel.sync_selection();
    Ok(Box::new(panel))
}

impl BookmarkPanel {
    /// Aligns the check box and the alias field with the selected row. After a selection, add,
    /// delete or move up / down, always funnel the call through here (#1359 / #1461).
    fn sync_selection(&self) {
        sync_cascade_check(self.listbox, self.cascade_check, &self.draft);
        let row = selected_index(self.listbox).filter(|&i| i < self.draft.get().len());
        self.alias_row.set(row);
        self.show_stored_alias();
        unsafe {
            let _ = EnableWindow(self.alias_edit, row.is_some());
            if let Ok(label) = GetDlgItem(Some(self.container), ID_BM_ALIAS_LABEL) {
                let _ = EnableWindow(label, row.is_some());
            }
        }
    }

    /// Writes into the alias field the value saved for the row it is mirroring (blank if none).
    fn show_stored_alias(&self) {
        let stored = self
            .alias_row
            .get()
            .and_then(|i| self.draft.get().get(i).and_then(|f| f.alias.clone()))
            .unwrap_or_default();
        if read_edit(self.alias_edit) != stored {
            self.writing_alias.set(true);
            unsafe {
                let _ = SetWindowTextW(self.alias_edit, &HSTRING::from(stored.as_str()));
            }
            self.writing_alias.set(false);
        }
    }

    /// On every keystroke (`EN_CHANGE`), **only validates** the spelling in the field. An unusable
    /// spelling or a duplicate is reported with a balloon. It does not save — so that a
    /// half-typed spelling (the `my` on the way to typing `my docs`) is not left behind.
    fn validate_alias(&self) {
        if self.writing_alias.get() {
            return;
        }
        let Some(row) = self.alias_row.get() else {
            return;
        };
        if let Err(rejection) = self
            .draft
            .check_alias(row, Some(read_edit(self.alias_edit)))
        {
            show_alias_balloon(self.alias_edit, rejection);
        }
    }

    /// Saves the spelling in the field to the row it is mirroring (when focus leaves and on OK).
    ///
    /// A spelling that is not accepted is not saved, and the field is returned to the saved value
    /// (what remains on screen is always the saved value; the reason was already reported by the
    /// balloon during typing). The list row (` /alias`) is rewritten only when its display
    /// changes, and the selection is not moved — the focus loss arrives in the middle of a click
    /// on another row.
    fn commit_alias(&self) {
        let Some(row) = self.alias_row.get() else {
            return;
        };
        let before = self.draft.get().get(row).cloned();
        if self
            .draft
            .set_alias(row, Some(read_edit(self.alias_edit)))
            .is_ok()
            && let (Some(before), Some(after)) = (before, self.draft.get().get(row).cloned())
            && before.alias != after.alias
        {
            self.edits.borrow_mut().push(BookmarkEdit::SetAlias {
                path: after.path.clone(),
                alias: after.alias.clone(),
            });
            replace_row(self.listbox, row, &list_label(&after));
        }
        self.show_stored_alias();
    }
}

impl BookmarkPanel {
    /// Records an accepted edit of a handler (`None`: nothing changed).
    fn record(&self, edit: Option<BookmarkEdit>) {
        self.edits.borrow_mut().extend(edit);
    }
}

impl SettingsPanel for BookmarkPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // The edits on top of the live list: a bookmark registered from another window while the
        // dialog is open survives, and an untouched panel writes the live list as it is.
        config.registered_folders = Some(self.shared.preview_edits(&self.edits.borrow()));
    }

    /// When OK / Apply is pressed with Enter, the focus does not leave the alias field, so the
    /// spelling typed there is saved here, before `write_to_config` reads the edits.
    fn commit_pending(&self) -> bool {
        self.commit_alias();
        true
    }

    /// The alias field holds a spelling that is not yet committed to the draft.
    fn has_unsaved_changes(&self) -> bool {
        self.alias_row.get().is_some_and(|row| {
            let stored = self
                .draft
                .get()
                .get(row)
                .and_then(|f| f.alias.clone())
                .unwrap_or_default();
            read_edit(self.alias_edit) != stored
        })
    }

    fn after_save(&self, _saved: &Config) {
        let edits = std::mem::take(&mut *self.edits.borrow_mut());
        if edits.is_empty() {
            return;
        }
        self.shared.apply_edits(&edits);
        // Show what was saved, including what changed elsewhere, and keep editing from there.
        let selected = selected_index(self.listbox);
        self.draft.load_state(&self.shared.get());
        populate(self.listbox, &self.draft);
        if let Some(row) = selected.filter(|&r| r < self.draft.get().len()) {
            unsafe {
                let _ = SendMessageW(self.listbox, LB_SETCURSEL, Some(WPARAM(row)), None);
            }
        }
        self.sync_selection();
    }

    fn reposition(&self, dpi: u32) {
        unsafe {
            let _ = SetWindowPos(
                self.listbox,
                None,
                s(BM_LISTBOX_X, dpi),
                s(BM_LISTBOX_Y, dpi),
                s(BM_LISTBOX_W, dpi),
                s(BM_LISTBOX_H, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            for (btn_id, x, w) in [
                (ID_BM_BTN_ADD, BM_BTN_ADD_X, BM_BTN_ADD_W),
                (ID_BM_BTN_DELETE, BM_BTN_DELETE_X, BM_BTN_DELETE_W),
                (ID_BM_BTN_UP, BM_BTN_UP_X, BM_BTN_UP_W),
                (ID_BM_BTN_DOWN, BM_BTN_DOWN_X, BM_BTN_DOWN_W),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(BM_BTN_Y, dpi),
                        s(w, dpi),
                        s(BM_BTN_H, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = SetWindowPos(
                self.cascade_check,
                None,
                s(BM_BTN_ADD_X, dpi),
                s(BM_CASCADE_Y, dpi),
                s(BM_CASCADE_W, dpi),
                s(BM_CASCADE_H, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Ok(label) = GetDlgItem(Some(self.container), ID_BM_ALIAS_LABEL) {
                let _ = SetWindowPos(
                    label,
                    None,
                    s(BM_BTN_ADD_X, dpi),
                    s(BM_ALIAS_Y + 4, dpi),
                    s(BM_ALIAS_LABEL_W, dpi),
                    s(BM_ALIAS_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = SetWindowPos(
                self.alias_edit,
                None,
                s(BM_ALIAS_EDIT_X, dpi),
                s(BM_ALIAS_Y, dpi),
                s(BM_ALIAS_EDIT_W, dpi),
                s(BM_ALIAS_H, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, code: u32) -> bool {
        let (listbox, check, manager) = (self.listbox, self.cascade_check, &self.draft);
        match id {
            ID_BM_LISTBOX => {
                if code == LBN_SELCHANGE {
                    self.sync_selection();
                }
                true
            }
            ID_BM_BTN_ADD => {
                self.record(handle_add(window, listbox, manager));
                self.sync_selection();
                true
            }
            ID_BM_BTN_DELETE => {
                self.record(handle_delete(listbox, manager));
                self.sync_selection();
                true
            }
            ID_BM_BTN_UP => {
                self.record(handle_move_up(listbox, manager));
                self.sync_selection();
                true
            }
            ID_BM_BTN_DOWN => {
                self.record(handle_move_down(listbox, manager));
                self.sync_selection();
                true
            }
            ID_BM_CASCADE => {
                if code == BN_CLICKED {
                    self.record(handle_cascade_toggle(listbox, check, manager));
                }
                true
            }
            ID_BM_ALIAS_EDIT => {
                match code {
                    EN_CHANGE => self.validate_alias(),
                    EN_KILLFOCUS => self.commit_alias(),
                    _ => {}
                }
                true
            }
            _ => false,
        }
    }
}

/// Rebuilds the contents of the list box from the bookmarks
fn populate(listbox: HWND, manager: &RegisteredFolderManager) {
    unsafe {
        let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
    }
    for folder in manager.get() {
        let wide: Vec<u16> = list_label(&folder)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = SendMessageW(
                listbox,
                LB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
}

/// The display of one row of the list. To the label (or the path if there is none) it appends the
/// alias (` /alias`, #1461) and the expansion mark (#1359).
fn list_label(folder: &RegisteredFolder) -> String {
    let mut name = folder.label.clone().unwrap_or_else(|| folder.path.clone());
    if let Some(alias) = &folder.alias {
        name.push_str("  /");
        name.push_str(alias);
    }
    if folder.cascade {
        name.push_str(CASCADE_MARK);
    }
    name
}

/// Replaces only the text of row `row` and keeps the selection **as of that moment** (rebuilding
/// the whole list would even reset the scroll position. It can be called in the middle of a click
/// on another row, so selecting `row` again is not allowed either).
fn replace_row(listbox: HWND, row: usize, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let selected = selected_index(listbox);
    unsafe {
        let _ = SendMessageW(listbox, LB_DELETESTRING, Some(WPARAM(row)), None);
        let _ = SendMessageW(
            listbox,
            LB_INSERTSTRING,
            Some(WPARAM(row)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
        if let Some(sel) = selected {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(sel)), None);
        }
    }
}

/// Shows in a balloon on the alias field the reason it was not accepted. The focus is not moved
/// (it appears during typing, so the user can retype as it is).
fn show_alias_balloon(edit: HWND, rejection: AliasRejection) {
    let title = HSTRING::from(crate::fl!("settings-bookmarks-alias-title"));
    let text = HSTRING::from(match rejection {
        AliasRejection::Invalid => crate::fl!("settings-bookmarks-alias-invalid"),
        AliasRejection::Duplicate => crate::fl!("settings-bookmarks-alias-duplicate"),
    });
    let tip = EDITBALLOONTIP {
        cbStruct: std::mem::size_of::<EDITBALLOONTIP>() as u32,
        pszTitle: windows::core::PCWSTR(title.as_ptr()),
        pszText: windows::core::PCWSTR(text.as_ptr()),
        ttiIcon: TTI_WARNING,
    };
    // SAFETY: `tip` and the string stay alive until the send returns (a synchronous send).
    unsafe {
        let _ = SendMessageW(
            edit,
            EM_SHOWBALLOONTIP,
            None,
            Some(LPARAM(&tip as *const EDITBALLOONTIP as isize)),
        );
    }
}

/// Aligns the "Expand as cascading menu" check box with the selected row's `cascade`. If nothing
/// is selected (or it is out of range), it is unchecked and disabled. After a selection, add,
/// delete or move up / down, always funnel the call through here (#1359).
fn sync_cascade_check(listbox: HWND, check: HWND, manager: &RegisteredFolderManager) {
    let selected =
        selected_index(listbox).and_then(|idx| manager.get().get(idx).map(|f| f.cascade));
    unsafe {
        let state = if selected == Some(true) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
        let _ = EnableWindow(check, selected.is_some());
    }
}

/// Reflects the check box operation in the selected row's `cascade` and updates the label's mark.
fn handle_cascade_toggle(
    listbox: HWND,
    check: HWND,
    manager: &RegisteredFolderManager,
) -> Option<BookmarkEdit> {
    let Some(idx) = selected_index(listbox) else {
        sync_cascade_check(listbox, check, manager);
        return None;
    };
    // `BS_AUTOCHECKBOX` has already toggled itself before sending the notification, so the current
    // state is the new value as it is.
    let checked =
        unsafe { SendMessageW(check, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize }
            == BST_CHECKED;
    let before = manager.get().get(idx).map(|f| f.cascade);
    let mut edit = None;
    if manager.set_cascade(idx, checked) {
        if before != Some(checked)
            && let Some(folder) = manager.get().get(idx)
        {
            edit = Some(BookmarkEdit::SetCascade {
                path: folder.path.clone(),
                cascade: checked,
            });
        }
        populate(listbox, manager);
        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(idx)), None);
        }
    }
    sync_cascade_check(listbox, check, manager);
    edit
}

/// Returns the current selection index of the list box
fn selected_index(listbox: HWND) -> Option<usize> {
    let idx = unsafe { SendMessageW(listbox, LB_GETCURSEL, None, None).0 };
    if idx < 0 { None } else { Some(idx as usize) }
}

/// Handles the Add button
fn handle_add(
    parent: HWND,
    listbox: HWND,
    manager: &RegisteredFolderManager,
) -> Option<BookmarkEdit> {
    let mut edit = None;
    if let Some(path) = DialogHelper::browse_for_folder(parent) {
        if !manager.get().iter().any(|f| f.path == path) {
            edit = Some(BookmarkEdit::Add {
                path: path.clone(),
                label: None,
            });
        }
        manager.add(path.clone());
        populate(listbox, manager);
        let folders = manager.get();
        if let Some(idx) = folders.iter().position(|f| f.path == path) {
            unsafe {
                let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(idx)), None);
            }
        }
    }
    edit
}

/// Handles the Delete button
fn handle_delete(listbox: HWND, manager: &RegisteredFolderManager) -> Option<BookmarkEdit> {
    let mut edit = None;
    if let Some(idx) = selected_index(listbox) {
        let folders = manager.get();
        if let Some(folder) = folders.get(idx) {
            edit = Some(BookmarkEdit::Remove {
                path: folder.path.clone(),
            });
            manager.remove(&folder.path.clone());
            populate(listbox, manager);
            let new_count = manager.get().len();
            if new_count > 0 {
                let new_sel = if idx < new_count { idx } else { new_count - 1 };
                unsafe {
                    let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(new_sel)), None);
                }
            }
        }
    }
    edit
}

/// Handles the Move up button
fn handle_move_up(listbox: HWND, manager: &RegisteredFolderManager) -> Option<BookmarkEdit> {
    let mut edit = None;
    if let Some(idx) = selected_index(listbox)
        && idx > 0
        && let Some(folder) = manager.get().get(idx)
    {
        edit = Some(BookmarkEdit::MoveUp {
            path: folder.path.clone(),
        });
        manager.move_up(idx);
        populate(listbox, manager);
        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(idx - 1)), None);
        }
    }
    edit
}

/// Handles the Move down button
fn handle_move_down(listbox: HWND, manager: &RegisteredFolderManager) -> Option<BookmarkEdit> {
    let mut edit = None;
    if let Some(idx) = selected_index(listbox)
        && idx + 1 < manager.get().len()
        && let Some(folder) = manager.get().get(idx)
    {
        edit = Some(BookmarkEdit::MoveDown {
            path: folder.path.clone(),
        });
        manager.move_down(idx);
        populate(listbox, manager);
        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(idx + 1)), None);
        }
    }
    edit
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_button_fits_in_every_catalog("settings-bookmarks-btn-add", BM_BTN_ADD_W);
        lc::assert_button_fits_in_every_catalog(
            "dialog-registered-folders-btn-delete",
            BM_BTN_DELETE_W,
        );
        lc::assert_button_fits_in_every_catalog("dialog-registered-folders-btn-up", BM_BTN_UP_W);
        lc::assert_button_fits_in_every_catalog(
            "dialog-registered-folders-btn-down",
            BM_BTN_DOWN_W,
        );
        lc::assert_check_fits_in_every_catalog("settings-bookmarks-cascade", BM_CASCADE_W);
        lc::assert_line_fits_in_every_catalog("settings-bookmarks-alias", BM_ALIAS_LABEL_W, 0);
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            (BM_LISTBOX_X, BM_LISTBOX_Y, BM_LISTBOX_W, BM_LISTBOX_H),
            (BM_BTN_ADD_X, BM_BTN_Y, BM_BTN_ADD_W, BM_BTN_H),
            (BM_BTN_DELETE_X, BM_BTN_Y, BM_BTN_DELETE_W, BM_BTN_H),
            (BM_BTN_UP_X, BM_BTN_Y, BM_BTN_UP_W, BM_BTN_H),
            (BM_BTN_DOWN_X, BM_BTN_Y, BM_BTN_DOWN_W, BM_BTN_H),
            (BM_BTN_ADD_X, BM_CASCADE_Y, BM_CASCADE_W, BM_CASCADE_H),
            (BM_BTN_ADD_X, BM_ALIAS_Y + 4, BM_ALIAS_LABEL_W, BM_ALIAS_H),
            (BM_ALIAS_EDIT_X, BM_ALIAS_Y, BM_ALIAS_EDIT_W, BM_ALIAS_H),
        ]);
    }

    #[test]
    fn list_label_shows_alias_before_the_cascade_mark() {
        let mut folder = RegisteredFolder::new("C:/work".to_string());
        assert_eq!(list_label(&folder), "C:/work");
        folder.alias = Some("w".to_string());
        assert_eq!(list_label(&folder), "C:/work  /w");
        folder.label = Some("Work".to_string());
        folder.cascade = true;
        assert_eq!(list_label(&folder), format!("Work  /w{CASCADE_MARK}"));
    }

    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// A shared manager with three bookmarks, the first with an alias.
    fn seeded_shared() -> Arc<RegisteredFolderManager> {
        let shared = Arc::new(RegisteredFolderManager::new());
        shared.add("C:/a".to_string());
        shared.add("C:/b".to_string());
        shared.add("C:/c".to_string());
        shared.set_alias(0, Some("a".to_string())).unwrap();
        shared
    }

    fn select(host: &PanelHost, panel: &dyn SettingsPanel, row: usize) {
        unsafe {
            SendMessageW(
                host.control(ID_BM_LISTBOX),
                LB_SETCURSEL,
                Some(WPARAM(row)),
                None,
            );
        }
        assert!(panel.on_command(host.container(), ID_BM_LISTBOX, LBN_SELCHANGE));
    }

    /// Drives every kind of edit except Add (which opens a folder picker): alias, cascade, move up,
    /// move down and delete. Starting from `seeded_shared`, it ends as `edited_list`.
    fn edit_everything(host: &PanelHost, panel: &dyn SettingsPanel) {
        let click = |id: i32| assert!(panel.on_command(host.container(), id, BN_CLICKED));

        select(host, panel, 0);
        unsafe {
            let _ = SetWindowTextW(host.control(ID_BM_ALIAS_EDIT), &HSTRING::from("alpha"));
        }
        assert!(panel.on_command(host.container(), ID_BM_ALIAS_EDIT, EN_KILLFOCUS));

        select(host, panel, 1);
        unsafe {
            SendMessageW(
                host.control(ID_BM_CASCADE),
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED)),
                None,
            );
        }
        click(ID_BM_CASCADE);

        select(host, panel, 1);
        click(ID_BM_BTN_UP); // [b, a, c]
        select(host, panel, 0);
        click(ID_BM_BTN_DOWN); // [a, b, c]
        select(host, panel, 2);
        click(ID_BM_BTN_DELETE); // [a, b]
    }

    fn edited_list() -> Vec<RegisteredFolder> {
        let mut a = RegisteredFolder::new("C:/a".to_string());
        a.alias = Some("alpha".to_string());
        let mut b = RegisteredFolder::new("C:/b".to_string());
        b.cascade = true;
        vec![a, b]
    }

    #[test]
    fn cancel_leaves_the_shared_manager_untouched() {
        let shared = seeded_shared();
        let (before, generation) = (shared.get(), shared.generation());
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, shared.clone()).unwrap();

        edit_everything(&host, panel.as_ref());
        drop(panel); // Cancel: nothing calls `after_save`

        assert_eq!(shared.get(), before);
        assert_eq!(shared.generation(), generation);
    }

    #[test]
    fn write_to_config_alone_does_not_touch_the_shared_manager() {
        let shared = seeded_shared();
        let (before, generation) = (shared.get(), shared.generation());
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, shared.clone()).unwrap();

        edit_everything(&host, panel.as_ref());
        let mut config = Config::default();
        panel.write_to_config(&mut config);

        assert_eq!(config.registered_folders, Some(edited_list()));
        assert_eq!(shared.get(), before);
        assert_eq!(shared.generation(), generation);
    }

    #[test]
    fn after_save_applies_the_edits_once() {
        let shared = seeded_shared();
        let generation = shared.generation();
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, shared.clone()).unwrap();

        edit_everything(&host, panel.as_ref());
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        panel.after_save(&Config::default());

        assert_eq!(shared.get(), edited_list());
        let applied = shared.generation();
        assert!(applied > generation);
        panel.after_save(&Config::default());
        assert_eq!(shared.generation(), applied);
    }

    fn type_alias(host: &PanelHost, text: &str) {
        unsafe {
            let _ = SetWindowTextW(host.control(ID_BM_ALIAS_EDIT), &HSTRING::from(text));
        }
    }

    #[test]
    fn write_to_config_leaves_the_alias_field_alone() {
        let shared = seeded_shared();
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, shared.clone()).unwrap();

        select(&host, panel.as_ref(), 1);
        assert!(!panel.has_unsaved_changes());
        type_alias(&host, "typed");
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        panel.write_to_config(&mut config);

        assert_eq!(read_edit(host.control(ID_BM_ALIAS_EDIT)), "typed");
        assert_eq!(config.registered_folders, Some(shared.to_vec()));
        assert!(panel.has_unsaved_changes());
    }

    #[test]
    fn commit_pending_commits_the_typed_alias() {
        let shared = seeded_shared();
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, shared.clone()).unwrap();

        select(&host, panel.as_ref(), 1);
        type_alias(&host, "typed");
        assert!(panel.commit_pending());
        let mut config = Config::default();
        panel.write_to_config(&mut config);

        let folders = config.registered_folders.unwrap();
        assert_eq!(folders[1].alias.as_deref(), Some("typed"));
        assert!(!panel.has_unsaved_changes());
    }

    #[test]
    fn an_untouched_panel_writes_the_live_list() {
        let shared = seeded_shared();
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, shared.clone()).unwrap();

        // Another window registers a bookmark while the dialog is open.
        shared.add("C:/from-another-window".to_string());
        let generation = shared.generation();
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        panel.after_save(&Config::default());

        assert_eq!(config.registered_folders, Some(shared.to_vec()));
        assert_eq!(shared.get().len(), 4);
        assert_eq!(shared.generation(), generation);
    }

    /// An edited panel keeps a bookmark registered from another window while the dialog was open
    /// (#3002 self-review): OK applies the panel's edits to the live list instead of replacing it
    /// with the open-time copy, in the config and in memory alike.
    #[test]
    fn an_edited_panel_keeps_a_bookmark_registered_elsewhere() {
        let shared = seeded_shared();
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, shared.clone()).unwrap();

        edit_everything(&host, panel.as_ref());
        shared.add("C:/from-another-window".to_string());
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        panel.after_save(&Config::default());

        let mut expected = edited_list();
        expected.push(RegisteredFolder::new("C:/from-another-window".to_string()));
        assert_eq!(config.registered_folders, Some(expected.clone()));
        assert_eq!(shared.get(), expected);
    }
}
