//! "Open with NextFiler" in the Explorer context menu (#1398).
//!
//! A classic shell verb: `HKCU\Software\Classes\<class>\shell\NextFiler\command` holds a command
//! line that starts NextFiler with the clicked location as its argument. The single-instance IPC
//! (#487) hands that argument to the running window as a new tab, so **nothing has to be added on
//! the receiving side** — registering is the whole feature.
//!
//! # HKCU, not HKLM
//!
//! `HKCU\Software\Classes` applies to the current user only and **needs no elevation**. NextFiler
//! has no installer, so it has neither a way to write the all-users side (`HKLM`) nor anything that
//! would remove it again. Explorer reads the per-user verbs (measured on 2026-11-07; the earlier
//! measurement that said otherwise was taken from a process whose HKCU writes were virtualized by
//! an MSIX package, so they never reached Explorer).
//!
//! # The registry is the truth
//!
//! The state is not kept in `config.toml`: it is an OS registration, not an app setting, and
//! exporting settings to another machine (#1504) would carry a "registered" flag whose registration
//! (and executable path) does not exist there. The settings panel reads [`ExplorerVerbRegistrar::
//! is_registered`] each time it opens — the same rule as the startup registration (#1441).
//!
//! # Windows 11
//!
//! A classic verb does not appear in the short default menu of Windows 11; it is listed under the
//! full menu that "Show more options" opens. Appearing in the short menu needs an
//! `IExplorerCommand` handler and package identity, which this module does not do.

use std::path::Path;

use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};

use super::registry::{RegKey, delete_tree};

/// The class store the verb is written to (under `HKCU`).
pub const CLASSES_SUBKEY: &str = r"Software\Classes";

/// The verb's key name. **A key name, so it is not translated** (the label is the key's default
/// value).
pub const VERB: &str = "NextFiler";

/// One place the verb is registered.
struct Target {
    /// The class under the class store.
    class: &'static str,
    /// The substitution parameter written into the command line.
    argument: &'static str,
}

/// Folders, the empty area of a folder, and drives.
///
/// **The parameter differs by target.** Right-clicking an item (`Directory` / `Drive`) names that
/// item with `%1`. Right-clicking the empty area of a folder (`Directory\Background`) has no
/// selected item, so `%1` is empty there and the folder being shown is `%V`.
const TARGETS: [Target; 3] = [
    Target {
        class: "Directory",
        argument: "%1",
    },
    Target {
        class: r"Directory\Background",
        argument: "%V",
    },
    Target {
        class: "Drive",
        argument: "%1",
    },
];

/// The command line written to the `command` key.
///
/// Both the executable and the parameter are quoted, since either can contain spaces. **The shell
/// does not escape what it substitutes for `%1` / `%V`**, so a drive root arrives as `"C:\"`, which
/// `CommandLineToArgvW` reads as `C:"`. Leaving the parameter unquoted would split every path with
/// a space instead, which is far more common; the broken trailing separator is repaired on the
/// receiving side (`single_instance::repair_shell_quoted_paths`, #1641).
pub(crate) fn command_line(exe: &str, argument: &str) -> String {
    format!("\"{exe}\" \"{argument}\"")
}

/// The `Icon` value: "file,index". The path can contain `,`, so it is quoted.
fn icon_value(exe: &str) -> String {
    format!("\"{exe}\",0")
}

/// The executable path as a string that can be written to the registry.
///
/// `to_string_lossy` turns units it cannot represent into `U+FFFD`, so whether that happened is
/// checked (the same hole as #1563). Writing the replaced path would register a command line that
/// cannot start anything, behind a menu entry that looks fine until it is clicked.
fn exe_string(exe: &Path) -> Result<String, String> {
    let text = exe.to_string_lossy().into_owned();
    if Path::new(&text) != exe {
        return Err(format!(
            "the executable path cannot be written as text: {}",
            exe.display()
        ));
    }
    Ok(text)
}

/// Reads and writes the registration. A trait so that the settings panel can be tested with a
/// recording implementation (the panel's tests must not depend on the development machine's
/// registry).
pub trait ExplorerVerbRegistrar {
    /// Whether all three targets carry a command.
    fn is_registered(&self) -> bool;
    /// Registers with the current executable and `label`, or unregisters.
    fn set_registered(&self, on: bool, label: &str) -> Result<(), String>;
}

/// The implementation that writes `HKCU\<classes>\<class>\shell\NextFiler`.
pub struct HkcuVerbRegistrar {
    classes: String,
    /// Whether a change is announced to the shell. Only the real class store does; a test's
    /// private branch is nothing Explorer looks at.
    notifies_shell: bool,
}

impl HkcuVerbRegistrar {
    /// The real class store ([`CLASSES_SUBKEY`]).
    pub fn new() -> Self {
        Self {
            classes: CLASSES_SUBKEY.to_string(),
            notifies_shell: true,
        }
    }

    /// A registrar writing below `classes` instead (for tests; **limited to under HKCU**).
    #[cfg(test)]
    fn at(classes: impl Into<String>) -> Self {
        Self {
            classes: classes.into(),
            notifies_shell: false,
        }
    }

    fn verb_key(&self, class: &str) -> String {
        format!(r"{}\{class}\shell\{VERB}", self.classes)
    }

    fn command_key(&self, class: &str) -> String {
        format!(r"{}\command", self.verb_key(class))
    }

    /// Writes the three targets, overwriting what is there (which is how a moved executable is
    /// repaired). Returns **whether anything actually changed**: the settings panel rewrites on
    /// every OK while checked, and a notification to the whole shell must not follow an OK that
    /// changed nothing.
    ///
    /// A failure midway does not roll back what was written. A partial registration reads as
    /// unregistered and is overwritten by the next registration; rolling back would stack more
    /// deletions on top of a state that is already failing.
    fn register(&self, exe: &Path, label: &str) -> Result<bool, String> {
        let exe = exe_string(exe)?;
        let icon = icon_value(&exe);
        let mut changed = false;
        for target in &TARGETS {
            let verb_path = self.verb_key(target.class);
            let command_path = self.command_key(target.class);
            let command = command_line(&exe, target.argument);

            let same = RegKey::open(HKEY_CURRENT_USER, &verb_path).is_some_and(|key| {
                key.read_string("").as_deref() == Some(label)
                    && key.read_string("Icon").as_deref() == Some(icon.as_str())
            }) && RegKey::open(HKEY_CURRENT_USER, &command_path)
                .and_then(|key| key.read_string(""))
                .as_deref()
                == Some(command.as_str());
            if same {
                continue;
            }
            changed = true;

            // The command first and the label last: a failure midway then leaves no entry that is
            // shown in the menu but starts nothing.
            RegKey::open_for_write(HKEY_CURRENT_USER, &command_path)
                .map_err(|e| format!("failed to open/create {command_path}: {e:?}"))?
                .set_string("", &command)?;
            let key = RegKey::open_for_write(HKEY_CURRENT_USER, &verb_path)
                .map_err(|e| format!("failed to open/create {verb_path}: {e:?}"))?;
            key.set_string("Icon", &icon)?;
            key.set_string("", label)?;
        }
        Ok(changed)
    }

    /// Removes the verb from the three targets. Not being registered is a success. Returns whether
    /// anything was removed.
    ///
    /// Only the verb keys are removed. The `shell` keys above them may have been created by the
    /// registration, but they are shared with other apps' verbs, and an empty one adds nothing to
    /// the menu.
    fn unregister(&self) -> Result<bool, String> {
        let mut changed = false;
        for target in &TARGETS {
            let path = self.verb_key(target.class);
            if RegKey::open(HKEY_CURRENT_USER, &path).is_none() {
                continue;
            }
            changed = true;
            delete_tree(HKEY_CURRENT_USER, &path)
                .map_err(|e| format!("failed to delete {path}: {e:?}"))?;
        }
        Ok(changed)
    }
}

impl Default for HkcuVerbRegistrar {
    fn default() -> Self {
        Self::new()
    }
}

impl ExplorerVerbRegistrar for HkcuVerbRegistrar {
    /// **A partial registration reads as unregistered.** If one missing target still read as
    /// registered, the panel would show a checked box that OK never repairs (unchecking removes it,
    /// re-checking finds it "already registered").
    fn is_registered(&self) -> bool {
        TARGETS.iter().all(|target| {
            RegKey::open(HKEY_CURRENT_USER, &self.command_key(target.class))
                .and_then(|key| key.read_string(""))
                .is_some()
        })
    }

    fn set_registered(&self, on: bool, label: &str) -> Result<(), String> {
        let changed = if on {
            let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
            self.register(&exe, label)?
        } else {
            self.unregister()?
        };
        // Without the notification a running Explorer may keep its old menu until the next
        // sign-in. It goes to the whole shell, so only an actual change sends it.
        if changed && self.notifies_shell {
            unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::registry::test_keys::{Cleanup, create_subkey, unique_subkey};

    /// A registrar on a private branch under `Software\NextFiler\Tests`, removed when the guard
    /// drops. **It never writes to the real class store**: a test that did would put the entry in
    /// the development machine's Explorer menu while it runs.
    fn test_registrar() -> (HkcuVerbRegistrar, Cleanup) {
        let subkey = unique_subkey("ExplorerVerb");
        let cleanup = Cleanup::new(&subkey);
        create_subkey(&subkey);
        (HkcuVerbRegistrar::at(subkey), cleanup)
    }

    fn read(subkey: &str, name: &str) -> Option<String> {
        RegKey::open(HKEY_CURRENT_USER, subkey)?.read_string(name)
    }

    const EXE: &str = r"C:\Program Files\NextFiler\nextfiler.exe";

    /// Register → read → unregister. One missing piece means the entry does not appear, appears
    /// but starts nothing, or cannot be removed.
    #[test]
    fn register_writes_all_targets_and_unregister_removes_them() {
        let (registrar, _cleanup) = test_registrar();
        assert!(!registrar.is_registered());

        assert!(
            registrar
                .register(Path::new(EXE), "Open with NextFiler")
                .unwrap()
        );
        assert!(registrar.is_registered());
        for target in &TARGETS {
            let verb = registrar.verb_key(target.class);
            assert_eq!(
                read(&verb, "").as_deref(),
                Some("Open with NextFiler"),
                "{}: label",
                target.class
            );
            assert_eq!(
                read(&verb, "Icon").as_deref(),
                Some(format!("\"{EXE}\",0").as_str()),
                "{}: icon",
                target.class
            );
            assert_eq!(
                read(&registrar.command_key(target.class), "").as_deref(),
                Some(format!("\"{EXE}\" \"{}\"", target.argument).as_str()),
                "{}: command line",
                target.class
            );
        }

        assert!(registrar.unregister().unwrap());
        assert!(!registrar.is_registered());
        for target in &TARGETS {
            assert!(
                RegKey::open(HKEY_CURRENT_USER, &registrar.verb_key(target.class)).is_none(),
                "{}: the verb key is left",
                target.class
            );
        }
    }

    /// **Only the empty area of a folder uses `%V`.** With `%1` there, the argument is empty and
    /// NextFiler starts without the folder that was right-clicked.
    #[test]
    fn background_target_uses_the_view_parameter() {
        let arguments: Vec<(&str, &str)> = TARGETS.iter().map(|t| (t.class, t.argument)).collect();
        assert_eq!(
            arguments,
            vec![
                ("Directory", "%1"),
                (r"Directory\Background", "%V"),
                ("Drive", "%1"),
            ]
        );
    }

    /// A registration missing one target reads as unregistered, and registering again fills it.
    #[test]
    fn partial_registration_reads_as_unregistered() {
        let (registrar, _cleanup) = test_registrar();
        registrar.register(Path::new(EXE), "Open").unwrap();
        delete_tree(HKEY_CURRENT_USER, &registrar.verb_key("Drive")).unwrap();

        assert!(!registrar.is_registered(), "two of three is not registered");
        assert!(
            registrar.register(Path::new(EXE), "Open").unwrap(),
            "filling the gap is a change"
        );
        assert!(registrar.is_registered());
    }

    /// Registering again with another executable overwrites the command line — the repair after
    /// the executable was moved.
    #[test]
    fn register_overwrites_a_stale_executable_path() {
        let (registrar, _cleanup) = test_registrar();
        registrar
            .register(Path::new(r"C:\old\nextfiler.exe"), "Open")
            .unwrap();
        registrar
            .register(Path::new(r"D:\new\nextfiler.exe"), "Open")
            .unwrap();
        assert_eq!(
            read(&registrar.command_key("Directory"), "").as_deref(),
            Some(r#""D:\new\nextfiler.exe" "%1""#)
        );
    }

    /// **Writing the same values again reports no change**, so an OK that changed nothing sends no
    /// notification to the shell. A different executable or label is a change.
    #[test]
    fn rewriting_the_same_values_reports_no_change() {
        let (registrar, _cleanup) = test_registrar();
        let exe = Path::new(r"C:\app\nextfiler.exe");
        assert!(registrar.register(exe, "Open").unwrap(), "the first write");
        assert!(!registrar.register(exe, "Open").unwrap(), "the same values");
        assert!(
            registrar
                .register(Path::new(r"D:\app\nextfiler.exe"), "Open")
                .unwrap(),
            "a moved executable"
        );
        assert!(
            registrar
                .register(Path::new(r"D:\app\nextfiler.exe"), "Öffnen")
                .unwrap(),
            "another language's label"
        );
    }

    /// Unregistering a partial registration removes what is left. The panel reads it as
    /// unregistered and opens unchecked, so this is the only way its entries leave Explorer
    /// (PR #2991 review).
    #[test]
    fn unregistering_a_partial_registration_removes_what_is_left() {
        let (registrar, _cleanup) = test_registrar();
        registrar.register(Path::new(EXE), "Open").unwrap();
        delete_tree(HKEY_CURRENT_USER, &registrar.verb_key("Drive")).unwrap();
        assert!(!registrar.is_registered());

        assert!(registrar.unregister().unwrap(), "two keys were left");
        for target in &TARGETS {
            assert!(
                RegKey::open(HKEY_CURRENT_USER, &registrar.verb_key(target.class)).is_none(),
                "{}: left behind",
                target.class
            );
        }
    }

    /// Unregistering what was never registered succeeds, reports no change and **creates no key**
    /// (the same rule as the startup registration, #2698).
    #[test]
    fn unregistering_when_absent_creates_nothing() {
        let (registrar, _cleanup) = test_registrar();
        assert!(!registrar.unregister().unwrap());
        for target in &TARGETS {
            assert!(
                RegKey::open(HKEY_CURRENT_USER, &registrar.verb_key(target.class)).is_none(),
                "{}: a key was created by unregistering",
                target.class
            );
        }
    }

    /// An executable path that cannot be written as text is refused instead of registering a
    /// command line that starts nothing.
    #[test]
    fn unrepresentable_executable_path_is_rejected() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        // A lone surrogate, which `to_string_lossy` turns into U+FFFD.
        let broken = OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800, 0x2E, 0x65, 0x78, 0x65]);
        assert!(exe_string(Path::new(&broken)).is_err());

        let (registrar, _cleanup) = test_registrar();
        assert!(registrar.register(Path::new(&broken), "Open").is_err());
        assert!(!registrar.is_registered());
    }

    /// The real registrar writes to `HKCU\Software\Classes`. Anywhere else, the registration
    /// succeeds and Explorer never sees it — and since the tests use a private branch, nothing
    /// else would notice.
    #[test]
    fn production_subkeys_are_under_the_user_class_store() {
        let registrar = HkcuVerbRegistrar::new();
        assert!(registrar.notifies_shell);
        assert_eq!(
            registrar.verb_key("Directory"),
            r"Software\Classes\Directory\shell\NextFiler"
        );
        assert_eq!(
            registrar.command_key(r"Directory\Background"),
            r"Software\Classes\Directory\Background\shell\NextFiler\command"
        );
        assert_eq!(
            registrar.command_key("Drive"),
            r"Software\Classes\Drive\shell\NextFiler\command"
        );
    }

    /// The icon is "path,index", and the quotes keep a `,` in the path from ending it.
    #[test]
    fn icon_value_quotes_the_path() {
        assert_eq!(
            icon_value(r"C:\a,b\nextfiler.exe"),
            r#""C:\a,b\nextfiler.exe",0"#
        );
    }
}
