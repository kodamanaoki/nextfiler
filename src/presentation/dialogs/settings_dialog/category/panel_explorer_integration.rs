//! The "General > Explorer integration" panel (#1398). A check box that adds "Open with
//! NextFiler" to File Explorer's context menu for folders, drives and the empty area of a folder.
//!
//! The state is **the registration under HKCU itself** (through [`ExplorerVerbRegistrar`]), never
//! the config: the panel reads it once when opened and writes it only after a successful save
//! (`after_save`). Like the startup registration, **whenever the box is checked** the
//! registration is rewritten with the path of
//! the current exe (a stale path from before the exe was moved is not left as it is), and
//! **whenever the box is cleared** whatever is left of it is removed — including a partial
//! registration, which reads as unregistered and so opens unchecked.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::SystemServices::SS_LEFT;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::infrastructure::explorer_verb::{ExplorerVerbRegistrar, HkcuVerbRegistrar};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// The control ids are divided into a band of 100 per panel (the 3800s were free).
pub const ID_EXPLORER_DESC_LABEL: i32 = 3800;
pub const ID_EXPLORER_CHECK: i32 = 3801;

// The rectangles of the rows (at 96 dpi, `(x, y, width, height)`). **`create_with` and
// `reposition` look only at this table.** The heights were chosen by running
// `the_labels_fit_in_every_catalog` (the text is measured in every catalog, not estimated).
const ROW_DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 150);
const ROW_CHECK: (i32, i32, i32, i32) = (CONTENT_X, 170, CONTENT_W, 24);

/// The rectangles of the rows in creation order.
const ROWS: [(i32, i32, i32, i32); 2] = [ROW_DESC, ROW_CHECK];

/// The targets for applying the font. The count is matched against `ROWS`.
const EXPLORER_IDS: [i32; 2] = [ID_EXPLORER_DESC_LABEL, ID_EXPLORER_CHECK];

// A check box that may wrap: `BS_MULTILINE` lets the text take more lines, and `BS_TOP` keeps the
// first line at the top of the rectangle.
const BS_MULTILINE: u32 = 0x2000;
const BS_TOP: u32 = 0x0400;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The panel of the Explorer integration category.
pub struct ExplorerIntegrationPanel {
    container: HWND,
    description: HWND,
    check: HWND,
    registrar: Box<dyn ExplorerVerbRegistrar>,
    /// The registration state as of opening, or as of the last successful `after_save` (the
    /// baseline of `has_unsaved_changes`).
    registered: Cell<bool>,
}

/// Creates the controls of the panel (through [`HkcuVerbRegistrar`], which reads and writes the
/// real registry).
pub fn create(parent: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<Box<dyn SettingsPanel>> {
    create_with(parent, h_font, dpi, Box::new(HkcuVerbRegistrar::new()))
}

/// Creates the controls of the panel. `registrar` is replaced with a recording implementation in
/// tests (the tests do not call [`create`], which reads the real registry).
pub fn create_with(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    registrar: Box<dyn ExplorerVerbRegistrar>,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let description = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-explorer-integration-description"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_LEFT.0))
        .rect(ROW_DESC.0, ROW_DESC.1, ROW_DESC.2, ROW_DESC.3)
        .id(ID_EXPLORER_DESC_LABEL)
        .build()?;

    // Read once, for the initial check. A partial registration reads as unregistered.
    let registered_at_open = registrar.is_registered();
    let check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-explorer-integration-enabled"))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WINDOW_STYLE(BS_AUTOCHECKBOX as u32)
                | WINDOW_STYLE(BS_MULTILINE)
                | WINDOW_STYLE(BS_TOP),
        )
        .rect(ROW_CHECK.0, ROW_CHECK.1, ROW_CHECK.2, ROW_CHECK.3)
        .id(ID_EXPLORER_CHECK)
        .build()?;
    unsafe {
        SendMessageW(
            check,
            BM_SETCHECK,
            Some(WPARAM(if registered_at_open {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            })),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &EXPLORER_IDS, h_font);

    Ok(Box::new(ExplorerIntegrationPanel {
        container: parent,
        description,
        check,
        registrar,
        registered: Cell::new(registered_at_open),
    }))
}

impl ExplorerIntegrationPanel {
    /// The controls in creation order, in 1:1 correspondence with `ROWS`.
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [self.description, self.check]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for ExplorerIntegrationPanel {
    fn container(&self) -> HWND {
        self.container
    }

    // The config is not touched: the state is the HKCU registration, which `after_save` writes.
    fn write_to_config(&self, _config: &mut Config) {}

    fn has_unsaved_changes(&self) -> bool {
        Self::is_checked(self.check) != self.registered.get()
    }

    fn after_save(&self, _saved: &Config) {
        // **Whenever it is checked**, the registration is rewritten with the path of the current
        // exe (so a moved exe is picked up by pressing OK again). **Whenever it is cleared**,
        // whatever is left is removed: a partial registration (one target failed to be written or
        // removed) reads as unregistered and opens unchecked, so gating the removal on
        // "registered when opened" would leave its entries in Explorer with no way to remove them
        // (PR #2991 review). Unregistering what is absent only reads, creates no key and sends no
        // notification.
        let checked = Self::is_checked(self.check);
        match self
            .registrar
            .set_registered(checked, &crate::fl!("shell-context-menu-verb"))
        {
            Ok(()) => self.registered.set(checked),
            Err(e) => {
                log::error!("Failed to change the File Explorer context menu registration: {e}");
                DialogHelper::show_error_message(
                    self.container,
                    &crate::fl!("dialog-settings-title"),
                    &crate::fl!("settings-explorer-integration-failed", message = e),
                );
            }
        }
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            // The coordinates come from the same table as `create_with` (`ROWS`).
            for (hwnd, r) in self.controls_in_row_order().into_iter().zip(ROWS) {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    s(r.0, dpi),
                    s(r.1, dpi),
                    s(r.2, dpi),
                    s(r.3, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &EXPLORER_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_label_fits_in_every_catalog(
            "settings-explorer-integration-description",
            ROW_DESC.2,
            ROW_DESC.3,
        );
        lc::assert_wrapping_check_fits_in_every_catalog(
            "settings-explorer-integration-enabled",
            ROW_CHECK.2,
            ROW_CHECK.3,
        );
    }

    /// No two controls of the panel overlap.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&ROWS);
    }

    /// The rows are stacked from top to bottom in creation order (= Tab order) and fit inside the
    /// panel. The count is matched against `EXPLORER_IDS`.
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        assert_eq!(
            ROWS.len(),
            EXPLORER_IDS.len(),
            "the row table and the font targets disagree (a control was added to only one)"
        );

        let mut previous_bottom = 0;
        for (index, &(x, y, width, height)) in ROWS.iter().enumerate() {
            assert!(x >= 16, "row {index}: left edge inside the panel margin");
            assert!(width > 0 && height > 0, "row {index}: size is 0");
            assert!(
                y >= previous_bottom,
                "row {index}: y={y} overlaps the bottom edge {previous_bottom} of the previous row"
            );
            previous_bottom = previous_bottom.max(y + height);
        }
        assert!(
            previous_bottom <= CONTENT_BOTTOM,
            "the bottom edge {previous_bottom} exceeds the panel height {CONTENT_BOTTOM}"
        );
    }

    /// A test-only `ExplorerVerbRegistrar` that records `(on, label)` of every write.
    struct RecordingRegistrar {
        registered: Cell<bool>,
        calls: RefCell<Vec<(bool, String)>>,
    }

    impl RecordingRegistrar {
        fn new(initially_registered: bool) -> Rc<Self> {
            Rc::new(Self {
                registered: Cell::new(initially_registered),
                calls: RefCell::new(Vec::new()),
            })
        }
    }

    impl ExplorerVerbRegistrar for RecordingRegistrar {
        fn is_registered(&self) -> bool {
            self.registered.get()
        }

        fn set_registered(&self, on: bool, label: &str) -> Result<(), String> {
            self.registered.set(on);
            self.calls.borrow_mut().push((on, label.to_string()));
            Ok(())
        }
    }

    /// Lets the test side keep the `Rc` while `create_with` takes ownership of a `Box`.
    struct SharedRegistrar(Rc<RecordingRegistrar>);

    impl ExplorerVerbRegistrar for SharedRegistrar {
        fn is_registered(&self) -> bool {
            self.0.is_registered()
        }

        fn set_registered(&self, on: bool, label: &str) -> Result<(), String> {
            self.0.set_registered(on, label)
        }
    }

    fn boxed(registrar: &Rc<RecordingRegistrar>) -> Box<dyn ExplorerVerbRegistrar> {
        Box::new(SharedRegistrar(Rc::clone(registrar)))
    }

    fn set_check(host: &PanelHost, checked: bool) {
        unsafe {
            SendMessageW(
                host.control(ID_EXPLORER_CHECK),
                BM_SETCHECK,
                Some(WPARAM(if checked { BST_CHECKED } else { BST_UNCHECKED })),
                Some(LPARAM(0)),
            );
        }
    }

    fn check_state(host: &PanelHost) -> bool {
        ExplorerIntegrationPanel::is_checked(host.control(ID_EXPLORER_CHECK))
    }

    /// The box mirrors the registration state at the time the panel is opened.
    #[test]
    fn opening_reads_the_registration_state() {
        crate::tests::i18n::init_i18n();
        for registered in [true, false] {
            let host = PanelHost::visible();
            let registrar = RecordingRegistrar::new(registered);
            let _panel = create_with(host.container(), HFONT::default(), 96, boxed(&registrar))
                .expect("cannot create the Explorer integration panel");
            assert_eq!(check_state(&host), registered);
            assert!(
                registrar.calls.borrow().is_empty(),
                "opening must not write"
            );
        }
    }

    /// While checked the registration is rewritten on every OK (following a move of the exe);
    /// while cleared, every OK removes whatever is left.
    #[test]
    fn writing_back_rewrites_while_checked_and_removes_when_unchecked() {
        crate::tests::i18n::init_i18n();
        let label = crate::fl!("shell-context-menu-verb");

        // Opened as unregistered and left unchecked -> unregistering is still asked for. A
        // partial registration reads as unregistered, and gating the removal on "registered when
        // opened" left its entries in Explorer with no way to remove them (PR #2991 review).
        let host = PanelHost::visible();
        let registrar = RecordingRegistrar::new(false);
        let panel = create_with(host.container(), HFONT::default(), 96, boxed(&registrar))
            .expect("cannot create the Explorer integration panel");
        panel.after_save(&Config::default());
        assert_eq!(*registrar.calls.borrow(), vec![(false, label.clone())]);

        // Checked -> written on each OK, with the localized label.
        set_check(&host, true);
        panel.after_save(&Config::default());
        panel.after_save(&Config::default());
        assert_eq!(
            *registrar.calls.borrow(),
            vec![
                (false, label.clone()),
                (true, label.clone()),
                (true, label.clone())
            ]
        );

        // Opened registered and then cleared -> removed.
        let host2 = PanelHost::visible();
        let registrar2 = RecordingRegistrar::new(true);
        let panel2 = create_with(host2.container(), HFONT::default(), 96, boxed(&registrar2))
            .expect("cannot create the Explorer integration panel");
        set_check(&host2, false);
        panel2.after_save(&Config::default());
        assert_eq!(registrar2.calls.borrow().len(), 1);
        assert!(!registrar2.calls.borrow()[0].0);
        assert!(!registrar2.is_registered());
    }

    /// `write_to_config` runs on a timer to detect changes, so it must not touch the registry.
    #[test]
    fn write_to_config_does_not_touch_the_registration() {
        crate::tests::i18n::init_i18n();
        let host = PanelHost::visible();
        let registrar = RecordingRegistrar::new(false);
        let panel = create_with(host.container(), HFONT::default(), 96, boxed(&registrar))
            .expect("cannot create the Explorer integration panel");
        set_check(&host, true);
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        panel.write_to_config(&mut config);
        assert!(registrar.calls.borrow().is_empty());
    }

    #[test]
    fn after_save_registers_and_rebaselines() {
        crate::tests::i18n::init_i18n();
        let host = PanelHost::visible();
        let registrar = RecordingRegistrar::new(false);
        let panel = create_with(host.container(), HFONT::default(), 96, boxed(&registrar))
            .expect("cannot create the Explorer integration panel");
        assert!(!panel.has_unsaved_changes());
        set_check(&host, true);
        assert!(panel.has_unsaved_changes());
        panel.after_save(&Config::default());
        assert_eq!(registrar.calls.borrow().len(), 1);
        assert!(registrar.calls.borrow()[0].0);
        assert!(!panel.has_unsaved_changes());
        set_check(&host, false);
        assert!(panel.has_unsaved_changes());
    }

    /// The description quotes the menu label as it is registered, in every catalog. Fails when one
    /// of them is reworded without the other.
    #[test]
    fn description_quotes_the_menu_label() {
        fn value(text: &str, key: &str) -> Option<String> {
            let prefix = format!("{key} =");
            text.lines()
                .find_map(|l| l.strip_prefix(&prefix))
                .map(|v| v.trim().to_string())
        }

        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/i18n");
        let mut checked = 0;
        for entry in std::fs::read_dir(&dir).expect("cannot read assets/i18n") {
            let path = entry
                .expect("cannot read an entry")
                .path()
                .join("nextfiler.ftl");
            if !path.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("cannot read the catalog");
            let label = value(&text, "shell-context-menu-verb")
                .unwrap_or_else(|| panic!("{}: missing shell-context-menu-verb", path.display()));
            let description = value(&text, "settings-explorer-integration-description")
                .unwrap_or_else(|| {
                    panic!(
                        "{}: missing settings-explorer-integration-description",
                        path.display()
                    )
                });
            assert!(
                description.contains(&label),
                "{}: the description does not contain the menu label {label:?}",
                path.display()
            );
            checked += 1;
        }
        assert!(checked >= 2, "the catalogs were not enumerated");
    }
}
