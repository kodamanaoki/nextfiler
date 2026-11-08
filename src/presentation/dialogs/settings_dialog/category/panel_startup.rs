//! The "General > Startup" panel (#1472). Where to open at startup, and resident operation
//! (#1441).
//!
//! It has a three-way radio ("Restore the previous session" / "Open a fixed folder" / "Open
//! Home"), and an input field and a "Browse..." button for the fixed folder. The meaning of the
//! values and how the default is fallen back to are held solely by
//! [`AppConfig::startup_location`](crate::domain::config::AppConfig::startup_location); this is
//! only a gateway that writes out the spelling.
//!
//! Resident operation has three fields — automatic launch at Windows sign-in (reads and writes the
//! registry directly through [`StartupRegistrar`]), storing in the tray (`[resident] tray`), and
//! the global hotkey for bringing the window to the front (`[resident] hotkey`, through the hotkey
//! control and
//! [`validate_global_hotkey`](crate::presentation::keyboard::global_hotkey::validate_global_hotkey)).
//! Only the startup registration holds no value in the config. On OK, **whenever it is checked**
//! it is rewritten with the path of the current exe (it looks only at whether a value exists, so
//! an old path from before the exe was moved is not left as it is), and the value is removed only
//! when the check is cleared.

use std::cell::Cell;

use windows::Win32::Foundation::HWND;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::SystemServices::SS_LEFT;
use windows::Win32::UI::Controls::{
    HKCOMB_NONE, HKCOMB_S, HKM_GETHOTKEY, HKM_SETHOTKEY, HKM_SETRULES, HOTKEY_CLASSW, HOTKEYF_ALT,
    HOTKEYF_CONTROL, ICC_HOTKEY_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, EN_CHANGE, ES_AUTOHSCROLL, GetWindowTextLengthW,
    GetWindowTextW, SendMessageW, SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, STARTUP_LOCATION_FOLDER, STARTUP_LOCATION_HOME, STARTUP_LOCATION_RESTORE,
    StartupLocation,
};
use crate::infrastructure::startup_registration::{RunKeyRegistrar, StartupRegistrar};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::keyboard::binding::parse::format_chord;
use crate::presentation::keyboard::global_hotkey::{
    HotkeyRejection, from_hotkey_control, to_hotkey_control, validate_global_hotkey,
};

use crate::presentation::dialogs::settings_dialog::layout::{
    BROWSE_FIELD_W, BROWSE_W, BROWSE_X, CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// The control ids are divided into a band of 100 per panel (the 1600s are in use). This is a
// **panel that forwards `WM_COMMAND` to the dialog itself**, so unless the ids are unique across
// the whole dialog, the panel scan of `DialogState::on_command` grabs the id of another panel.
pub const ID_STARTUP_LABEL: i32 = 1700;
pub const ID_STARTUP_RADIO_RESTORE: i32 = 1701;
pub const ID_STARTUP_RADIO_FOLDER: i32 = 1702;
pub const ID_STARTUP_RADIO_HOME: i32 = 1703;
pub const ID_STARTUP_FOLDER_EDIT: i32 = 1704;
pub const ID_STARTUP_BTN_BROWSE: i32 = 1705;
pub const ID_STARTUP_REGISTER_CHECK: i32 = 1706;
pub const ID_STARTUP_TRAY_CHECK: i32 = 1707;
pub const ID_STARTUP_HOTKEY_LABEL: i32 = 1708;
pub const ID_STARTUP_HOTKEY: i32 = 1709;
pub const ID_STARTUP_HOTKEY_STATUS: i32 = 1710;

// The rectangles of the rows (at 96 dpi, `(x, y, width, height)`). **`create` and `reposition`
// look only at this table** (the same style as `panel_layout.rs` / `panel_theme.rs`; if the
// coordinates were written in both, whoever added a row would fix only one of them and the panel
// would break on a DPI change).
const ROW_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 20);
const ROW_RESTORE: (i32, i32, i32, i32) = (CONTENT_X, 36, CONTENT_W, 24);
const ROW_FOLDER: (i32, i32, i32, i32) = (CONTENT_X, 64, CONTENT_W, 24);
const ROW_HOME: (i32, i32, i32, i32) = (CONTENT_X, 92, CONTENT_W, 24);
// The input field of the fixed folder is indented one level so that it is clear which radio it
// belongs to. The right edge (CONTENT_RIGHT) is aligned with the input field of the viewer panel.
const ROW_FOLDER_EDIT: (i32, i32, i32, i32) = (36, 124, BROWSE_FIELD_W - 20, 24);
const ROW_BROWSE: (i32, i32, i32, i32) = (BROWSE_X, 124, BROWSE_W, 24);
// The five rows of resident operation (#1441). They continue below `ROW_BROWSE` (y=124, h=24).
const ROW_REGISTER: (i32, i32, i32, i32) = (CONTENT_X, 164, CONTENT_W, 24);
// The tray check box is two rows high (its German text wraps), and the status line below the
// hotkey field is four rows high (the longest message needs four in German).
const ROW_TRAY: (i32, i32, i32, i32) = (CONTENT_X, 192, CONTENT_W, 44);
const ROW_HOTKEY_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 248, CONTENT_W, 20);
const ROW_HOTKEY: (i32, i32, i32, i32) = (36, 272, 200, 24);
const ROW_HOTKEY_STATUS: (i32, i32, i32, i32) = (36, 302, CONTENT_W - 20, 80);

/// The rectangles of the rows in creation order. `reposition` pairs it with
/// [`StartupPanel::controls_in_row_order`] as an **array of the same length**, so adding to only
/// one of them does not compile.
const ROWS: [(i32, i32, i32, i32); 11] = [
    ROW_LABEL,
    ROW_RESTORE,
    ROW_FOLDER,
    ROW_HOME,
    ROW_FOLDER_EDIT,
    ROW_BROWSE,
    ROW_REGISTER,
    ROW_TRAY,
    ROW_HOTKEY_LABEL,
    ROW_HOTKEY,
    ROW_HOTKEY_STATUS,
];

/// The targets for applying the font. Labels are included (otherwise the dialog's font is not
/// applied and they stay in the system default look). The count is matched against `ROWS`.
const STARTUP_IDS: [i32; 11] = [
    ID_STARTUP_LABEL,
    ID_STARTUP_RADIO_RESTORE,
    ID_STARTUP_RADIO_FOLDER,
    ID_STARTUP_RADIO_HOME,
    ID_STARTUP_FOLDER_EDIT,
    ID_STARTUP_BTN_BROWSE,
    ID_STARTUP_REGISTER_CHECK,
    ID_STARTUP_TRAY_CHECK,
    ID_STARTUP_HOTKEY_LABEL,
    ID_STARTUP_HOTKEY,
    ID_STARTUP_HOTKEY_STATUS,
];

const BS_AUTORADIOBUTTON: u32 = 0x0009;
// A check box that may wrap: `BS_MULTILINE` lets the text take a second line, and `BS_TOP` keeps
// the first line at the top of the rectangle.
const BS_MULTILINE: u32 = 0x2000;
const BS_TOP: u32 = 0x0400;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The panel of the Startup category.
pub struct StartupPanel {
    container: HWND,
    label: HWND,
    restore: HWND,
    folder: HWND,
    home: HWND,
    folder_edit: HWND,
    browse: HWND,
    register_check: HWND,
    tray_check: HWND,
    hotkey_label: HWND,
    hotkey: HWND,
    hotkey_status: HWND,
    registrar: Box<dyn StartupRegistrar>,
    /// The registration state as of opening, or as of the last successful `after_save`. Used to
    /// decide "cleared" (registered → unchecked) and as the baseline of `has_unsaved_changes`.
    registered: Cell<bool>,
}

/// Creates the controls of the Startup panel (through [`RunKeyRegistrar`], which reads and writes
/// the real registry).
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    create_with(
        parent,
        h_font,
        dpi,
        config,
        Box::new(RunKeyRegistrar::new()),
    )
}

/// Creates the controls of the Startup panel. `registrar` is replaced with a recording
/// implementation in tests (the tests do not call [`create`], which reads the real registry —
/// even just reading makes the result change with the `Run` value on the development machine).
pub fn create_with(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
    registrar: Box<dyn StartupRegistrar>,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let radio_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON);

    let label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-startup-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(ROW_LABEL.0, ROW_LABEL.1, ROW_LABEL.2, ROW_LABEL.3)
        .id(ID_STARTUP_LABEL)
        .build()?;

    // The three radios must be **contiguous in the z order** (`GetNextDlgGroupItem` walks the z
    // order). If an input field were put in between, the group would be cut there and the arrow
    // keys would not reach "Open Home".
    let restore = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-startup-restore"))
        .style(radio_style)
        .rect(ROW_RESTORE.0, ROW_RESTORE.1, ROW_RESTORE.2, ROW_RESTORE.3)
        .id(ID_STARTUP_RADIO_RESTORE)
        .build()?;

    let folder = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-startup-folder"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(ROW_FOLDER.0, ROW_FOLDER.1, ROW_FOLDER.2, ROW_FOLDER.3)
        .id(ID_STARTUP_RADIO_FOLDER)
        .build()?;

    let home = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-startup-home"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(ROW_HOME.0, ROW_HOME.1, ROW_HOME.2, ROW_HOME.3)
        .id(ID_STARTUP_RADIO_HOME)
        .build()?;

    // The radio group is closed here — `ControlBuilder` adds `WS_GROUP` by default, so there is
    // nothing to write in order to close it (#1697).
    let folder_edit = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(config.window.startup_folder.as_deref().unwrap_or_default())
        // ES_AUTOHSCROLL: lets a long path be entered and shown with horizontal scrolling.
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(
            ROW_FOLDER_EDIT.0,
            ROW_FOLDER_EDIT.1,
            ROW_FOLDER_EDIT.2,
            ROW_FOLDER_EDIT.3,
        )
        .id(ID_STARTUP_FOLDER_EDIT)
        .build()?;

    let browse = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-startup-browse"))
        .rect(ROW_BROWSE.0, ROW_BROWSE.1, ROW_BROWSE.2, ROW_BROWSE.3)
        .id(ID_STARTUP_BTN_BROWSE)
        .build()?;

    // The registry is read only once, when opening (so that the initial check and the baseline for
    // "did it change" are the same value).
    let registered_at_open = registrar.is_registered();
    let register_check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-startup-register-check"))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WINDOW_STYLE(BS_AUTOCHECKBOX as u32)
                | WINDOW_STYLE(BS_MULTILINE)
                | WINDOW_STYLE(BS_TOP),
        )
        .rect(
            ROW_REGISTER.0,
            ROW_REGISTER.1,
            ROW_REGISTER.2,
            ROW_REGISTER.3,
        )
        .id(ID_STARTUP_REGISTER_CHECK)
        .build()?;
    unsafe {
        SendMessageW(
            register_check,
            BM_SETCHECK,
            Some(WPARAM(if registered_at_open {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            })),
            Some(LPARAM(0)),
        );
    }

    let tray_check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-startup-tray-check"))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WINDOW_STYLE(BS_AUTOCHECKBOX as u32)
                | WINDOW_STYLE(BS_MULTILINE)
                | WINDOW_STYLE(BS_TOP),
        )
        .rect(ROW_TRAY.0, ROW_TRAY.1, ROW_TRAY.2, ROW_TRAY.3)
        .id(ID_STARTUP_TRAY_CHECK)
        .build()?;
    unsafe {
        SendMessageW(
            tray_check,
            BM_SETCHECK,
            Some(WPARAM(if config.tray_enabled() {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            })),
            Some(LPARAM(0)),
        );
    }

    let hotkey_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-startup-hotkey-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            ROW_HOTKEY_LABEL.0,
            ROW_HOTKEY_LABEL.1,
            ROW_HOTKEY_LABEL.2,
            ROW_HOTKEY_LABEL.3,
        )
        .id(ID_STARTUP_HOTKEY_LABEL)
        .build()?;

    // `msctls_hotkey32` fails to be created unless it is explicitly registered with
    // `InitCommonControlsEx` (a separate slot from `ICC_LISTVIEW_CLASSES` and the like; it is used
    // newly by the hotkey control of #1441).
    unsafe {
        let icce = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_HOTKEY_CLASS,
        };
        let _ = InitCommonControlsEx(&icce);
    }
    let hotkey = ControlBuilder::new(parent, dpi)
        .class(HOTKEY_CLASSW)
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER)
        .rect(ROW_HOTKEY.0, ROW_HOTKEY.1, ROW_HOTKEY.2, ROW_HOTKEY.3)
        .id(ID_STARTUP_HOTKEY)
        .build()?;
    unsafe {
        // No modifier and Shift alone are disallowed, and when pressed they are replaced with
        // `Ctrl+Alt` (this shows, at the point of input too, the same "at least one modifier key"
        // constraint as `[keybindings]`).
        SendMessageW(
            hotkey,
            HKM_SETRULES,
            Some(WPARAM((HKCOMB_NONE | HKCOMB_S) as usize)),
            Some(LPARAM((HOTKEYF_CONTROL | HOTKEYF_ALT) as isize)),
        );
    }
    if let Some(chord) = config
        .global_hotkey()
        .and_then(|s| crate::presentation::keyboard::global_hotkey::parse_global_hotkey(s).ok())
    {
        unsafe {
            SendMessageW(
                hotkey,
                HKM_SETHOTKEY,
                Some(WPARAM(to_hotkey_control(chord) as usize)),
                Some(LPARAM(0)),
            );
        }
    }

    let hotkey_status = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-startup-hotkey-note"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_LEFT.0))
        .rect(
            ROW_HOTKEY_STATUS.0,
            ROW_HOTKEY_STATUS.1,
            ROW_HOTKEY_STATUS.2,
            ROW_HOTKEY_STATUS.3,
        )
        .id(ID_STARTUP_HOTKEY_STATUS)
        .build()?;

    // The initial selection is looked up from `startup_location()`. **Unset, an unknown value and
    // a `"folder"` with no destination all fall to the "Restore the previous session" side**, and
    // how they fall is held in one place, the accessor.
    let selected = match config.startup_location() {
        StartupLocation::Restore => ID_STARTUP_RADIO_RESTORE,
        StartupLocation::Folder(_) => ID_STARTUP_RADIO_FOLDER,
        StartupLocation::Home => ID_STARTUP_RADIO_HOME,
    };
    unsafe {
        for (hwnd, id) in [
            (restore, ID_STARTUP_RADIO_RESTORE),
            (folder, ID_STARTUP_RADIO_FOLDER),
            (home, ID_STARTUP_RADIO_HOME),
        ] {
            let check = if id == selected {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            };
            SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
        }
    }
    set_folder_controls_enabled(folder_edit, browse, selected == ID_STARTUP_RADIO_FOLDER);

    DialogHelper::apply_font_to_controls(parent, &STARTUP_IDS, h_font);

    Ok(Box::new(StartupPanel {
        container: parent,
        label,
        restore,
        folder,
        home,
        folder_edit,
        browse,
        register_check,
        tray_check,
        hotkey_label,
        hotkey,
        hotkey_status,
        registrar,
        registered: Cell::new(registered_at_open),
    }))
}

impl StartupPanel {
    /// The controls in creation order, in 1:1 correspondence with `ROWS`.
    ///
    /// The length is fixed to be the same as `ROWS`, so adding a row and fixing only one of them
    /// does not compile (with a `zip`, the tail would silently be dropped).
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.label,
            self.restore,
            self.folder,
            self.home,
            self.folder_edit,
            self.browse,
            self.register_check,
            self.tray_check,
            self.hotkey_label,
            self.hotkey,
            self.hotkey_status,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }

    /// Reads the current value of the hotkey control and replaces the text of the status label
    /// with the result of the validation.
    fn refresh_hotkey_status(&self) {
        let word = unsafe {
            SendMessageW(self.hotkey, HKM_GETHOTKEY, Some(WPARAM(0)), Some(LPARAM(0))).0 as u16
        };
        let text: Vec<u16> = hotkey_status_text(word)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = SetWindowTextW(self.hotkey_status, windows::core::PCWSTR(text.as_ptr()));
        }
    }
}

/// A pure function that decides the text to put in the status label from the word of the hotkey
/// control (the return value of `HKM_GETHOTKEY`). No input and a chord that passes the validation
/// get the ordinary explanation, and a chord that fails the validation gets a warning by reason.
fn hotkey_status_text(word: u16) -> String {
    match from_hotkey_control(word) {
        None => crate::fl!("settings-startup-hotkey-note"),
        Some(chord) => match validate_global_hotkey(chord) {
            Ok(()) => crate::fl!("settings-startup-hotkey-note"),
            Err(HotkeyRejection::NoModifier) => {
                crate::fl!("settings-startup-hotkey-invalid-modifier")
            }
            Err(HotkeyRejection::Reserved) => {
                crate::fl!("settings-startup-hotkey-invalid-reserved")
            }
            // The hotkey control also accepts keys that cannot be written to the config (numpad,
            // OEM symbols).
            Err(HotkeyRejection::Unparsable(_)) => {
                crate::fl!("settings-startup-hotkey-invalid-key")
            }
        },
    }
}

impl SettingsPanel for StartupPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // **The default side (restore) is also written out explicitly.** If it were not, the old
        // value would remain when going back from the fixed folder, and a switch that was meant to
        // take effect would not (the same reason as #1261 / #1712).
        config.window.startup_location = Some(
            if Self::is_checked(self.home) {
                STARTUP_LOCATION_HOME
            } else if Self::is_checked(self.folder) {
                STARTUP_LOCATION_FOLDER
            } else {
                STARTUP_LOCATION_RESTORE
            }
            .to_string(),
        );
        // The input field is written out **regardless of the mode**. If it were erased when
        // switching to restore or Home, the folder would have to be specified again every time the
        // user went back to the fixed folder (`startup_location()` does not look at this value
        // unless the mode is `"folder"`, so it has no effect even if it remains).
        config.window.startup_folder = Some(read_edit(self.folder_edit));

        // **The default side (off) is also written explicitly** (the same reason as the startup
        // location above).
        let resident = config.resident.get_or_insert_with(Default::default);
        resident.tray = Some(Self::is_checked(self.tray_check));

        let word = unsafe {
            SendMessageW(self.hotkey, HKM_GETHOTKEY, Some(WPARAM(0)), Some(LPARAM(0))).0 as u16
        };
        resident.hotkey = from_hotkey_control(word)
            .filter(|&chord| validate_global_hotkey(chord).is_ok())
            .map(format_chord);
    }

    fn has_unsaved_changes(&self) -> bool {
        Self::is_checked(self.register_check) != self.registered.get()
    }

    fn after_save(&self, _saved: &Config) {
        // The startup registration. **Whenever it is checked**, it is rewritten with the path of
        // the current exe — `is_registered` looks only at whether a value exists, so after the exe
        // was moved (portable operation, a change of the build location) the old path remains
        // unless it is rewritten, and nothing happens at sign-in while the panel keeps showing
        // "registered". The write is a single value of this app under HKCU and is cheap. When it is
        // cleared, the value is removed only if it was registered as of the last open / save (if
        // there was none to begin with, it is not touched).
        let checked = Self::is_checked(self.register_check);
        let write = checked || self.registered.get();
        if !write {
            return;
        }
        match self.registrar.set_registered(checked) {
            Ok(()) => self.registered.set(checked),
            Err(e) => {
                log::error!("Failed to change the startup registration: {e}");
                DialogHelper::show_error_message(
                    self.container,
                    &crate::fl!("dialog-settings-title"),
                    &crate::fl!("settings-startup-register-failed", message = e),
                );
            }
        }
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            // The coordinates come from the same table as `create` (`ROWS`).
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
        DialogHelper::apply_font_to_controls(self.container, &STARTUP_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, code: u32) -> bool {
        match id {
            ID_STARTUP_BTN_BROWSE => {
                if let Some(path) = DialogHelper::browse_for_folder(window) {
                    let text: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
                    unsafe {
                        let _ =
                            SetWindowTextW(self.folder_edit, windows::core::PCWSTR(text.as_ptr()));
                    }
                }
                true
            }
            // Looked up again each time a radio is pressed. If it were hard-wired by the id of the
            // radio that was pressed, it would drift from the actual check state when the group is
            // moved through with the keyboard (`WM_COMMAND` arrives but the press means something
            // different).
            ID_STARTUP_RADIO_RESTORE | ID_STARTUP_RADIO_FOLDER | ID_STARTUP_RADIO_HOME => {
                set_folder_controls_enabled(
                    self.folder_edit,
                    self.browse,
                    Self::is_checked(self.folder),
                );
                true
            }
            ID_STARTUP_HOTKEY if code == EN_CHANGE => {
                self.refresh_hotkey_status();
                true
            }
            _ => false,
        }
    }
}

/// Aligns the enabled/disabled state of the fixed folder's input field and "Browse..." with
/// whether that mode is selected.
///
/// It is called from both `create` and `on_command`. With only one of them, it would be "out of
/// step only right after opening" (or the reverse).
fn set_folder_controls_enabled(folder_edit: HWND, browse: HWND, enabled: bool) {
    unsafe {
        let _ = EnableWindow(folder_edit, enabled);
        let _ = EnableWindow(browse, enabled);
    }
}

/// The current value of an input field (leading and trailing spaces dropped).
fn read_edit(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
            .trim()
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
    use crate::presentation::keyboard::binding::Chord;
    use std::rc::Rc;
    use windows::Win32::UI::WindowsAndMessaging::BN_CLICKED;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_line_fits_in_every_catalog("settings-startup-label", ROW_LABEL.2, 0);
        lc::assert_check_fits_in_every_catalog("settings-startup-restore", ROW_RESTORE.2);
        lc::assert_check_fits_in_every_catalog("settings-startup-folder", ROW_FOLDER.2);
        lc::assert_check_fits_in_every_catalog("settings-startup-home", ROW_HOME.2);
        lc::assert_button_fits_in_every_catalog("settings-startup-browse", ROW_BROWSE.2);
        lc::assert_check_fits_in_every_catalog("settings-startup-register-check", ROW_REGISTER.2);
        lc::assert_wrapping_check_fits_in_every_catalog(
            "settings-startup-tray-check",
            ROW_TRAY.2,
            ROW_TRAY.3,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-startup-hotkey-label",
            ROW_HOTKEY_LABEL.2,
            0,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-startup-hotkey-note",
            ROW_HOTKEY_STATUS.2,
            ROW_HOTKEY_STATUS.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-startup-hotkey-invalid-modifier",
            ROW_HOTKEY_STATUS.2,
            ROW_HOTKEY_STATUS.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-startup-hotkey-invalid-reserved",
            ROW_HOTKEY_STATUS.2,
            ROW_HOTKEY_STATUS.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-startup-hotkey-invalid-key",
            ROW_HOTKEY_STATUS.2,
            ROW_HOTKEY_STATUS.3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            ROW_LABEL,
            ROW_RESTORE,
            ROW_FOLDER,
            ROW_HOME,
            ROW_FOLDER_EDIT,
            ROW_BROWSE,
            ROW_REGISTER,
            ROW_TRAY,
            ROW_HOTKEY_LABEL,
            ROW_HOTKEY,
            ROW_HOTKEY_STATUS,
        ]);
    }
    use crate::domain::config::{ResidentConfig, WindowConfig};
    use std::cell::{Cell, RefCell};
    use windows::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, VK_E, VK_F9, VK_F12};

    fn config_with(startup_location: Option<&str>, startup_folder: Option<&str>) -> Config {
        Config {
            window: WindowConfig {
                startup_location: startup_location.map(str::to_string),
                startup_folder: startup_folder.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn config_with_resident(tray: Option<bool>, hotkey: Option<&str>) -> Config {
        Config {
            resident: Some(ResidentConfig {
                tray,
                hotkey: hotkey.map(str::to_string),
            }),
            ..Default::default()
        }
    }

    /// A test-only `StartupRegistrar` that only records the writer of the startup registration.
    struct RecordingRegistrar {
        registered: Cell<bool>,
        calls: RefCell<Vec<bool>>,
    }

    impl RecordingRegistrar {
        fn new(initially_registered: bool) -> Rc<Self> {
            Rc::new(Self {
                registered: Cell::new(initially_registered),
                calls: RefCell::new(Vec::new()),
            })
        }
    }

    impl StartupRegistrar for RecordingRegistrar {
        fn is_registered(&self) -> bool {
            self.registered.get()
        }

        fn set_registered(&self, on: bool) -> Result<(), String> {
            self.registered.set(on);
            self.calls.borrow_mut().push(on);
            Ok(())
        }
    }

    /// Makes `RecordingRegistrar` into a `Box<dyn StartupRegistrar>` that can be passed to
    /// `create_with`. The `Rc` is shared so that the test side can read the same instance too, and
    /// the `Box` is the form of ownership that the signature of `create_with` requires.
    struct SharedRegistrar(Rc<RecordingRegistrar>);

    impl StartupRegistrar for SharedRegistrar {
        fn is_registered(&self) -> bool {
            self.0.is_registered()
        }

        fn set_registered(&self, on: bool) -> Result<(), String> {
            self.0.set_registered(on)
        }
    }

    fn boxed(registrar: &Rc<RecordingRegistrar>) -> Box<dyn StartupRegistrar> {
        Box::new(SharedRegistrar(Rc::clone(registrar)))
    }

    /// The rows do not overlap, are stacked from top to bottom in creation order, and fit inside
    /// the panel (the same type as #1505).
    ///
    /// The creation order is the Tab order as it is (the main loop has no `IsDialogMessage`, and
    /// the order is the z order), so **unless y increases monotonically, Tab jumps up and down the
    /// screen**. The count is matched against `STARTUP_IDS`, so it also fails if a control is added
    /// and forgotten in `ROWS`.
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        assert_eq!(
            ROWS.len(),
            STARTUP_IDS.len(),
            "the row table and the font targets disagree (a control was added to only one)"
        );

        let mut previous_bottom = 0;
        for (index, &(x, y, width, height)) in ROWS.iter().enumerate() {
            assert!(x >= 16, "row {index}: left edge inside the panel margin");
            assert!(width > 0 && height > 0, "row {index}: size is 0");
            // The input field and "Browse..." sit on the same row, so overlap is allowed only for
            // a row whose bottom edge is the same.
            assert!(
                y >= previous_bottom || y + height == previous_bottom,
                "row {index}: y={y} overlaps the bottom edge {previous_bottom} of the previous row \
                 (creation order = Tab order, so when inserting, move the rest down)"
            );
            previous_bottom = previous_bottom.max(y + height);
        }
        assert!(
            previous_bottom <= CONTENT_BOTTOM,
            "the bottom edge {previous_bottom} exceeds the panel height {CONTENT_BOTTOM}"
        );
    }

    /// The input field and "Browse..." sit side by side and do not overlap (the vertical check of
    /// `ROWS` alone does not show this).
    #[test]
    fn the_folder_edit_and_browse_button_sit_side_by_side() {
        assert_eq!(ROW_FOLDER_EDIT.1, ROW_BROWSE.1, "they sit on the same row");
        assert!(
            ROW_FOLDER_EDIT.0 + ROW_FOLDER_EDIT.2 <= ROW_BROWSE.0,
            "the input field cuts into the button"
        );
    }

    /// #1681 / #1697: The radios form one group, and Tab goes across the group to the next
    /// control.
    ///
    /// What it measures is the same two functions that `IsDialogMessageW` uses to decide where Tab
    /// and the arrow keys go. **Putting the input field between the radios cuts the group**, so it
    /// checks that "Open Home" can be reached with the arrow keys.
    #[test]
    fn the_startup_radios_form_one_group_reachable_by_tab() {
        let host = PanelHost::visible();
        // Open with the fixed folder (`GetNextDlgTabItem` skips the input field unless it is
        // enabled).
        create_with(
            host.container(),
            HFONT::default(),
            96,
            &config_with(Some(STARTUP_LOCATION_FOLDER), Some("D:\\work")),
            boxed(&RecordingRegistrar::new(false)),
        )
        .expect("cannot create the startup panel");

        let restore = host.control(ID_STARTUP_RADIO_RESTORE);
        let folder = host.control(ID_STARTUP_RADIO_FOLDER);
        let home = host.control(ID_STARTUP_RADIO_HOME);
        let edit = host.control(ID_STARTUP_FOLDER_EDIT);

        // Tab stops at **the selected radio**. `BM_SETCHECK` moves the `WS_TABSTOP` of an auto
        // radio to the selected one, so it arrives at the current selection (the fixed folder),
        // not at the head of the group (restore).
        assert_eq!(
            host.next_tab_item(host.start()),
            folder,
            "Tab does not reach the panel's radio group"
        );
        assert_eq!(
            host.next_tab_item(folder),
            edit,
            "Tab goes across the radio group to the input field (the rest of the group is skipped)"
        );

        assert_eq!(
            host.next_group_item(restore),
            folder,
            "the arrow key does not move to the second one"
        );
        assert_eq!(
            host.next_group_item(folder),
            home,
            "the arrow key does not move to the third one (the input field cuts the group)"
        );
        assert_eq!(
            host.next_group_item(home),
            restore,
            "does not wrap from the end of the group to the start (it extends to the input field)"
        );
    }

    /// When opened with restore or Home, Tab skips the disabled input field and "Browse..."
    /// (`GetNextDlgTabItem` does not stop on a disabled control). The caret does not stop on a
    /// field that has no effect, so the disabling also works correctly for keyboard operation.
    #[test]
    fn tab_skips_the_folder_controls_while_they_are_disabled() {
        let host = PanelHost::visible();
        create_with(
            host.container(),
            HFONT::default(),
            96,
            &Config::default(),
            boxed(&RecordingRegistrar::new(false)),
        )
        .expect("cannot create the startup panel");

        let next = host.next_tab_item(host.control(ID_STARTUP_RADIO_RESTORE));
        assert_ne!(next, host.control(ID_STARTUP_FOLDER_EDIT));
        assert_ne!(next, host.control(ID_STARTUP_BTN_BROWSE));
    }

    /// An unset config opens on "Restore the previous session", and the input field of the fixed
    /// folder is disabled.
    #[test]
    fn an_unset_config_opens_on_restore_with_the_folder_controls_disabled() {
        let host = PanelHost::visible();
        create_with(
            host.container(),
            HFONT::default(),
            96,
            &Config::default(),
            boxed(&RecordingRegistrar::new(false)),
        )
        .expect("cannot create the startup panel");

        assert!(StartupPanel::is_checked(
            host.control(ID_STARTUP_RADIO_RESTORE)
        ));
        assert!(!StartupPanel::is_checked(
            host.control(ID_STARTUP_RADIO_FOLDER)
        ));
        assert!(!StartupPanel::is_checked(
            host.control(ID_STARTUP_RADIO_HOME)
        ));
        assert!(
            !unsafe { IsWindowEnabled(host.control(ID_STARTUP_FOLDER_EDIT)) }.as_bool(),
            "the fixed folder's input field is enabled in restore mode"
        );
        assert!(!unsafe { IsWindowEnabled(host.control(ID_STARTUP_BTN_BROWSE)) }.as_bool());
    }

    /// The saved mode decides the initial selection of the radios, and the input field is enabled
    /// only for the fixed folder.
    #[test]
    fn the_saved_mode_decides_the_initial_selection() {
        let cases = [
            (STARTUP_LOCATION_RESTORE, ID_STARTUP_RADIO_RESTORE, false),
            (STARTUP_LOCATION_FOLDER, ID_STARTUP_RADIO_FOLDER, true),
            (STARTUP_LOCATION_HOME, ID_STARTUP_RADIO_HOME, false),
        ];
        for (location, expected, folder_enabled) in cases {
            let host = PanelHost::visible();
            create_with(
                host.container(),
                HFONT::default(),
                96,
                &config_with(Some(location), Some("D:\\work")),
                boxed(&RecordingRegistrar::new(false)),
            )
            .expect("cannot create the startup panel");

            for id in [
                ID_STARTUP_RADIO_RESTORE,
                ID_STARTUP_RADIO_FOLDER,
                ID_STARTUP_RADIO_HOME,
            ] {
                assert_eq!(
                    StartupPanel::is_checked(host.control(id)),
                    id == expected,
                    "{location}: selection state of id={id}"
                );
            }
            assert_eq!(
                unsafe { IsWindowEnabled(host.control(ID_STARTUP_FOLDER_EDIT)) }.as_bool(),
                folder_enabled,
                "{location}: enabled state of the input field"
            );
        }
    }

    /// A config that is "Open a fixed folder" but has an empty destination opens with **the restore
    /// side** selected. This checks that the screen does not disagree with how the accessor
    /// (`startup_location()`) falls.
    #[test]
    fn a_folder_mode_without_a_destination_opens_on_restore() {
        let host = PanelHost::visible();
        create_with(
            host.container(),
            HFONT::default(),
            96,
            &config_with(Some(STARTUP_LOCATION_FOLDER), Some("   ")),
            boxed(&RecordingRegistrar::new(false)),
        )
        .expect("cannot create the startup panel");

        assert!(StartupPanel::is_checked(
            host.control(ID_STARTUP_RADIO_RESTORE)
        ));
        assert!(!StartupPanel::is_checked(
            host.control(ID_STARTUP_RADIO_FOLDER)
        ));
    }

    /// Pressing a radio makes the enabled/disabled state of the input field follow (the wiring of
    /// `on_command`).
    #[test]
    fn switching_the_mode_toggles_the_folder_controls() {
        let host = PanelHost::visible();
        let panel = create_with(
            host.container(),
            HFONT::default(),
            96,
            &Config::default(),
            boxed(&RecordingRegistrar::new(false)),
        )
        .expect("cannot create the startup panel");

        let folder = host.control(ID_STARTUP_RADIO_FOLDER);
        let restore = host.control(ID_STARTUP_RADIO_RESTORE);
        let edit = host.control(ID_STARTUP_FOLDER_EDIT);

        // The automatic selection of `BS_AUTORADIOBUTTON` happens only on user input, so the same
        // state as a press is created directly, and then only the notification is sent.
        unsafe {
            SendMessageW(
                folder,
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED)),
                Some(LPARAM(0)),
            );
            SendMessageW(
                restore,
                BM_SETCHECK,
                Some(WPARAM(BST_UNCHECKED)),
                Some(LPARAM(0)),
            );
        }
        assert!(panel.on_command(host.container(), ID_STARTUP_RADIO_FOLDER, BN_CLICKED));
        assert!(
            unsafe { IsWindowEnabled(edit) }.as_bool(),
            "the input field stays disabled even after choosing the fixed folder"
        );

        unsafe {
            SendMessageW(
                folder,
                BM_SETCHECK,
                Some(WPARAM(BST_UNCHECKED)),
                Some(LPARAM(0)),
            );
            SendMessageW(
                restore,
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED)),
                Some(LPARAM(0)),
            );
        }
        assert!(panel.on_command(host.container(), ID_STARTUP_RADIO_RESTORE, BN_CLICKED));
        assert!(
            !unsafe { IsWindowEnabled(edit) }.as_bool(),
            "the input field stays enabled even after going back to restore"
        );
    }

    /// On OK, **the selected mode is always written out**. If the default side were not written,
    /// the old value would remain when going back from the fixed folder to restore and the switch
    /// would have no effect (the same form as #1261 / #1712).
    #[test]
    fn writing_back_always_records_the_selected_mode() {
        let host = PanelHost::visible();
        let panel = create_with(
            host.container(),
            HFONT::default(),
            96,
            &config_with(Some(STARTUP_LOCATION_FOLDER), Some("D:\\work")),
            boxed(&RecordingRegistrar::new(false)),
        )
        .expect("cannot create the startup panel");

        // Write out with the fixed folder as it is.
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(
            config.startup_location(),
            StartupLocation::Folder("D:\\work")
        );

        // Going back to restore replaces the spelling with "restore" too (the key does not
        // disappear).
        unsafe {
            SendMessageW(
                host.control(ID_STARTUP_RADIO_FOLDER),
                BM_SETCHECK,
                Some(WPARAM(BST_UNCHECKED)),
                Some(LPARAM(0)),
            );
            SendMessageW(
                host.control(ID_STARTUP_RADIO_RESTORE),
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED)),
                Some(LPARAM(0)),
            );
        }
        let mut config = config_with(Some(STARTUP_LOCATION_FOLDER), Some("D:\\work"));
        panel.write_to_config(&mut config);
        assert_eq!(
            config.window.startup_location.as_deref(),
            Some(STARTUP_LOCATION_RESTORE)
        );
        assert_eq!(config.startup_location(), StartupLocation::Restore);
        // The destination is not erased. Even after a detour to restore or Home, it does not have
        // to be specified again when going back.
        assert_eq!(config.window.startup_folder.as_deref(), Some("D:\\work"));
    }

    /// Opened with an unset config and an unregistered registrar, all three fields of resident
    /// operation are off.
    #[test]
    fn an_unset_config_leaves_resident_controls_off() {
        crate::tests::i18n::init_i18n();
        let host = PanelHost::visible();
        create_with(
            host.container(),
            HFONT::default(),
            96,
            &Config::default(),
            boxed(&RecordingRegistrar::new(false)),
        )
        .expect("cannot create the startup panel");

        assert!(!StartupPanel::is_checked(
            host.control(ID_STARTUP_REGISTER_CHECK)
        ));
        assert!(!StartupPanel::is_checked(
            host.control(ID_STARTUP_TRAY_CHECK)
        ));
        let word = unsafe {
            SendMessageW(
                host.control(ID_STARTUP_HOTKEY),
                HKM_GETHOTKEY,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0
        };
        assert_eq!(word, 0, "the hotkey control that should be empty");
        assert_eq!(
            read_edit(host.control(ID_STARTUP_HOTKEY_STATUS)),
            crate::fl!("settings-startup-hotkey-note")
        );
    }

    /// The check boxes and the hotkey control are initialized from the saved `[resident]` values.
    #[test]
    fn saved_resident_values_seed_the_controls() {
        let host = PanelHost::visible();
        create_with(
            host.container(),
            HFONT::default(),
            96,
            &config_with_resident(Some(true), Some("Ctrl+Alt+F12")),
            boxed(&RecordingRegistrar::new(true)),
        )
        .expect("cannot create the startup panel");

        assert!(StartupPanel::is_checked(
            host.control(ID_STARTUP_REGISTER_CHECK)
        ));
        assert!(StartupPanel::is_checked(
            host.control(ID_STARTUP_TRAY_CHECK)
        ));

        let word = unsafe {
            SendMessageW(
                host.control(ID_STARTUP_HOTKEY),
                HKM_GETHOTKEY,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0 as u16
        };
        assert_eq!(word & 0xFF, VK_F12.0, "the low byte is the virtual key");
        let flags = (word >> 8) as u32;
        assert_eq!(
            flags & (HOTKEYF_CONTROL | HOTKEYF_ALT),
            HOTKEYF_CONTROL | HOTKEYF_ALT,
            "Ctrl / Alt are set in the high byte"
        );
    }

    /// The tray check and the value of the hotkey control are written back by `write_to_config`.
    /// Writing after setting the tray back to off gives `resident.tray == Some(false)` (the key
    /// does not disappear).
    #[test]
    fn writing_back_records_tray_and_hotkey() {
        let host = PanelHost::visible();
        let panel = create_with(
            host.container(),
            HFONT::default(),
            96,
            &Config::default(),
            boxed(&RecordingRegistrar::new(false)),
        )
        .expect("cannot create the startup panel");

        unsafe {
            SendMessageW(
                host.control(ID_STARTUP_TRAY_CHECK),
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED)),
                Some(LPARAM(0)),
            );
        }
        let ctrl_shift_f9 = Chord {
            key: VK_F9.0,
            ctrl: true,
            shift: true,
            alt: false,
        };
        unsafe {
            SendMessageW(
                host.control(ID_STARTUP_HOTKEY),
                HKM_SETHOTKEY,
                Some(WPARAM(to_hotkey_control(ctrl_shift_f9) as usize)),
                Some(LPARAM(0)),
            );
        }

        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert!(config.tray_enabled());
        assert_eq!(config.global_hotkey(), Some("Ctrl+Shift+F9"));
        assert_eq!(config.resident.as_ref().and_then(|r| r.tray), Some(true));

        unsafe {
            SendMessageW(
                host.control(ID_STARTUP_TRAY_CHECK),
                BM_SETCHECK,
                Some(WPARAM(BST_UNCHECKED)),
                Some(LPARAM(0)),
            );
        }
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(
            config.resident.as_ref().and_then(|r| r.tray),
            Some(false),
            "after going back to off, resident.tray becomes Some(false), not removed with its key"
        );
    }

    /// A chord that fails the validation is not written out (`None`), and the status label changes
    /// to the text for that reason.
    #[test]
    fn an_invalid_hotkey_is_dropped_and_reported() {
        crate::tests::i18n::init_i18n();
        let host = PanelHost::visible();
        let panel = create_with(
            host.container(),
            HFONT::default(),
            96,
            &Config::default(),
            boxed(&RecordingRegistrar::new(false)),
        )
        .expect("cannot create the startup panel");

        // `Ctrl`+letter is not reserved by default (#2585), so the representative of a reserved
        // chord is `Ctrl+Shift`+letter (reverse search).
        let ctrl_shift_e = Chord {
            key: VK_E.0,
            ctrl: true,
            shift: true,
            alt: false,
        };
        unsafe {
            SendMessageW(
                host.control(ID_STARTUP_HOTKEY),
                HKM_SETHOTKEY,
                Some(WPARAM(to_hotkey_control(ctrl_shift_e) as usize)),
                Some(LPARAM(0)),
            );
        }
        assert!(panel.on_command(host.container(), ID_STARTUP_HOTKEY, EN_CHANGE));
        assert_eq!(
            read_edit(host.control(ID_STARTUP_HOTKEY_STATUS)),
            crate::fl!("settings-startup-hotkey-invalid-reserved")
        );

        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(config.global_hotkey(), None);

        let f12_alone = Chord {
            key: VK_F12.0,
            ctrl: false,
            shift: false,
            alt: false,
        };
        unsafe {
            SendMessageW(
                host.control(ID_STARTUP_HOTKEY),
                HKM_SETHOTKEY,
                Some(WPARAM(to_hotkey_control(f12_alone) as usize)),
                Some(LPARAM(0)),
            );
        }
        assert!(panel.on_command(host.container(), ID_STARTUP_HOTKEY, EN_CHANGE));
        assert_eq!(
            read_edit(host.control(ID_STARTUP_HOTKEY_STATUS)),
            crate::fl!("settings-startup-hotkey-invalid-modifier")
        );
    }

    /// The startup registration is rewritten every time while checked (following a move of the
    /// exe), and when cleared it is removed only if it was registered when opened. If it was absent
    /// to begin with and stays cleared, it is not touched.
    #[test]
    fn writing_back_rewrites_the_run_value_while_checked_and_removes_it_when_unchecked() {
        let host = PanelHost::visible();
        let registrar = RecordingRegistrar::new(false);
        let panel = create_with(
            host.container(),
            HFONT::default(),
            96,
            &Config::default(),
            boxed(&registrar),
        )
        .expect("cannot create the startup panel");

        // Save while unregistered -> not called.
        panel.after_save(&Config::default());
        assert!(registrar.calls.borrow().is_empty());

        // Check and write -> called once with true.
        unsafe {
            SendMessageW(
                host.control(ID_STARTUP_REGISTER_CHECK),
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED)),
                Some(LPARAM(0)),
            );
        }
        panel.after_save(&Config::default());
        assert_eq!(*registrar.calls.borrow(), vec![true]);
        // OK once more -> it is checked, so it writes **again** (an old path is not left).
        panel.after_save(&Config::default());
        assert_eq!(*registrar.calls.borrow(), vec![true, true]);

        // Open while registered and write without clearing the check -> rewrite with the current
        // path. Clear and write -> remove.
        let host2 = PanelHost::visible();
        let registrar2 = RecordingRegistrar::new(true);
        let panel2 = create_with(
            host2.container(),
            HFONT::default(),
            96,
            &Config::default(),
            boxed(&registrar2),
        )
        .expect("cannot create the startup panel");
        panel2.after_save(&Config::default());
        assert_eq!(*registrar2.calls.borrow(), vec![true]);
        unsafe {
            SendMessageW(
                host2.control(ID_STARTUP_REGISTER_CHECK),
                BM_SETCHECK,
                Some(WPARAM(BST_UNCHECKED)),
                Some(LPARAM(0)),
            );
        }
        panel2.after_save(&Config::default());
        assert_eq!(*registrar2.calls.borrow(), vec![true, false]);
        assert!(!registrar2.is_registered());
    }

    /// `write_to_config` runs on a timer to detect changes, so it must not touch the registry.
    #[test]
    fn write_to_config_does_not_touch_the_registration() {
        let host = PanelHost::visible();
        let registrar = RecordingRegistrar::new(false);
        let panel = create_with(
            host.container(),
            HFONT::default(),
            96,
            &Config::default(),
            boxed(&registrar),
        )
        .expect("cannot create the startup panel");
        unsafe {
            SendMessageW(
                host.control(ID_STARTUP_REGISTER_CHECK),
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED)),
                Some(LPARAM(0)),
            );
        }
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        panel.write_to_config(&mut config);
        assert!(registrar.calls.borrow().is_empty());
    }

    #[test]
    fn after_save_registers_and_rebaselines() {
        let host = PanelHost::visible();
        let registrar = RecordingRegistrar::new(false);
        let panel = create_with(
            host.container(),
            HFONT::default(),
            96,
            &Config::default(),
            boxed(&registrar),
        )
        .expect("cannot create the startup panel");
        let set_check = |state: usize| unsafe {
            SendMessageW(
                host.control(ID_STARTUP_REGISTER_CHECK),
                BM_SETCHECK,
                Some(WPARAM(state)),
                Some(LPARAM(0)),
            );
        };
        assert!(!panel.has_unsaved_changes());
        set_check(BST_CHECKED);
        assert!(panel.has_unsaved_changes());
        panel.after_save(&Config::default());
        assert_eq!(*registrar.calls.borrow(), vec![true]);
        assert!(!panel.has_unsaved_changes());
        set_check(BST_UNCHECKED);
        assert!(panel.has_unsaved_changes());
    }

    /// `hotkey_status_text` is a pure function and decides the text from the word alone.
    #[test]
    fn hotkey_status_text_follows_validation() {
        crate::tests::i18n::init_i18n();
        assert_eq!(
            hotkey_status_text(0),
            crate::fl!("settings-startup-hotkey-note")
        );

        // `Ctrl`+letter is not reserved by default (#2585), so the representative of a reserved
        // chord is `Ctrl+Shift`+letter (reverse search).
        let ctrl_shift_e = Chord {
            key: VK_E.0,
            ctrl: true,
            shift: true,
            alt: false,
        };
        assert_eq!(
            hotkey_status_text(to_hotkey_control(ctrl_shift_e)),
            crate::fl!("settings-startup-hotkey-invalid-reserved")
        );

        let f12_alone = Chord {
            key: VK_F12.0,
            ctrl: false,
            shift: false,
            alt: false,
        };
        assert_eq!(
            hotkey_status_text(to_hotkey_control(f12_alone)),
            crate::fl!("settings-startup-hotkey-invalid-modifier")
        );

        let ctrl_alt_f12 = Chord {
            key: VK_F12.0,
            ctrl: true,
            shift: false,
            alt: true,
        };
        assert_eq!(
            hotkey_status_text(to_hotkey_control(ctrl_alt_f12)),
            crate::fl!("settings-startup-hotkey-note")
        );

        // A key that the hotkey control accepts but that cannot be written to the config (numpad).
        let ctrl_alt_numpad0 = Chord {
            key: windows::Win32::UI::Input::KeyboardAndMouse::VK_NUMPAD0.0,
            ctrl: true,
            shift: false,
            alt: true,
        };
        assert_eq!(
            hotkey_status_text(to_hotkey_control(ctrl_alt_numpad0)),
            crate::fl!("settings-startup-hotkey-invalid-key")
        );
    }
}
