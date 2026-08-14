use crate::domain::error::AppError;
use std::path::PathBuf;

/// Google Drive の `client_secret` 保存用キー。
pub const SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET: &str = "google_drive_client_secret";

/// Box の `client_secret` 保存用キー。
pub const SECRET_KEY_BOX_CLIENT_SECRET: &str = "box_client_secret";

/// DPAPI で暗号化した秘密文字列をローカルファイルへ保存する汎用ストア。
///
/// Google Drive の `client_secret`（Bring-your-own credentials）のように、config.toml へ
/// 平文で書きたくない秘密情報を、現在の Windows ユーザーに紐づく DPAPI で暗号化して保存する。
/// 暗号化処理は [`crate::infrastructure::dpapi_crypto`] を共有する（同一の `CryptProtectData` / `CryptUnprotectData`）。
pub struct DpapiSecretStore {
    file_path: PathBuf,
}

impl DpapiSecretStore {
    /// 指定キーに対応する `<data_dir>/nextfiler/<key>.dat` を保存先とするストアを生成する。
    pub fn with_key(key: &str) -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push(format!("{}.dat", key));
        Self { file_path: path }
    }

    /// 秘密文字列を暗号化して保存する。
    pub fn save(&self, secret: &str) -> Result<(), AppError> {
        let encrypted = crate::infrastructure::dpapi_crypto::encrypt(secret.as_bytes())?;
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        }
        std::fs::write(&self.file_path, encrypted)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))
    }

    /// 保存済みの秘密文字列を復号して返す。未保存なら `None`。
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

    /// 保存済みの秘密文字列を削除する。存在しなければ何もしない。
    pub fn clear(&self) -> Result<(), AppError> {
        if self.file_path.exists() {
            std::fs::remove_file(&self.file_path)
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        }
        Ok(())
    }
}

/// 起動時に Google Drive の `client_secret` を解決する。
///
/// DPAPI ストアの値を優先し、未保存の場合は旧 config.toml の平文 `client_secret`
/// （`legacy_secret`）を DPAPI ストアへ移行する。戻り値の `bool` は移行が発生したか
/// （＝呼び出し側で config を再保存して toml から平文 secret を除去すべきか）を表す。
pub fn resolve_or_migrate_google_drive_secret(
    legacy_secret: Option<&str>,
) -> (Option<String>, bool) {
    let store = DpapiSecretStore::with_key(SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET);
    if let Ok(Some(secret)) = store.load() {
        return (Some(secret), false);
    }
    // DPAPI に未保存。旧 toml の平文 secret があれば DPAPI へ移行する。
    match legacy_secret.map(str::trim).filter(|s| !s.is_empty()) {
        Some(secret) => {
            if let Err(e) = store.save(secret) {
                log::warn!("Failed to migrate Google Drive client_secret to DPAPI: {e}");
                // 移行に失敗しても今回のセッションでは値を使う（再保存はしない）
                return (Some(secret.to_string()), false);
            }
            (Some(secret.to_string()), true)
        }
        None => (None, false),
    }
}

/// 起動時に Box の `client_secret` を解決する。
///
/// [`resolve_or_migrate_google_drive_secret`] と同じ方針で、DPAPI ストアの値を優先し、
/// 未保存の場合は旧 config.toml の平文 `client_secret`（`legacy_secret`）を DPAPI ストアへ
/// 移行する。戻り値の `bool` は移行が発生したか（＝呼び出し側で config を再保存して toml から
/// 平文 secret を除去すべきか）を表す。
pub fn resolve_or_migrate_box_secret(legacy_secret: Option<&str>) -> (Option<String>, bool) {
    let store = DpapiSecretStore::with_key(SECRET_KEY_BOX_CLIENT_SECRET);
    if let Ok(Some(secret)) = store.load() {
        return (Some(secret), false);
    }
    // DPAPI に未保存。旧 toml の平文 secret があれば DPAPI へ移行する。
    match legacy_secret.map(str::trim).filter(|s| !s.is_empty()) {
        Some(secret) => {
            if let Err(e) = store.save(secret) {
                log::warn!("Failed to migrate Box client_secret to DPAPI: {e}");
                // 移行に失敗しても今回のセッションでは値を使う（再保存はしない）
                return (Some(secret.to_string()), false);
            }
            (Some(secret.to_string()), true)
        }
        None => (None, false),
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
}
