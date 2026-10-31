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
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::Foundation::ERROR_KEY_DELETED;
    use windows::Win32::System::Registry::RegDeleteKeyW;
    use windows::core::PCWSTR;

    /// An RAII guard that cleans up the subkey a test created, whether it succeeded or failed.
    /// **It never touches the real [`RUN_SUBKEY`]** (it targets only the test-only subkey).
    struct CleanupGuard(String);

    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            // Delete from the leaf up to the parents. If another test's leaf remains under a
            // parent, `RegDeleteKeyW` simply fails, and the side that deletes last cleans up the
            // parent that became empty (so `Software\NextFiler\Tests` is not left on the
            // development machine). Nothing above `TEST_ROOT` is deleted.
            let mut subkey = self.0.as_str();
            loop {
                let w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
                }
                match subkey.rsplit_once('\\') {
                    Some((parent, _)) if parent.starts_with(TEST_ROOT) => subkey = parent,
                    _ => break,
                }
            }
        }
    }

    /// The root of the test-only subkeys. The guard deletes up to here (`Software\NextFiler` is
    /// kept).
    const TEST_ROOT: &str = r"Software\NextFiler\Tests";

    /// Makes a test-only subkey name that does not collide even when run in parallel.
    fn unique_test_subkey() -> String {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        format!(
            r"{TEST_ROOT}\StartupRegistration\{}-{}",
            std::process::id(),
            n
        )
    }

    /// **Creates the leaf** of the test-only subkey. The shared parents (`Tests` /
    /// `StartupRegistration`) are deleted by the [`CleanupGuard`] of another test (whether run in
    /// parallel in the same process or by `cargo test` in another worktree) at the moment they
    /// become empty, so if a parent is deleted while the leaf is being created, `RegCreateKeyExW`
    /// fails with `ERROR_KEY_DELETED` (#2698). It retries only for that code. **Other codes fail
    /// without retrying** (retrying without telling them apart would swallow real failures).
    ///
    /// Once the leaf exists, a parent that has a subkey cannot be deleted by `RegDeleteKeyW`, so
    /// the later `set_registered` / `is_registered` do not run into this race.
    ///
    /// Each retry writes one line to standard error. Counting with `--nocapture` confirms how many
    /// times the gatekeeper actually worked (= how many times it would have failed without it).
    fn create_test_subkey(subkey: &str) {
        const MAX_ATTEMPTS: u32 = 100;
        for attempt in 1..=MAX_ATTEMPTS {
            match RegKey::open_for_write(HKEY_CURRENT_USER, subkey) {
                Ok(_) => return,
                Err(e) if e == ERROR_KEY_DELETED => {
                    eprintln!(
                        "create_test_subkey: ERROR_KEY_DELETED, retrying (attempt {attempt})"
                    );
                }
                Err(e) => panic!("failed to create test subkey {subkey}: {e:?}"),
            }
        }
        panic!("failed to create test subkey {subkey}: ERROR_KEY_DELETED {MAX_ATTEMPTS} times");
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
        let _cleanup = CleanupGuard(subkey.clone());
        create_test_subkey(&subkey);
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
        let _cleanup = CleanupGuard(subkey.clone());
        create_test_subkey(&subkey);
        let registrar = RunKeyRegistrar::at(subkey);

        assert!(registrar.set_registered(false).is_ok());
    }

    /// Unregistering when the key is missing succeeds and **does not create the key** (#2698). If
    /// it went back to `RegCreateKeyExW`, an empty key would be born at every unregistration, and
    /// in tests it would be one side of the race with the deletion of the parent key.
    #[test]
    fn unregistering_does_not_create_the_key() {
        let subkey = unique_test_subkey();
        let _cleanup = CleanupGuard(subkey.clone());
        let registrar = RunKeyRegistrar::at(subkey.clone());

        assert!(registrar.set_registered(false).is_ok());
        assert!(
            RegKey::open(HKEY_CURRENT_USER, &subkey).is_none(),
            "unregistering must not create {subkey}"
        );
    }
}
