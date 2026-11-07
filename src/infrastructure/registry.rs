//! A shared wrapper for reading and writing the Windows registry (#1071).
//!
//! A thin wrapper mainly for reading (writing is only for the limited uses below), which gathers
//! here the boilerplate of writing `RegOpenKeyExW` / `RegQueryValueExW` directly — repacking into
//! UTF-16, forgetting to close with `RegCloseKey`, and the two-step approach of "query the type and
//! size, then do the real read". When a value cannot be read or has the wrong type, it uniformly
//! returns `None`, so callers can write in the form "fall to the default if it cannot be read" (a
//! missing registry value is not abnormal).
//!
//! **The type of a value is always checked.** A registry value can be registered with any type, so
//! reading a `REG_BINARY` as UTF-16 on the assumption that it is `REG_SZ` would send a garbled
//! string straight to the screen or to CLSID resolution. Each `read_*` returns `None` without
//! reading if the type does not match the expected one.
//!
//! Writing is limited to **the app's own values and keys under HKCU** (startup registration, #1441;
//! the Explorer context-menu verb, #1398). It does not write to `HKLM` or to another app's keys.
//! [`RegKey::open`] for reading remains `KEY_READ` only as before, and where writing is needed,
//! [`RegKey::open_for_write`] (creates the key if missing) or [`RegKey::open_existing_for_write`]
//! (does not create it; for uses that only delete a value) is used separately. [`delete_tree`]
//! removes a key the app created, with its subkeys.

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, KEY_QUERY_VALUE, KEY_READ, KEY_SET_VALUE, REG_BINARY, REG_DWORD, REG_EXPAND_SZ,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW,
    RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{PCWSTR, PWSTR};

/// An RAII wrapper for `HKEY`. `Drop` closes it reliably (there are many early returns, so closing
/// by hand would leak).
pub struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

impl RegKey {
    /// Opens `root\subkey` read-only. `None` if it cannot be opened.
    pub fn open(root: HKEY, subkey: &str) -> Option<Self> {
        let w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let mut hkey = HKEY::default();
            RegOpenKeyExW(root, PCWSTR(w.as_ptr()), Some(0), KEY_READ, &mut hkey)
                .is_ok()
                .then_some(RegKey(hkey))
        }
    }

    /// Opens `root\subkey` for writing. Creates it if missing (`RegCreateKeyExW`).
    /// Use it **only for the app's own values under HKCU** (paired with [`Self::set_string`] /
    /// [`Self::delete_value`]). `KEY_QUERY_VALUE` is included too, so `read_string` and the like
    /// can also be used on the opened key.
    ///
    /// A failure is returned as the `WIN32_ERROR` as it is. If someone else deletes an
    /// intermediate parent key right after it was created, the result is `ERROR_KEY_DELETED`
    /// (#2698), so discarding the code would make the cause untraceable.
    pub fn open_for_write(root: HKEY, subkey: &str) -> Result<Self, WIN32_ERROR> {
        let w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let mut hkey = HKEY::default();
            let res = RegCreateKeyExW(
                root,
                PCWSTR(w.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE | KEY_QUERY_VALUE,
                None,
                &mut hkey,
                None,
            );
            if res.is_ok() {
                Ok(RegKey(hkey))
            } else {
                Err(res)
            }
        }
    }

    /// Opens `root\subkey` for writing. Unlike [`Self::open_for_write`] it **does not create the
    /// key** (for uses that only delete a value, avoiding the waste of creating a missing key and
    /// then deleting from it; #2698). If it is missing, `ERROR_FILE_NOT_FOUND`.
    pub fn open_existing_for_write(root: HKEY, subkey: &str) -> Result<Self, WIN32_ERROR> {
        let w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let mut hkey = HKEY::default();
            let res = RegOpenKeyExW(
                root,
                PCWSTR(w.as_ptr()),
                Some(0),
                KEY_SET_VALUE | KEY_QUERY_VALUE,
                &mut hkey,
            );
            if res.is_ok() {
                Ok(RegKey(hkey))
            } else {
                Err(res)
            }
        }
    }

    /// Writes a string as `REG_SZ`. On failure, returns a description string that includes the
    /// `WIN32_ERROR`.
    pub fn set_string(&self, name: &str, value: &str) -> Result<(), String> {
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let value_w: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes: Vec<u8> = value_w.iter().flat_map(|u| u.to_le_bytes()).collect();
        let result =
            unsafe { RegSetValueExW(self.0, PCWSTR(name_w.as_ptr()), None, REG_SZ, Some(&bytes)) };
        result
            .is_ok()
            .then_some(())
            .ok_or_else(|| format!("RegSetValueExW failed: {result:?}"))
    }

    /// Deletes a value. **`Ok(())` also when the value was not there to begin with** (because the
    /// goal is to "make it absent").
    pub fn delete_value(&self, name: &str) -> Result<(), String> {
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let result = unsafe { RegDeleteValueW(self.0, PCWSTR(name_w.as_ptr())) };
        if result.is_ok() || result == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("RegDeleteValueW failed: {result:?}"))
        }
    }

    /// Looks only at whether the value exists (the contents of `NullFile` / `Command` of `ShellNew`
    /// carry no meaning).
    pub fn value_exists(&self, name: &str) -> bool {
        self.query(name, None).is_some()
    }

    /// Reads `REG_SZ` / `REG_EXPAND_SZ` as a string. If `name` is an empty string, it is the key's
    /// default value.
    ///
    /// Leading and trailing whitespace is dropped, and if the result is an empty string it is
    /// `None` (so that the caller treats a value that exists but has no contents the same as "could
    /// not be read").
    pub fn read_string(&self, name: &str) -> Option<String> {
        let (ty, size) = self.query(name, None)?;
        if ty != REG_SZ && ty != REG_EXPAND_SZ {
            return None;
        }
        let mut buf = vec![0u8; size as usize + 2];
        let (_, read) = self.query(name, Some(&mut buf))?;
        let units: Vec<u16> = buf[..read as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
        let s = String::from_utf16_lossy(&units[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    /// Reads `REG_DWORD` as a `u32`. `None` if the type or the length does not match.
    ///
    /// `REG_DWORD` is fixed to little-endian (the same value as `REG_DWORD_LITTLE_ENDIAN`), so the
    /// byte sequence is assembled as it is with `from_le_bytes`.
    pub fn read_dword(&self, name: &str) -> Option<u32> {
        const LEN: usize = std::mem::size_of::<u32>();
        let (ty, size) = self.query(name, None)?;
        if ty != REG_DWORD || size as usize != LEN {
            return None;
        }
        let mut buf = [0u8; LEN];
        let (_, read) = self.query(name, Some(&mut buf[..]))?;
        (read as usize == LEN).then(|| u32::from_le_bytes(buf))
    }

    /// Reads `REG_BINARY` as a byte sequence.
    pub fn read_binary(&self, name: &str) -> Option<Vec<u8>> {
        let (ty, size) = self.query(name, None)?;
        if ty != REG_BINARY || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let (_, read) = self.query(name, Some(&mut buf))?;
        buf.truncate(read as usize);
        Some(buf)
    }

    /// The common part of `RegQueryValueExW`. If `buf` is `None`, only the type and size are
    /// queried.
    fn query(&self, name: &str, buf: Option<&mut [u8]>) -> Option<(REG_VALUE_TYPE, u32)> {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut ty = REG_VALUE_TYPE::default();
        let mut size = buf.as_ref().map_or(0, |b| b.len() as u32);
        let ptr = buf.map(|b| b.as_mut_ptr());
        unsafe {
            let res = RegQueryValueExW(
                self.0,
                PCWSTR(w.as_ptr()),
                None,
                Some(&mut ty),
                ptr,
                Some(&mut size),
            );
            (res == ERROR_SUCCESS).then_some((ty, size))
        }
    }
}

/// Enumerates the subkey names directly under `root\subkey`. Empty if it cannot be opened.
pub fn enum_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
    let Some(key) = RegKey::open(root, subkey) else {
        return Vec::new();
    };
    // The upper limit of a registry key name is 255 characters. Add room for the terminator and
    // loop with a fixed length.
    const NAME_MAX: usize = 256;
    let mut out = Vec::new();
    let mut index = 0u32;
    loop {
        let mut buf = [0u16; NAME_MAX];
        let mut len = NAME_MAX as u32;
        let res = unsafe {
            RegEnumKeyExW(
                key.0,
                index,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if res.is_err() {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
        index += 1;
    }
    out
}

/// Deletes `root\subkey` together with all of its subkeys and values (`RegDeleteTreeW`).
///
/// **A missing key is a success** (the goal is "make it absent", the same as
/// [`RegKey::delete_value`]). Only the app's own keys under HKCU are passed here; an empty
/// `subkey` is refused, because `RegDeleteTreeW` would then empty `root` itself.
pub fn delete_tree(root: HKEY, subkey: &str) -> Result<(), WIN32_ERROR> {
    if subkey.is_empty() {
        return Err(windows::Win32::Foundation::ERROR_INVALID_PARAMETER);
    }
    let w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let result = unsafe { RegDeleteTreeW(root, PCWSTR(w.as_ptr())) };
    if result.is_ok() || result == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(result)
    }
}

/// Test-only keys under `HKCU\Software\NextFiler\Tests`, shared by every test that writes to the
/// registry (startup registration, the Explorer verb).
///
/// Each test gets its own leaf, so tests running in parallel (in this process or in `cargo test`
/// of another worktree) never touch each other's values. The shared parents are removed by
/// whichever guard empties them last, so nothing is left on the development machine (#2698).
#[cfg(test)]
pub(crate) mod test_keys {
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows::Win32::Foundation::ERROR_KEY_DELETED;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyW};
    use windows::core::PCWSTR;

    use super::{RegKey, delete_tree};

    /// The root of the test-only subkeys. Guards delete up to here (`Software\NextFiler` is kept).
    pub(crate) const TEST_ROOT: &str = r"Software\NextFiler\Tests";

    /// A subkey name under [`TEST_ROOT`]`\<area>` that does not collide even when run in parallel.
    pub(crate) fn unique_subkey(area: &str) -> String {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        format!(r"{TEST_ROOT}\{area}\{}-{}", std::process::id(), n)
    }

    /// **Creates the leaf** of a test-only subkey. A shared parent can be deleted by another
    /// test's guard at the moment it becomes empty, so if that happens while the leaf is being
    /// created, `RegCreateKeyExW` fails with `ERROR_KEY_DELETED` (#2698). It retries only for that
    /// code; other codes fail at once (retrying without telling them apart would swallow real
    /// failures). Once the leaf exists its parents cannot be deleted, so later writes below it do
    /// not run into this race.
    pub(crate) fn create_subkey(subkey: &str) {
        const MAX_ATTEMPTS: u32 = 100;
        for attempt in 1..=MAX_ATTEMPTS {
            match RegKey::open_for_write(HKEY_CURRENT_USER, subkey) {
                Ok(_) => return,
                Err(e) if e == ERROR_KEY_DELETED => {
                    eprintln!("create_subkey: ERROR_KEY_DELETED, retrying (attempt {attempt})");
                }
                Err(e) => panic!("failed to create test subkey {subkey}: {e:?}"),
            }
        }
        panic!("failed to create test subkey {subkey}: ERROR_KEY_DELETED {MAX_ATTEMPTS} times");
    }

    /// An RAII guard that removes a test's subkey, whether the test passed or failed, and then the
    /// parents that became empty up to [`TEST_ROOT`]. **It refuses a subkey outside
    /// [`TEST_ROOT`]**, so a guard can never be pointed at a real key.
    pub(crate) struct Cleanup(String);

    impl Cleanup {
        pub(crate) fn new(subkey: &str) -> Self {
            assert!(
                subkey.starts_with(&format!(r"{TEST_ROOT}\")),
                "a test key must live under {TEST_ROOT}: {subkey}"
            );
            Self(subkey.to_string())
        }
    }

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = delete_tree(HKEY_CURRENT_USER, &self.0);
            // `RegDeleteKeyW` fails on a parent that still has another test's leaf, so the side
            // that deletes last cleans up the parents that became empty.
            let mut subkey = self.0.as_str();
            while let Some((parent, _)) = subkey.rsplit_once('\\') {
                if !parent.starts_with(TEST_ROOT) {
                    break;
                }
                let w: Vec<u16> = parent.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
                }
                subkey = parent;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE};

    /// Where the tests read. A key present on every Windows NT, where `CurrentBuild` is `REG_SZ`
    /// and `InstallDate` is `REG_DWORD`. The values themselves (build number, install date) depend
    /// on the environment, so nothing is asserted about them, and only **the handling of types** is
    /// verified.
    const NT_CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

    #[test]
    fn open_returns_none_for_missing_key() {
        assert!(RegKey::open(HKEY_LOCAL_MACHINE, r"SOFTWARE\NoSuchKey\NextFiler\Test").is_none());
    }

    #[test]
    fn value_exists_distinguishes_present_and_absent() {
        let key = RegKey::open(HKEY_LOCAL_MACHINE, NT_CURRENT_VERSION).expect("the NT key exists");
        assert!(key.value_exists("CurrentBuild"));
        assert!(!key.value_exists("NextFilerNoSuchValue"));
    }

    /// A value can be read with the expected type, and **with a different type it returns `None`
    /// without reading**. Without the latter, a way of reading such as picking up the 4 bytes of a
    /// `REG_DWORD` as a UTF-16 string would get through.
    #[test]
    fn read_accessors_enforce_value_type() {
        let key = RegKey::open(HKEY_LOCAL_MACHINE, NT_CURRENT_VERSION).expect("the NT key exists");

        let build = key
            .read_string("CurrentBuild")
            .expect("can be read as REG_SZ");
        assert!(!build.is_empty());
        assert_eq!(
            key.read_dword("CurrentBuild"),
            None,
            "a REG_SZ is not read as a DWORD"
        );

        assert!(
            key.read_dword("InstallDate").is_some(),
            "can be read as REG_DWORD"
        );
        assert_eq!(
            key.read_string("InstallDate"),
            None,
            "a REG_DWORD is not read as a string"
        );
        assert_eq!(
            key.read_binary("CurrentBuild"),
            None,
            "a REG_SZ is not read as a byte sequence"
        );
    }

    /// A nonexistent value is `None` regardless of type.
    #[test]
    fn missing_value_reads_as_none() {
        let key = RegKey::open(HKEY_LOCAL_MACHINE, NT_CURRENT_VERSION).expect("the NT key exists");
        assert_eq!(key.read_string("NextFilerNoSuchValue"), None);
        assert_eq!(key.read_dword("NextFilerNoSuchValue"), None);
        assert_eq!(key.read_binary("NextFilerNoSuchValue"), None);
    }

    /// The key's **default value** can be read with an empty value name. The CLSID resolution of
    /// `preview_resolver` rides on this convention (the default value of `HKCR\.ext` = ProgID, the
    /// default value of `shellex\{...}` = CLSID), so if this breaks, no preview handler can be
    /// looked up at all.
    ///
    /// Which extensions have a default value depends on the environment, so no specific key is
    /// named, and all that is asserted is that "among the extension keys of HKCR there is one that
    /// has a default value".
    #[test]
    fn read_string_reads_key_default_value() {
        let with_default = enum_subkeys(HKEY_CLASSES_ROOT, "")
            .into_iter()
            .filter(|k| k.starts_with('.'))
            .filter_map(|k| RegKey::open(HKEY_CLASSES_ROOT, &k)?.read_string(""))
            .next();
        let progid = with_default.expect("an extension key of HKCR has a default value (ProgID)");
        assert!(!progid.is_empty());
    }

    /// Enumeration returns results for a key that can be opened, and empty for a key that cannot
    /// (it does not throw an `Err` and falls to the default).
    #[test]
    fn enum_subkeys_returns_empty_for_missing_key() {
        assert!(
            !enum_subkeys(HKEY_CLASSES_ROOT, "").is_empty(),
            "directly under HKCR is non-empty"
        );
        assert!(enum_subkeys(HKEY_CLASSES_ROOT, "NoSuchKey\\NextFiler\\Test").is_empty());
    }

    /// `delete_tree` removes a key with its subkeys and values, and a missing key is a success.
    /// Without the first, unregistering a verb would fail on its `command` subkey; without the
    /// second, unregistering what was never registered would report an error.
    #[test]
    fn delete_tree_removes_children_and_accepts_a_missing_key() {
        use windows::Win32::System::Registry::HKEY_CURRENT_USER;

        let subkey = test_keys::unique_subkey("DeleteTree");
        let _cleanup = test_keys::Cleanup::new(&subkey);
        test_keys::create_subkey(&subkey);
        let child = format!(r"{subkey}\a\b");
        RegKey::open_for_write(HKEY_CURRENT_USER, &child)
            .expect("the child can be created")
            .set_string("", "value")
            .expect("the value can be written");

        delete_tree(HKEY_CURRENT_USER, &subkey).expect("a key with children can be deleted");
        assert!(RegKey::open(HKEY_CURRENT_USER, &subkey).is_none());

        delete_tree(HKEY_CURRENT_USER, &subkey).expect("deleting a missing key succeeds");
        assert!(
            delete_tree(HKEY_CURRENT_USER, "").is_err(),
            "an empty subkey would empty the root itself"
        );
    }
}
