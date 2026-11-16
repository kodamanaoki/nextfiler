use crate::domain::error::AppError;
use std::path::PathBuf;

/// Key under which the Google Drive `client_secret` is stored.
pub const SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET: &str = "google_drive_client_secret";

/// Key under which the Box `client_secret` is stored.
pub const SECRET_KEY_BOX_CLIENT_SECRET: &str = "box_client_secret";

/// A general-purpose store that saves a secret string, encrypted with DPAPI, to a local file.
///
/// It keeps secrets that should not be written to config.toml in plain text — such as the Google
/// Drive `client_secret` (bring-your-own credentials) — encrypted with the DPAPI key bound to the
/// current Windows user. The encryption is shared with [`crate::infrastructure::dpapi_crypto`]
/// (the same `CryptProtectData` / `CryptUnprotectData`).
pub struct DpapiSecretStore {
    file_path: PathBuf,
}

impl DpapiSecretStore {
    /// Creates a store whose destination is `<data_dir>/nextfiler/<key>.dat` for the given key.
    pub fn with_key(key: &str) -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push(format!("{}.dat", key));
        Self::at_path(path)
    }

    /// Creates a store whose destination is the given file path.
    pub(crate) fn at_path(file_path: PathBuf) -> Self {
        Self { file_path }
    }

    /// Encrypts the secret string and saves it.
    pub fn save(&self, secret: &str) -> Result<(), AppError> {
        let encrypted = crate::infrastructure::dpapi_crypto::encrypt(secret.as_bytes())?;
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        }
        std::fs::write(&self.file_path, encrypted)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))
    }

    /// Decrypts and returns the saved secret string, or `None` if nothing is saved.
    pub fn load(&self) -> Result<Option<String>, AppError> {
        if !self.file_path.exists() {
            return Ok(None);
        }
        let encrypted = std::fs::read(&self.file_path)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        let decrypted = crate::infrastructure::dpapi_crypto::decrypt(&encrypted)?;
        let secret = String::from_utf8(decrypted)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        Ok(Some(secret))
    }

    /// Deletes the saved secret string. Does nothing if it does not exist.
    pub fn clear(&self) -> Result<(), AppError> {
        if self.file_path.exists() {
            std::fs::remove_file(&self.file_path)
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        }
        Ok(())
    }
}

/// The outcome of resolving a `client_secret` at startup.
///
/// `Debug` is implemented by hand so that the secret is redacted (#2891).
#[derive(Clone)]
pub struct SecretResolution {
    /// The secret to use for this session.
    pub secret: Option<String>,
    /// `true` when the DPAPI store holds a value and the config.toml still has a plain-text
    /// secret, i.e. the caller should set the field to `None` and save the config again. It is
    /// `false` while DPAPI holds no value, so the plain text stays in the toml (#3107).
    pub strip_legacy: bool,
}

impl std::fmt::Debug for SecretResolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Destructured without `..` so that a new field fails to compile until it is decided
        // whether it is a secret.
        let SecretResolution {
            secret,
            strip_legacy,
        } = self;
        f.debug_struct("SecretResolution")
            .field(
                "secret",
                &secret.as_ref().map(|_| crate::domain::auth::REDACTED),
            )
            .field("strip_legacy", strip_legacy)
            .finish()
    }
}

/// Returns the trimmed, non-empty plain-text secret of config.toml, if any.
fn normalize_legacy(legacy_secret: Option<&str>) -> Option<&str> {
    legacy_secret.map(str::trim).filter(|s| !s.is_empty())
}

fn resolve_or_migrate(
    store: &DpapiSecretStore,
    legacy_secret: Option<&str>,
    label: &str,
) -> SecretResolution {
    let legacy = normalize_legacy(legacy_secret);
    if let Ok(Some(secret)) = store.load() {
        // DPAPI holds a value and wins, so the plain text in the toml is removed. That was already
        // the effect before #3107 (the next save dropped it); when the two differ (e.g. the toml
        // was edited by hand), say so instead of removing it silently.
        if legacy.is_some_and(|l| l != secret) {
            log::warn!(
                "{label} client_secret in config.toml differs from the DPAPI store; \
                 the DPAPI value is used and the plain text is removed"
            );
        }
        return SecretResolution {
            secret: Some(secret),
            strip_legacy: legacy.is_some(),
        };
    }
    // Not saved in DPAPI. If the toml has a plain-text secret, move it to DPAPI.
    match legacy {
        Some(secret) => match store.save(secret) {
            Ok(()) => SecretResolution {
                secret: Some(secret.to_string()),
                strip_legacy: true,
            },
            Err(e) => {
                log::warn!(
                    "Failed to migrate {label} client_secret to DPAPI: {e}; kept in config.toml"
                );
                // Keep the plain text in the toml so a later config save does not lose it.
                SecretResolution {
                    secret: Some(secret.to_string()),
                    strip_legacy: false,
                }
            }
        },
        None => SecretResolution {
            secret: None,
            strip_legacy: false,
        },
    }
}

/// Resolves the Google Drive `client_secret` at startup.
///
/// The value in the DPAPI store takes priority; when nothing is saved there, the plain-text
/// `client_secret` of config.toml (`legacy_secret`) is moved into the DPAPI store. The plain text
/// stays in the toml until DPAPI holds a copy: `strip_legacy` of the result tells the caller when
/// it may remove it and save the config again.
pub fn resolve_or_migrate_google_drive_secret(legacy_secret: Option<&str>) -> SecretResolution {
    let store = DpapiSecretStore::with_key(SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET);
    resolve_or_migrate(&store, legacy_secret, "Google Drive")
}

/// Resolves the Box `client_secret` at startup.
///
/// It follows the same policy as [`resolve_or_migrate_google_drive_secret`]: the plain text in
/// config.toml stays until the DPAPI store holds a copy.
pub fn resolve_or_migrate_box_secret(legacy_secret: Option<&str>) -> SecretResolution {
    let store = DpapiSecretStore::with_key(SECRET_KEY_BOX_CLIENT_SECRET);
    resolve_or_migrate(&store, legacy_secret, "Box")
}

/// Returns the secret to use: the DPAPI value if readable, else the trimmed non-empty plain-text
/// `legacy_secret` of config.toml, else `None`.
pub fn load_or_legacy(store: &DpapiSecretStore, legacy_secret: Option<&str>) -> Option<String> {
    match store.load() {
        Ok(Some(secret)) => Some(secret),
        _ => normalize_legacy(legacy_secret).map(str::to_string),
    }
}

/// Decides whether the plain-text secret of config.toml must be kept when a settings panel writes
/// the config: only when the secret field was left unedited (`edit_value` equals the legacy
/// value). An edited or emptied field drops it.
pub fn legacy_secret_to_keep(
    edit_value: Option<&str>,
    legacy_secret: Option<&str>,
) -> Option<String> {
    let legacy = normalize_legacy(legacy_secret)?;
    match edit_value.map(str::trim) {
        Some(edit) if edit == legacy => Some(legacy.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_with_key_builds_dat_path() {
        let store = DpapiSecretStore::with_key(SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET);
        assert!(store.file_path.ends_with("google_drive_client_secret.dat"));
    }

    #[test]
    fn test_with_key_builds_box_dat_path() {
        let store = DpapiSecretStore::with_key(SECRET_KEY_BOX_CLIENT_SECRET);
        assert!(store.file_path.ends_with("box_client_secret.dat"));
    }

    fn temp_store(dir: &tempfile::TempDir) -> DpapiSecretStore {
        DpapiSecretStore::at_path(dir.path().join("sub").join("secret.dat"))
    }

    /// A store whose parent is a regular file, so `save` fails.
    fn failing_store(dir: &tempfile::TempDir) -> DpapiSecretStore {
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        DpapiSecretStore::at_path(blocker.join("secret.dat"))
    }

    #[test]
    fn test_migrate_failure_keeps_legacy_secret_through_save_and_reload() {
        use crate::domain::config::{AppConfig, BoxConfig, GoogleDriveConfig};
        let dir = tempfile::tempdir().unwrap();
        let store = failing_store(&dir);
        let r = resolve_or_migrate(&store, Some("s3cret"), "Test");
        assert_eq!(r.secret.as_deref(), Some("s3cret"));
        assert!(!r.strip_legacy);

        // strip_legacy is false, so the caller leaves the config untouched.
        let config = AppConfig {
            google_drive: Some(GoogleDriveConfig {
                client_secret: Some("s3cret".to_string()),
                ..Default::default()
            }),
            box_storage: Some(BoxConfig {
                client_secret: Some("s3cret".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).unwrap();
        let back: AppConfig = toml::from_str(&toml_str).unwrap();
        assert_eq!(
            back.google_drive.unwrap().client_secret.as_deref(),
            Some("s3cret")
        );
        assert_eq!(
            back.box_storage.unwrap().client_secret.as_deref(),
            Some("s3cret")
        );
    }

    #[test]
    fn test_migrate_success_strips_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let store = temp_store(&dir);
        let r = resolve_or_migrate(&store, Some("s3cret"), "Test");
        assert_eq!(r.secret.as_deref(), Some("s3cret"));
        assert!(r.strip_legacy);
        assert_eq!(store.load().unwrap().as_deref(), Some("s3cret"));
    }

    #[test]
    fn test_dpapi_value_wins_and_strips_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let store = temp_store(&dir);
        store.save("from-dpapi").unwrap();
        let r = resolve_or_migrate(&store, Some("from-toml"), "Test");
        assert_eq!(r.secret.as_deref(), Some("from-dpapi"));
        assert!(r.strip_legacy);
        let r = resolve_or_migrate(&store, None, "Test");
        assert_eq!(r.secret.as_deref(), Some("from-dpapi"));
        assert!(!r.strip_legacy);
    }

    #[test]
    fn test_load_or_legacy_falls_back_when_store_empty_or_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let store = temp_store(&dir);
        assert_eq!(
            load_or_legacy(&store, Some("legacy")).as_deref(),
            Some("legacy")
        );

        // The store path is a directory, so `load` fails.
        let dir_store = DpapiSecretStore::at_path(dir.path().to_path_buf());
        assert!(dir_store.load().is_err());
        assert_eq!(
            load_or_legacy(&dir_store, Some("legacy")).as_deref(),
            Some("legacy")
        );

        store.save("value").unwrap();
        assert_eq!(
            load_or_legacy(&store, Some("legacy")).as_deref(),
            Some("value")
        );

        let empty = DpapiSecretStore::at_path(dir.path().join("none.dat"));
        assert_eq!(load_or_legacy(&empty, Some("   ")), None);
    }

    /// #2891: `Debug` of `SecretResolution` must not print the secret.
    #[test]
    fn test_secret_resolution_debug_redacts_secret() {
        let r = SecretResolution {
            secret: Some("very-secret-value".to_string()),
            strip_legacy: true,
        };
        let out = format!("{r:?}");
        assert!(!out.contains("very-secret-value"), "{out}");
        assert!(out.contains("<redacted>"), "{out}");
        assert!(out.contains("strip_legacy: true"), "{out}");
    }

    #[test]
    fn test_legacy_secret_to_keep() {
        assert_eq!(
            legacy_secret_to_keep(Some("abc"), Some("abc")).as_deref(),
            Some("abc")
        );
        assert_eq!(legacy_secret_to_keep(Some("abd"), Some("abc")), None);
        assert_eq!(legacy_secret_to_keep(Some(""), Some("abc")), None);
        assert_eq!(legacy_secret_to_keep(None, Some("abc")), None);
        assert_eq!(legacy_secret_to_keep(Some("abc"), None), None);
        assert_eq!(legacy_secret_to_keep(Some(""), Some("  ")), None);
    }
}
