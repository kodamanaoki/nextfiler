//! The panel that registers, deletes and reorders the presets of savable filters (#1451).
//!
//! The callers are the "Filter by Preset" popup (the lower part of `filter_preset_menu`), the
//! Omnibar's `search-saved-filter`, and `copy-filtered` / `move-filtered` / `delete-filtered`
//! (#2240); this panel holds only the **registration side**. It takes the same shape as the
//! pattern-mark presets (#1487, [`panel_mark_presets`]) — the instant filter / search input field
//! is just the Omnibar's single line, and there is no place to put a field for registration.
//!
//! [`panel_mark_presets`]: super::panel_mark_presets
//!
//! The handling of names (an empty name is not registered, the same name overwrites, the order is
//! the saved order) belongs to [`named_presets`](crate::domain::named_presets) — the **same
//! rules** as the other presets; only the container (the array in the config) differs.

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EN_CHANGE, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, LB_ADDSTRING, LB_GETCURSEL,
    LB_RESETCONTENT, LB_SETCURSEL, LBN_SELCHANGE, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetWindowPos, SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::{HSTRING, w};

use crate::domain::config::{AppConfig as Config, SavedFilterConfig};
use crate::domain::named_presets::{self, NamedPreset};
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;
use crate::presentation::dialogs::settings_dialog::layout::{CONTENT_W, scale_to_dpi as s};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_SF_LISTBOX: i32 = 2800;
pub const ID_SF_NAME_LABEL: i32 = 2801;
pub const ID_SF_NAME_EDIT: i32 = 2802;
pub const ID_SF_QUERY_LABEL: i32 = 2803;
pub const ID_SF_QUERY_EDIT: i32 = 2804;
pub const ID_SF_BTN_SAVE: i32 = 2805;
pub const ID_SF_BTN_DELETE: i32 = 2806;
pub const ID_SF_BTN_UP: i32 = 2807;
pub const ID_SF_BTN_DOWN: i32 = 2808;
pub const ID_SF_HINT: i32 = 2809;
pub const ID_SF_SYNTAX: i32 = 2810;

/// `SS_LEFT` (left-aligned, wraps, #967).
const SS_LEFT: u32 = 0x0000;

// Layout (based on 96 DPI). The usable width of the panel is
// `layout::CONTENT_W` (568).
const MARGIN: i32 = 16;
const LIST_Y: i32 = 16;
/// The height of the list. **Reserve the height the two descriptions need first, and give the
/// remainder to this** (#1384). The descriptions wrap, so if it falls short, **the overflowing
/// lines are silently cut off below the frame** — the list scrolls even when it is a row short.
const LIST_H: i32 = 120;
const ROW_H: i32 = 24;
const LABEL_W: i32 = 84;
const FIELD_X: i32 = MARGIN + LABEL_W; // 100
const NAME_Y: i32 = LIST_Y + LIST_H + 12; // 148
const NAME_W: i32 = 200;
const QUERY_Y: i32 = NAME_Y + ROW_H + 8; // 180
const QUERY_W: i32 = CONTENT_W - LABEL_W; // 404
const BTN_Y: i32 = QUERY_Y + ROW_H + 12; // 216
const BTN_H: i32 = 30;
const BTN_SAVE_X: i32 = MARGIN;
const BTN_SAVE_W: i32 = 96;
const BTN_DELETE_X: i32 = BTN_SAVE_X + BTN_SAVE_W + 8; // 120
const BTN_DELETE_W: i32 = 96;
const BTN_UP_X: i32 = BTN_DELETE_X + BTN_DELETE_W + 8; // 224
const BTN_UP_W: i32 = 40;
const BTN_DOWN_X: i32 = BTN_UP_X + BTN_UP_W + 8; // 272
const BTN_DOWN_W: i32 = 40;
/// The description is split into two. **Do not merge them into one** — `ftl_message` (the entry
/// the line-count estimate reads) handles only a `key = value` written on one line, so a
/// multi-line Fluent value would make [`label_heights_fit_both_languages`] unable to measure, and
/// overflow could no longer be watched.
const HINT_Y: i32 = BTN_Y + BTN_H + 12; // 258
/// The overview takes 4 lines (both ja and en need 3; one line is kept as margin).
const HINT_H: i32 = LABEL_LINE_H * 5;
const SYNTAX_Y: i32 = HINT_Y + HINT_H + 4; // 342
/// The syntax description also takes 4 lines (both ja and en need 3).
const SYNTAX_H: i32 = LABEL_LINE_H * 4;

const ALL_IDS: [i32; 11] = [
    ID_SF_LISTBOX,
    ID_SF_NAME_LABEL,
    ID_SF_NAME_EDIT,
    ID_SF_QUERY_LABEL,
    ID_SF_QUERY_EDIT,
    ID_SF_BTN_SAVE,
    ID_SF_BTN_DELETE,
    ID_SF_BTN_UP,
    ID_SF_BTN_DOWN,
    ID_SF_HINT,
    ID_SF_SYNTAX,
];

/// Holds the position and size in one place (creation and the re-layout on a DPI change use the
/// same values).
const RECTS: [(i32, i32, i32, i32, i32); 11] = [
    (ID_SF_LISTBOX, MARGIN, LIST_Y, CONTENT_W, LIST_H),
    (ID_SF_NAME_LABEL, MARGIN, NAME_Y + 4, LABEL_W, 20),
    (ID_SF_NAME_EDIT, FIELD_X, NAME_Y, NAME_W, ROW_H),
    (ID_SF_QUERY_LABEL, MARGIN, QUERY_Y + 4, LABEL_W, 20),
    (ID_SF_QUERY_EDIT, FIELD_X, QUERY_Y, QUERY_W, ROW_H),
    (ID_SF_BTN_SAVE, BTN_SAVE_X, BTN_Y, BTN_SAVE_W, BTN_H),
    (ID_SF_BTN_DELETE, BTN_DELETE_X, BTN_Y, BTN_DELETE_W, BTN_H),
    (ID_SF_BTN_UP, BTN_UP_X, BTN_Y, BTN_UP_W, BTN_H),
    (ID_SF_BTN_DOWN, BTN_DOWN_X, BTN_Y, BTN_DOWN_W, BTN_H),
    (ID_SF_HINT, MARGIN, HINT_Y, CONTENT_W, HINT_H),
    (ID_SF_SYNTAX, MARGIN, SYNTAX_Y, CONTENT_W, SYNTAX_H),
];

/// The panel that edits the presets of savable filters.
///
/// The source of the values is not the config but this `RefCell` — it has to hold the
/// intermediate state of adds, deletions and reordering, and only on OK does
/// [`write_to_config`](SettingsPanel::write_to_config) write it out.
pub struct SavedFiltersPanel {
    container: HWND,
    listbox: HWND,
    name_edit: HWND,
    query_edit: HWND,
    presets: RefCell<Vec<SavedFilterConfig>>,
}

/// Creates the controls of the panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let presets = named_presets::sanitize(config.saved_filters.clone().unwrap_or_default());

    let listbox = ControlBuilder::new(parent, dpi)
        .class(w!("LISTBOX"))
        .ex_style(windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(
            WS_EX_CLIENTEDGE.0,
        ))
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
        .rect(MARGIN, LIST_Y, CONTENT_W, LIST_H)
        .id(ID_SF_LISTBOX)
        .build()?;
    populate(listbox, &presets);

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-saved-filters-name-label"))
        .rect(MARGIN, NAME_Y + 4, LABEL_W, 20)
        .id(ID_SF_NAME_LABEL)
        .build()?;
    let name_edit = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER)
        .rect(FIELD_X, NAME_Y, NAME_W, ROW_H)
        .id(ID_SF_NAME_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-saved-filters-query-label"))
        .rect(MARGIN, QUERY_Y + 4, LABEL_W, 20)
        .id(ID_SF_QUERY_LABEL)
        .build()?;
    let query_edit = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER)
        .rect(FIELD_X, QUERY_Y, QUERY_W, ROW_H)
        .id(ID_SF_QUERY_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-mark-presets-btn-save"))
        .rect(BTN_SAVE_X, BTN_Y, BTN_SAVE_W, BTN_H)
        .id(ID_SF_BTN_SAVE)
        .build()?;
    // From here on are the second and later buttons of the same band. This keeps the Win32
    // convention that the arrow keys move to the neighboring button (#1697).
    for (id, text, x, width) in [
        (
            ID_SF_BTN_DELETE,
            crate::fl!("dialog-registered-folders-btn-delete"),
            BTN_DELETE_X,
            BTN_DELETE_W,
        ),
        (
            ID_SF_BTN_UP,
            crate::fl!("dialog-registered-folders-btn-up"),
            BTN_UP_X,
            BTN_UP_W,
        ),
        (
            ID_SF_BTN_DOWN,
            crate::fl!("dialog-registered-folders-btn-down"),
            BTN_DOWN_X,
            BTN_DOWN_W,
        ),
    ] {
        ControlBuilder::new(parent, dpi)
            .class(w!("BUTTON"))
            .text(&text)
            .group_member(GroupMember::Button)
            .rect(x, BTN_Y, width, BTN_H)
            .id(id)
            .build()?;
    }

    for (id, text, y, height) in [
        (
            ID_SF_HINT,
            crate::fl!("settings-saved-filters-hint"),
            HINT_Y,
            HINT_H,
        ),
        (
            ID_SF_SYNTAX,
            crate::fl!("settings-saved-filters-syntax"),
            SYNTAX_Y,
            SYNTAX_H,
        ),
    ] {
        ControlBuilder::new(parent, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_LEFT))
            .text(&text)
            .rect(MARGIN, y, CONTENT_W, height)
            .id(id)
            .build()?;
    }

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    let panel = SavedFiltersPanel {
        container: parent,
        listbox,
        name_edit,
        query_edit,
        presets: RefCell::new(presets),
    };
    panel.apply_button_states();
    Ok(Box::new(panel))
}

impl SettingsPanel for SavedFiltersPanel {
    fn container(&self) -> HWND {
        self.container
    }

    /// With 0 registrations the whole section is not written (together with `skip_serializing_if`,
    /// the everything-deleted state round-trips plainly as "no key = 0 entries").
    fn write_to_config(&self, config: &mut Config) {
        let presets = self.presets.borrow();
        config.saved_filters = (!presets.is_empty()).then(|| presets.clone());
    }

    fn reposition(&self, dpi: u32) {
        for (id, x, y, width, height) in RECTS {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(self.container), id) } {
                unsafe {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(y, dpi),
                        s(width, dpi),
                        s(height, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    /// The list and the name field are **narrowed by notification code** (#1946). If they were
    /// told apart by id alone, merely moving focus into or out of the list would run
    /// `load_selected_into_fields` and the field being edited would revert to the value of the
    /// selected row.
    ///
    /// Only the body of the arm is narrowed; if the id is its own, it returns `true` (handled)
    /// regardless of the notification code — returning `false` would let the id flow on to the
    /// following panels (see [`SettingsPanel::on_command`]).
    fn on_command(&self, _window: HWND, id: i32, code: u32) -> bool {
        match id {
            ID_SF_LISTBOX => {
                if code == LBN_SELCHANGE {
                    self.load_selected_into_fields();
                }
                true
            }
            ID_SF_NAME_EDIT => {
                if code == EN_CHANGE {
                    self.apply_button_states();
                }
                true
            }
            ID_SF_BTN_SAVE => {
                self.save();
                true
            }
            ID_SF_BTN_DELETE => {
                self.delete();
                true
            }
            ID_SF_BTN_UP => {
                self.move_by(-1);
                true
            }
            ID_SF_BTN_DOWN => {
                self.move_by(1);
                true
            }
            _ => false,
        }
    }
}

impl SavedFiltersPanel {
    /// Copies the name and the query of the row selected in the list into the input fields.
    fn load_selected_into_fields(&self) {
        let presets = self.presets.borrow();
        let Some(preset) = selected_index(self.listbox).and_then(|i| presets.get(i)) else {
            return;
        };
        set_text(self.name_edit, preset.preset_name());
        set_text(self.query_edit, preset.query());
        drop(presets);
        self.apply_button_states();
    }

    /// Registers with the contents of the input fields. If the same name exists, only its contents
    /// are replaced, **in the same position**.
    ///
    /// If the name is empty, nothing happens — "Save" is made unpressable, but this is checked
    /// here too, so that even if a route that can press it (the keyboard's default button, etc.)
    /// appears, registrations with an empty name do not accumulate.
    fn save(&self) {
        let name = named_presets::normalize_name(&read_edit(self.name_edit));
        if name.is_empty() {
            return;
        }
        let preset = SavedFilterConfig {
            name: Some(name.clone()),
            query: Some(read_edit(self.query_edit)),
        };
        {
            let mut presets = self.presets.borrow_mut();
            named_presets::upsert(&mut presets, preset);
        }
        self.refresh(named_presets::find(&self.presets.borrow(), &name));
    }

    /// Removes the registration that matches the name in the name field. If the name does not
    /// exist, nothing happens.
    fn delete(&self) {
        let name = named_presets::normalize_name(&read_edit(self.name_edit));
        let Some(index) = named_presets::find(&self.presets.borrow(), &name) else {
            return;
        };
        let remaining = {
            let mut presets = self.presets.borrow_mut();
            presets.remove(index);
            presets.len()
        };
        // Selects the removed position again (one before it when the last one was removed).
        let next = (remaining > 0).then(|| index.min(remaining - 1));
        self.refresh(next);
        self.load_selected_into_fields();
    }

    /// Moves the selected row by `delta` (`-1` up, `1` down). The order becomes the order of the
    /// caller's popup as it is.
    fn move_by(&self, delta: isize) {
        let Some(index) = selected_index(self.listbox) else {
            return;
        };
        let target = index as isize + delta;
        let moved = {
            let mut presets = self.presets.borrow_mut();
            if target < 0 || target as usize >= presets.len() {
                None
            } else {
                presets.swap(index, target as usize);
                Some(target as usize)
            }
        };
        let Some(moved) = moved else {
            return;
        };
        self.refresh(Some(moved));
    }

    /// Rebuilds the list, selects the `select` row again and syncs the buttons' enabled states.
    fn refresh(&self, select: Option<usize>) {
        populate(self.listbox, &self.presets.borrow());
        if let Some(index) = select {
            unsafe {
                let _ = SendMessageW(self.listbox, LB_SETCURSEL, Some(WPARAM(index)), None);
            }
        }
        self.apply_button_states();
    }

    /// Decides whether "Save" and "Delete" are enabled from the contents of the name field (the
    /// decision is in [`named_presets::button_states`]).
    fn apply_button_states(&self) {
        let (can_save, can_delete) =
            named_presets::button_states(&self.presets.borrow(), &read_edit(self.name_edit));
        for (id, enabled) in [(ID_SF_BTN_SAVE, can_save), (ID_SF_BTN_DELETE, can_delete)] {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(self.container), id) } {
                let _ = unsafe { EnableWindow(ctrl, enabled) };
            }
        }
    }
}

/// Rebuilds the list from the registrations. A row is `name — query` (the same look as the
/// caller's popup).
fn populate(listbox: HWND, presets: &[SavedFilterConfig]) {
    unsafe {
        let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
    }
    for preset in presets {
        debug_assert!(
            !preset.preset_name().is_empty(),
            "a preset without a name is in the list (it did not go through named_presets::sanitize)"
        );
        let line = format!("{} — {}", preset.preset_name(), preset.query());
        let wide: Vec<u16> = line.encode_utf16().chain(std::iter::once(0)).collect();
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

/// The index currently selected in the list.
fn selected_index(listbox: HWND) -> Option<usize> {
    let index = unsafe { SendMessageW(listbox, LB_GETCURSEL, None, None).0 };
    (index >= 0).then_some(index as usize)
}

/// The text of an edit control. **Leading and trailing whitespace is not dropped** — in the query
/// too, whitespace is meaningful as a separator (`key:value` tokens are separated by whitespace),
/// so the cleanup is left to the one place, the parser.
fn read_edit(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn set_text(hwnd: HWND, text: &str) {
    let _ = unsafe { SetWindowTextW(hwnd, &HSTRING::from(text)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_line_fits_in_every_catalog(
            "settings-saved-filters-name-label",
            (MARGIN, NAME_Y + 4, LABEL_W, 20).2,
            0,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-saved-filters-query-label",
            (MARGIN, QUERY_Y + 4, LABEL_W, 20).2,
            0,
        );
        lc::assert_button_fits_in_every_catalog(
            "settings-mark-presets-btn-save",
            (BTN_SAVE_X, BTN_Y, BTN_SAVE_W, BTN_H).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "dialog-registered-folders-btn-delete",
            (BTN_DELETE_X, BTN_Y, BTN_DELETE_W, BTN_H).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "dialog-registered-folders-btn-up",
            (BTN_UP_X, BTN_Y, BTN_UP_W, BTN_H).2,
        );
        lc::assert_button_fits_in_every_catalog(
            "dialog-registered-folders-btn-down",
            (BTN_DOWN_X, BTN_Y, BTN_DOWN_W, BTN_H).2,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-saved-filters-hint",
            (MARGIN, HINT_Y, CONTENT_W, HINT_H).2,
            (MARGIN, HINT_Y, CONTENT_W, HINT_H).3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-saved-filters-syntax",
            (MARGIN, SYNTAX_Y, CONTENT_W, SYNTAX_H).2,
            (MARGIN, SYNTAX_Y, CONTENT_W, SYNTAX_H).3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            (MARGIN, LIST_Y, CONTENT_W, LIST_H),
            (MARGIN, NAME_Y + 4, LABEL_W, 20),
            (FIELD_X, NAME_Y, NAME_W, ROW_H),
            (MARGIN, QUERY_Y + 4, LABEL_W, 20),
            (FIELD_X, QUERY_Y, QUERY_W, ROW_H),
            (BTN_SAVE_X, BTN_Y, BTN_SAVE_W, BTN_H),
            (BTN_DELETE_X, BTN_Y, BTN_DELETE_W, BTN_H),
            (BTN_UP_X, BTN_Y, BTN_UP_W, BTN_H),
            (BTN_DOWN_X, BTN_Y, BTN_DOWN_W, BTN_H),
            (MARGIN, HINT_Y, CONTENT_W, HINT_H),
            (MARGIN, SYNTAX_Y, CONTENT_W, SYNTAX_H),
        ]);
    }

    /// **The list that was built is really in a form that sends `LBN_SELCHANGE` (#1946).**
    ///
    /// [`the_list_arm_only_runs_on_a_selection_change`] calls `on_command` directly, so **it stays
    /// green even when the list emits no notification at all**. Measuring only the arm side cannot
    /// see that, so **this reads the style of the real built control** (the same verification as
    /// #1946 in panel_mark_presets.rs).
    #[test]
    fn the_list_is_built_to_notify_on_selection() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongPtrW, LBS_NOTIFY};

        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("cannot create the savable-filters panel");

        let style = unsafe { GetWindowLongPtrW(host.control(ID_SF_LISTBOX), GWL_STYLE) } as u32;
        assert!(
            style & LBS_NOTIFY as u32 != 0,
            "LBS_NOTIFY is not set on the list. LBN_SELCHANGE is not sent even when the selection \
             changes, so the `code == LBN_SELCHANGE` arm becomes unreachable from real input \
             (style=0x{style:08X})"
        );
    }

    /// **The list arm runs only on a selection change (#1946).**
    ///
    /// Without narrowing by notification code, merely moving focus out of the list
    /// (`LBN_KILLFOCUS`) would also run `load_selected_into_fields`, and the field being edited
    /// would revert to the value of the selected row.
    #[test]
    fn the_list_arm_only_runs_on_a_selection_change() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use windows::Win32::UI::WindowsAndMessaging::LBN_KILLFOCUS;

        let host = PanelHost::visible();
        let config = Config {
            saved_filters: Some(vec![
                SavedFilterConfig {
                    name: Some("一つめ".to_string()),
                    query: Some("*.rs".to_string()),
                },
                SavedFilterConfig {
                    name: Some("二つめ".to_string()),
                    query: Some("*.md".to_string()),
                },
            ]),
            ..Default::default()
        };
        let panel = create(host.container(), HFONT::default(), 96, &config)
            .expect("cannot create the savable-filters panel");

        let listbox = host.control(ID_SF_LISTBOX);
        let name_edit = host.control(ID_SF_NAME_EDIT);

        // Select the first row and load it into the fields.
        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(0)), None);
        }
        assert!(panel.on_command(host.container(), ID_SF_LISTBOX, LBN_SELCHANGE));
        assert_eq!(read_edit(name_edit), "一つめ");

        // Rewrite the field by hand, then send only the notification that the list lost focus.
        set_text(name_edit, "編集中");
        assert!(
            panel.on_command(host.container(), ID_SF_LISTBOX, LBN_KILLFOCUS),
            "should return handled regardless of the notification code if the id is its own"
        );
        assert_eq!(
            read_edit(name_edit),
            "編集中",
            "the field reverted to the selected row's value on LBN_KILLFOCUS (#1946)"
        );

        // A selection change reloads as before (the narrowing has not gone so far as to kill the
        // feature).
        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(1)), None);
        }
        assert!(panel.on_command(host.container(), ID_SF_LISTBOX, LBN_SELCHANGE));
        assert_eq!(read_edit(name_edit), "二つめ");
    }

    /// An empty name is not saved (the named_presets convention itself, confirmed through the panel
    /// as well).
    #[test]
    fn saving_without_a_name_does_nothing() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("cannot create the savable-filters panel");
        let name_edit = host.control(ID_SF_NAME_EDIT);
        let query_edit = host.control(ID_SF_QUERY_EDIT);

        set_text(name_edit, "   ");
        set_text(query_edit, "*.rs");
        assert!(panel.on_command(host.container(), ID_SF_BTN_SAVE, 0));

        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(
            config.saved_filters, None,
            "registrations with an empty name have accumulated"
        );
    }

    /// Saving under the same name replaces only the contents, **in the same position** (it does not
    /// move to the end).
    #[test]
    fn saving_an_existing_name_keeps_its_position() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::visible();
        let config = Config {
            saved_filters: Some(vec![
                SavedFilterConfig {
                    name: Some("a".to_string()),
                    query: Some("1".to_string()),
                },
                SavedFilterConfig {
                    name: Some("b".to_string()),
                    query: Some("2".to_string()),
                },
            ]),
            ..Default::default()
        };
        let panel = create(host.container(), HFONT::default(), 96, &config)
            .expect("cannot create the panel");
        let name_edit = host.control(ID_SF_NAME_EDIT);
        let query_edit = host.control(ID_SF_QUERY_EDIT);

        set_text(name_edit, "a");
        set_text(query_edit, "new-query");
        assert!(panel.on_command(host.container(), ID_SF_BTN_SAVE, 0));

        let mut out = Config::default();
        panel.write_to_config(&mut out);
        let presets = out.saved_filters.expect("the registrations should remain");
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].name.as_deref(), Some("a"));
        assert_eq!(presets[0].query.as_deref(), Some("new-query"));
        assert_eq!(presets[1].name.as_deref(), Some("b"));
    }

    /// Deletion takes effect only when the name in the name field exists.
    #[test]
    fn deleting_removes_the_matching_entry() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::visible();
        let config = Config {
            saved_filters: Some(vec![SavedFilterConfig {
                name: Some("a".to_string()),
                query: Some("1".to_string()),
            }]),
            ..Default::default()
        };
        let panel = create(host.container(), HFONT::default(), 96, &config)
            .expect("cannot create the panel");
        let name_edit = host.control(ID_SF_NAME_EDIT);

        set_text(name_edit, "a");
        assert!(panel.on_command(host.container(), ID_SF_BTN_DELETE, 0));

        let mut out = Config::default();
        panel.write_to_config(&mut out);
        assert_eq!(
            out.saved_filters, None,
            "after deletion it should be written with 0 registrations"
        );
    }

    /// The reorder buttons swap the order.
    #[test]
    fn moving_swaps_adjacent_entries() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::visible();
        let config = Config {
            saved_filters: Some(vec![
                SavedFilterConfig {
                    name: Some("a".to_string()),
                    query: Some("1".to_string()),
                },
                SavedFilterConfig {
                    name: Some("b".to_string()),
                    query: Some("2".to_string()),
                },
            ]),
            ..Default::default()
        };
        let panel = create(host.container(), HFONT::default(), 96, &config)
            .expect("cannot create the panel");
        let listbox = host.control(ID_SF_LISTBOX);

        unsafe {
            let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(0)), None);
        }
        assert!(panel.on_command(host.container(), ID_SF_BTN_DOWN, 0));

        let mut out = Config::default();
        panel.write_to_config(&mut out);
        let presets = out.saved_filters.expect("the registrations should remain");
        assert_eq!(presets[0].name.as_deref(), Some("b"));
        assert_eq!(presets[1].name.as_deref(), Some("a"));
    }

    /// `write_to_config` writes `None` for an empty list.
    #[test]
    fn write_to_config_writes_none_when_empty() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("cannot create the panel");
        let mut out = Config {
            saved_filters: Some(vec![SavedFilterConfig {
                name: Some("stale".to_string()),
                query: None,
            }]),
            ..Default::default()
        };
        panel.write_to_config(&mut out);
        assert_eq!(out.saved_filters, None);
    }

    /// The layout fits inside the panel.
    ///
    /// The description is at the very bottom, and if it cuts into the button band
    /// (`BUTTON_AREA_TOP`), on a real machine **only the end of the description is silently cut
    /// off** (the same way of breaking as #1384, unnoticed without looking at it).
    #[test]
    fn the_panel_fits_above_the_button_row() {
        use crate::presentation::dialogs::settings_dialog::layout::{
            BUTTON_AREA_TOP, DIALOG_CLIENT_WIDTH, LEFT_PANE_WIDTH,
        };

        let bottom = SYNTAX_Y + SYNTAX_H;
        assert!(
            bottom <= BUTTON_AREA_TOP,
            "the panel's bottom edge {bottom} cuts into the OK / Cancel band {BUTTON_AREA_TOP}"
        );
        assert_eq!(
            CONTENT_W,
            DIALOG_CLIENT_WIDTH - LEFT_PANE_WIDTH - MARGIN * 2,
            "the usable width is determined by the left pane and the margins"
        );
        for (id, x, _, width, _) in RECTS {
            assert!(
                x + width <= MARGIN + CONTENT_W,
                "id={id} sticks out to the right"
            );
        }
    }

    /// Creation, re-layout and font application look at the same set of ids.
    ///
    /// If they are listed separately, forgetting to write only one of them when adding a control
    /// **still compiles** (on a real machine it shows up as "changing the DPI moves everything but
    /// that one").
    #[test]
    fn every_control_is_listed_once_everywhere() {
        let mut from_rects: Vec<i32> = RECTS.iter().map(|r| r.0).collect();
        let mut all = ALL_IDS.to_vec();
        from_rects.sort_unstable();
        all.sort_unstable();
        assert_eq!(from_rects, all);
        let unique: std::collections::BTreeSet<i32> = all.iter().copied().collect();
        assert_eq!(unique.len(), ALL_IDS.len(), "ids are duplicated");
    }
}
