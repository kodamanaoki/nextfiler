//! Automatic launch at Windows sign-in (startup registration, #1441).
//!
//! Writes the absolute path of the executable, quoted, to the value `NextFiler` of
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, and appends [`TRAY_SWITCH`] (#2191; with a
//! config where tray minimization takes effect, no window is shown at sign-in, and if it is already
//! running nothing happens). **It is not held in config; the presence of this registry value is the
//! truth** — the settings panel (M3) reads and writes it directly through here.
//!
//! A registered value is rewritten with the current executable each time OK is pressed in the
//! settings panel (#1441), so an old value without the switch is brought up to date there too.
//!
//! The disabled state in Task Manager's "Startup apps" (the mark on the `StartupApproved` side) is
//! not looked at here. Only whether the value itself exists is handled.

use std::path::Path;

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;

use super::registry::RegKey;
use super::single_instance::TRAY_SWITCH;

/// Where the startup registration is written (under `HKCU`).
pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// The name of the value to register.
pub const VALUE_NAME: &str = "NextFiler";

/// The command line written to the `Run` value. The path may contain spaces, so it is enclosed in
/// quotes, and [`TRAY_SWITCH`] tells that this is a launch at sign-in (#2191).
pub fn run_command_line(exe: &Path) -> String {
    format!("\"{}\" {TRAY_SWITCH}", exe.display())
}

/// An abstraction over reading and writing the startup registration. It is cut out into a trait so
/// that the settings panel can be swapped out in tests.
pub trait StartupRegistrar {
    /// Whether it is currently registered.
    fn is_registered(&self) -> bool;
    /// Registers / unregisters.
    fn set_registered(&self, on: bool) -> Result<(), String>;
}

/// The implementation that handles the value `NextFiler` of `HKCU\...\Run`.
pub struct RunKeyRegistrar {
    subkey: String,
}

impl RunKeyRegistrar {
    /// Creates an instance that handles the real startup registration destination ([`RUN_SUBKEY`]).
    pub fn new() -> Self {
        Self::at(RUN_SUBKEY)
    }

    /// Creates an instance with the subkey swapped out (for tests; **limited to under HKCU**).
    pub fn at(subkey: impl Into<String>) -> Self {
        Self {
            subkey: subkey.into(),
        }
    }
}

impl Default for RunKeyRegistrar {
    fn default() -> Self {
        Self::new()
    }
}

impl StartupRegistrar for RunKeyRegistrar {
    fn is_registered(&self) -> bool {
        RegKey::open(HKEY_CURRENT_USER, &self.subkey)
            .map(|key| key.value_exists(VALUE_NAME))
            .unwrap_or(false)
    }

    fn set_registered(&self, on: bool) -> Result<(), String> {
        if on {
            let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
            let command_line = run_command_line(&exe);
            let key = RegKey::open_for_write(HKEY_CURRENT_USER, &self.subkey)
                .map_err(|e| format!("failed to open/create {}: {e:?}", self.subkey))?;
            key.set_string(VALUE_NAME, &command_line)
        } else {
            // Unregistering does not create the key (creating it and then deleting the value is
            // wasteful, and in #2698 it was also one side of the race between tests creating and
            // deleting a parent key). A failure other than the key being missing (access denied,
            // etc.) is returned as a failure — the old implementation treated anything that could
            // not be opened as success uniformly, and even if the autostart that was supposed to be
            // removed remained, the settings panel said nothing.
            match RegKey::open_existing_for_write(HKEY_CURRENT_USER, &self.subkey) {
                Ok(key) => key.delete_value(VALUE_NAME),
                // If the key itself is missing, the value is "absent" too, so unregistering is a
                // success.
                Err(e) if e == ERROR_FILE_NOT_FOUND => Ok(()),
                Err(e) => Err(format!("failed to open {}: {e:?}", self.subkey)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::registry::test_keys::{Cleanup, create_subkey};

    // The test-only keys and their race-safe creation and cleanup (#2698) are shared with the
    // Explorer verb tests in `registry::test_keys`. They **never touch the real [`RUN_SUBKEY`]**.
    fn unique_test_subkey() -> String {
        crate::infrastructure::registry::test_keys::unique_subkey("StartupRegistration")
    }

    /// `--tray` is appended after the quoted exe (#2191). If the switch drops, it goes back to the
    /// form of #1441, where a window comes to the front at every sign-in.
    #[test]
    fn run_command_line_quotes_the_exe_and_appends_the_tray_switch() {
        let exe = Path::new(r"C:\Program Files\NextFiler\nextfiler.exe");
        assert_eq!(
            run_command_line(exe),
            "\"C:\\Program Files\\NextFiler\\nextfiler.exe\" --tray"
        );
    }

    #[test]
    fn registering_writes_and_unregistering_removes_the_run_value() {
        let subkey = unique_test_subkey();
        let _cleanup = Cleanup::new(&subkey);
        create_subkey(&subkey);
        let registrar = RunKeyRegistrar::at(subkey.clone());

        assert!(!registrar.is_registered());

        registrar
            .set_registered(true)
            .expect("registration should succeed");
        assert!(registrar.is_registered());

        let expected = run_command_line(&std::env::current_exe().unwrap());
        let written = RegKey::open(HKEY_CURRENT_USER, &subkey)
            .expect("subkey should exist after registering")
            .read_string(VALUE_NAME)
            .expect("value should be readable");
        assert_eq!(written, expected);

        registrar
            .set_registered(false)
            .expect("unregistration should succeed");
        assert!(!registrar.is_registered());
    }

    #[test]
    fn unregistering_an_absent_value_is_ok() {
        let subkey = unique_test_subkey();
        let _cleanup = Cleanup::new(&subkey);
        create_subkey(&subkey);
        let registrar = RunKeyRegistrar::at(subkey);

        assert!(registrar.set_registered(false).is_ok());
    }

    /// Unregistering when the key is missing succeeds and **does not create the key** (#2698). If
    /// it went back to `RegCreateKeyExW`, an empty key would be born at every unregistration, and
    /// in tests it would be one side of the race with the deletion of the parent key.
    #[test]
    fn unregistering_does_not_create_the_key() {
        let subkey = unique_test_subkey();
        let _cleanup = Cleanup::new(&subkey);
        let registrar = RunKeyRegistrar::at(subkey.clone());

        assert!(registrar.set_registered(false).is_ok());
        assert!(
            RegKey::open(HKEY_CURRENT_USER, &subkey).is_none(),
            "unregistering must not create {subkey}"
        );
    }
}
