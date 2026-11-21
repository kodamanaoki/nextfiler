use crate::domain::auth::{AuthToken, TokenStorage};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::credential::DpapiCredentialStore;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::core::PCWSTR;

pub const STORAGE_KEY_SHAREPOINT: &str = "tokens";
pub const STORAGE_KEY_ONEDRIVE_BUSINESS: &str = "onedrive_business_token";
pub const STORAGE_KEY_ONEDRIVE_PERSONAL: &str = "onedrive_personal_token";
/// Key for the combined SharePoint + OneDrive for Business token.
pub const STORAGE_KEY_MICROSOFT_BUSINESS: &str = "microsoft_business_token";
pub const STORAGE_KEY_GOOGLE_DRIVE: &str = "google_drive_token";
pub const STORAGE_KEY_DROPBOX: &str = "dropbox_token";
pub const STORAGE_KEY_BOX: &str = "box_token";
pub const STORAGE_KEY_PCLOUD: &str = "pcloud_token";

/// A typed facade that saves an OAuth token as [`Credential::Oauth`] into the general-purpose
/// [`DpapiCredentialStore`].
///
/// As a [`TokenStorage`] implementation it stays compatible with the existing callers that handle
/// `AuthToken` directly (the DI boundary of `AuthService`, the test mocks of each FS), while the
/// physical storage is unified into the general-purpose credentials store. When a read detects the
/// legacy "bare `AuthToken` JSON" format, it writes the token back in the new format
/// (`Credential::Oauth`) (lazy migration). The file name (`<key>.dat`) does not change, so existing
/// sign-ins are preserved.
pub struct DpapiTokenStorage {
    store: DpapiCredentialStore,
    /// The name of the cross-process lock of this key (NUL-terminated UTF-16); see
    /// [`StorageLock`].
    lock_name: Vec<u16>,
}

/// How long a save or a check-and-clear waits for another instance holding the lock of the same
/// key. Each holds it only for one file read or write; past this the operation goes on unlocked
/// (a save) or does nothing (a clear), rather than hang a refresh.
const STORAGE_LOCK_TIMEOUT_MS: u32 = 10_000;

/// A named mutex held around every write of one key's file (#3174 review).
///
/// The file is shared by every NextFiler instance (`%APPDATA%\nextfiler`). A refused refresh
/// clears it only while it still holds the refused refresh token
/// ([`TokenStorage::clear_if_refresh_token`]); without a lock shared with `save`, another instance
/// could store the token its own refresh just brought back between that check and the clear, and
/// the clear would delete a working sign-in (with Box's single-use refresh tokens, that other
/// refresh is what gets this one refused). The kernel mutex is recursive per thread, so a load
/// that migrates the legacy format (a save) inside the check does not deadlock.
struct StorageLock(HANDLE);

impl StorageLock {
    /// Takes the lock named `name`, or `None` if it cannot be created or is not released in time.
    fn acquire(name: &[u16]) -> Option<Self> {
        let handle = match unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) } {
            Ok(h) => h,
            Err(e) => {
                log::warn!("Token storage lock could not be created: {e}");
                return None;
            }
        };
        let waited = unsafe { WaitForSingleObject(handle, STORAGE_LOCK_TIMEOUT_MS) };
        // An abandoned mutex (its holder exited mid-write) is owned now; the file is rewritten as a
        // whole, so there is no half state to repair.
        if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
            Some(Self(handle))
        } else {
            log::warn!("Token storage lock was not released in time ({waited:?})");
            let _ = unsafe { CloseHandle(handle) };
            None
        }
    }
}

impl Drop for StorageLock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// The lock name of `key`: one per file, in this session's namespace.
fn lock_name(key: &str) -> Vec<u16> {
    format!("Local\\NextFiler.TokenStorage.{key}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

impl Default for DpapiTokenStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl DpapiTokenStorage {
    pub fn new() -> Self {
        Self::with_key(STORAGE_KEY_SHAREPOINT)
    }

    pub fn with_key(key: &str) -> Self {
        Self {
            store: DpapiCredentialStore::with_key(key),
            lock_name: lock_name(key),
        }
    }

    /// Extracts an `AuthToken` from the decrypted bytes (handles both the new and the legacy format).
    ///
    /// The returned `bool` is "whether the token must be written back in the new format because it
    /// was in the legacy format". In the abnormal case where the OAuth key holds a different kind of
    /// credentials, it returns `None` (= no token → prompt the user to sign in again). It is a pure
    /// function that does not depend on DPAPI, so it can be unit-tested.
    fn parse_token_bytes(bytes: &[u8]) -> Result<Option<(AuthToken, bool)>, AppError> {
        // The new format (Credential::Oauth) takes priority.
        if let Ok(credential) = serde_json::from_slice::<Credential>(bytes) {
            return Ok(match credential {
                Credential::Oauth(token) => Some((token, false)),
                other => {
                    log::warn!(
                        "Unexpected credential kind {:?} for OAuth token key; ignoring",
                        other.kind()
                    );
                    None
                }
            });
        }
        // Legacy format (bare AuthToken JSON) → subject to migration.
        let token = serde_json::from_slice::<AuthToken>(bytes).map_err(|e| {
            AppError::AuthenticationError(ErrorDetail::key_with(
                "error-detail-token-file-unreadable",
                vec![("message", e.to_string())],
            ))
        })?;
        Ok(Some((token, true)))
    }
}

impl TokenStorage for DpapiTokenStorage {
    fn save(&self, token: &AuthToken) -> Result<(), AppError> {
        // Saved even when the lock cannot be had: losing a fresh sign-in is worse than the race.
        let _lock = StorageLock::acquire(&self.lock_name);
        self.store.save(&Credential::Oauth(token.clone()))
    }

    fn load(&self) -> Result<Option<AuthToken>, AppError> {
        let Some(bytes) = self.store.load_bytes()? else {
            return Ok(None);
        };
        let Some((token, needs_migration)) = Self::parse_token_bytes(&bytes)? else {
            return Ok(None);
        };
        // If it was the legacy format, write it back in the new format (Credential::Oauth) (lazy migration).
        if needs_migration && let Err(e) = self.store.save(&Credential::Oauth(token.clone())) {
            log::warn!("Failed to migrate legacy OAuth token to Credential format: {e}");
        }
        Ok(Some(token))
    }

    fn clear(&self) -> Result<(), AppError> {
        let _lock = StorageLock::acquire(&self.lock_name);
        self.store.delete()
    }

    /// The check and the clear run under the lock every [`save`](Self::save) takes, so a token
    /// another instance stores meanwhile is either cleared before it lands (and then lands) or
    /// seen by the check and kept. Without the lock nothing is cleared.
    fn clear_if_refresh_token(&self, refresh_token: &str) -> Result<bool, AppError> {
        let Some(_lock) = StorageLock::acquire(&self.lock_name) else {
            return Ok(false);
        };
        let holds = self
            .load()?
            .is_some_and(|t| t.refresh_token.as_deref() == Some(refresh_token));
        if holds {
            self.store.delete()?;
        }
        Ok(holds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_token() -> AuthToken {
        AuthToken {
            access_token: "at".to_string(),
            refresh_token: Some("rt".to_string()),
            expires_at: None,
            user_display_name: Some("Alice".to_string()),
            user_email: Some("alice@example.com".to_string()),
            organization_name: None,
        }
    }

    #[test]
    fn test_new_uses_default_key() {
        let storage = DpapiTokenStorage::new();
        assert!(storage.store.file_path().ends_with("tokens.dat"));
    }

    #[test]
    fn test_with_key_sharepoint() {
        let storage = DpapiTokenStorage::with_key(STORAGE_KEY_SHAREPOINT);
        assert!(storage.store.file_path().ends_with("tokens.dat"));
    }

    #[test]
    fn test_with_key_onedrive_business() {
        let storage = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_BUSINESS);
        assert!(
            storage
                .store
                .file_path()
                .ends_with("onedrive_business_token.dat")
        );
    }

    #[test]
    fn test_with_key_onedrive_personal() {
        let storage = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_PERSONAL);
        assert!(
            storage
                .store
                .file_path()
                .ends_with("onedrive_personal_token.dat")
        );
    }

    #[test]
    fn test_keys_do_not_collide() {
        let sharepoint = DpapiTokenStorage::new();
        let onedrive_biz = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_BUSINESS);
        let onedrive_personal = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_PERSONAL);
        assert_ne!(sharepoint.store.file_path(), onedrive_biz.store.file_path());
        assert_ne!(
            sharepoint.store.file_path(),
            onedrive_personal.store.file_path()
        );
        assert_ne!(
            onedrive_biz.store.file_path(),
            onedrive_personal.store.file_path()
        );
    }

    // ── parse_token_bytes: telling the new and legacy formats apart, and the migration flag ──────

    #[test]
    fn test_parse_new_format_credential_oauth() {
        // The new format (Credential::Oauth) needs no migration.
        let cred = Credential::Oauth(sample_token());
        let bytes = serde_json::to_vec(&cred).unwrap();
        let (token, needs_migration) = DpapiTokenStorage::parse_token_bytes(&bytes)
            .unwrap()
            .unwrap();
        assert_eq!(token, sample_token());
        assert!(!needs_migration);
    }

    #[test]
    fn test_parse_legacy_bare_auth_token_flags_migration() {
        // The legacy format (bare AuthToken JSON) is subject to migration.
        let bytes = serde_json::to_vec(&sample_token()).unwrap();
        let (token, needs_migration) = DpapiTokenStorage::parse_token_bytes(&bytes)
            .unwrap()
            .unwrap();
        assert_eq!(token, sample_token());
        assert!(
            needs_migration,
            "the legacy format should raise the migration flag"
        );
    }

    #[test]
    fn test_parse_unexpected_credential_kind_returns_none() {
        // In the abnormal case where the OAuth key holds UsernamePassword, None (prompt a new sign-in).
        let cred = Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "p".to_string(),
        };
        let bytes = serde_json::to_vec(&cred).unwrap();
        let result = DpapiTokenStorage::parse_token_bytes(&bytes).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_parse_garbage_bytes_errors() {
        let result = DpapiTokenStorage::parse_token_bytes(b"not json at all");
        assert!(result.is_err());
    }

    // The migration round trip from a legacy-format file with real DPAPI needs an interactive user,
    // so it is ignored.
    #[test]
    #[ignore = "Requires Windows DPAPI access for the current interactive user"]
    fn test_load_migrates_legacy_token_with_real_dpapi() {
        use crate::infrastructure::dpapi_crypto;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tokens.dat");

        // Write the legacy format (bare AuthToken JSON encrypted with DPAPI).
        let legacy_json = serde_json::to_vec(&sample_token()).unwrap();
        std::fs::write(&path, dpapi_crypto::encrypt(&legacy_json).unwrap()).unwrap();

        let storage = DpapiTokenStorage {
            store: DpapiCredentialStore::with_path(path.clone()),
            lock_name: lock_name("test-legacy-migration"),
        };
        // It must be readable.
        assert_eq!(storage.load().unwrap(), Some(sample_token()));

        // After the migration it must be stored in the new format (Credential::Oauth).
        let bytes = dpapi_crypto::decrypt(&std::fs::read(&path).unwrap()).unwrap();
        assert!(matches!(
            serde_json::from_slice::<Credential>(&bytes).unwrap(),
            Credential::Oauth(_)
        ));
    }

    /// The lock of one key is held across threads and processes alike (a kernel mutex): while
    /// one holder has it, another waits, and gets it once it is released (#3174 review).
    #[test]
    fn storage_lock_excludes_another_holder_until_released() {
        let name = lock_name(&format!("test-lock-{}", std::process::id()));
        let held = StorageLock::acquire(&name).expect("first holder");

        let (tx, rx) = std::sync::mpsc::channel();
        let waiter_name = name.clone();
        let waiter = std::thread::spawn(move || {
            let lock = StorageLock::acquire(&waiter_name);
            tx.send(lock.is_some()).unwrap();
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "the second holder got the lock while the first held it"
        );

        drop(held);
        assert!(
            rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .unwrap(),
            "the second holder did not get the lock after the release"
        );
        waiter.join().unwrap();
    }

    /// The check-and-clear against a real file: another token is kept, the refused one is cleared.
    #[test]
    #[ignore = "Requires Windows DPAPI access for the current interactive user"]
    fn test_clear_if_refresh_token_with_real_dpapi() {
        let dir = tempfile::tempdir().unwrap();
        let storage = DpapiTokenStorage {
            store: DpapiCredentialStore::with_path(dir.path().join("t.dat")),
            lock_name: lock_name(&format!("test-clear-if-{}", std::process::id())),
        };
        storage.save(&sample_token()).unwrap();

        assert!(!storage.clear_if_refresh_token("another-rt").unwrap());
        assert_eq!(storage.load().unwrap(), Some(sample_token()));
        assert!(storage.clear_if_refresh_token("rt").unwrap());
        assert_eq!(storage.load().unwrap(), None);
    }
}
