use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use std::path::PathBuf;

/// [`Credential`] を DPAPI 暗号化した JSON としてローカルファイルへ保存する汎用ストア。
///
/// 1 インスタンスが 1 つの資格情報（キー）に対応する。保存先は
/// `<data_dir>/nextfiler/<key>.dat`。旧来の OAuth トークン（`tokens.dat` 等）や SMB パスワード
/// （`smb_<server>_<share>.dat`）と同じ命名規則・同じ DPAPI プリミティブを使うため、既存
/// ファイルをそのまま読み取り、新形式へ遅延移行できる（[`load_bytes`](Self::load_bytes)）。
pub struct DpapiCredentialStore {
    file_path: PathBuf,
}

impl DpapiCredentialStore {
    /// 指定キーに対応する `<data_dir>/nextfiler/<key>.dat` を保存先とするストアを生成する。
    pub fn with_key(key: &str) -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push(format!("{}.dat", key));
        Self { file_path: path }
    }

    /// テスト用: 任意のファイルパスを注入する。
    #[cfg(test)]
    pub fn with_path(path: PathBuf) -> Self {
        Self { file_path: path }
    }

    /// テスト用: 保存先ファイルパスを参照する。
    #[cfg(test)]
    pub(crate) fn file_path(&self) -> &std::path::Path {
        &self.file_path
    }

    /// 復号済みの生バイト列を返す。未保存なら `None`。
    ///
    /// 新形式（[`Credential`] JSON）としてパースする前の生データを取り出すためのフックで、
    /// 旧形式（素の `AuthToken` JSON 等）を検出して新形式へ移行する用途に使う。
    pub fn load_bytes(&self) -> Result<Option<Vec<u8>>, AppError> {
        if !self.file_path.exists() {
            return Ok(None);
        }
        let encrypted = std::fs::read(&self.file_path)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        let decrypted = crate::infrastructure::dpapi_crypto::decrypt(&encrypted)?;
        Ok(Some(decrypted))
    }
}

impl CredentialStore for DpapiCredentialStore {
    fn save(&self, credential: &Credential) -> Result<(), AppError> {
        let json = serde_json::to_vec(credential)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        let encrypted = crate::infrastructure::dpapi_crypto::encrypt(&json)?;
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        }
        std::fs::write(&self.file_path, encrypted)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))
    }

    fn load(&self) -> Result<Option<Credential>, AppError> {
        let Some(bytes) = self.load_bytes()? else {
            return Ok(None);
        };
        let credential = serde_json::from_slice(&bytes)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        Ok(Some(credential))
    }

    fn delete(&self) -> Result<(), AppError> {
        if self.file_path.exists() {
            std::fs::remove_file(&self.file_path)
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_with_key_builds_dat_path() {
        let store = DpapiCredentialStore::with_key("smb_server_share");
        assert!(store.file_path.ends_with("smb_server_share.dat"));
    }

    #[test]
    fn test_load_bytes_nonexistent_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = DpapiCredentialStore::with_path(dir.path().join("missing.dat"));
        assert!(store.load_bytes().unwrap().is_none());
    }

    #[test]
    fn test_load_nonexistent_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = DpapiCredentialStore::with_path(dir.path().join("missing.dat"));
        assert!(store.load().unwrap().is_none());
    }

    #[test]
    fn test_delete_nonexistent_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let store = DpapiCredentialStore::with_path(dir.path().join("missing.dat"));
        assert!(store.delete().is_ok());
    }

    // 実 DPAPI を用いた save/load/delete の往復は Windows の対話ユーザーが必要なため ignore。
    #[test]
    #[ignore = "Requires Windows DPAPI access for the current interactive user"]
    fn test_save_load_delete_roundtrip_with_real_dpapi() {
        let dir = tempfile::tempdir().unwrap();
        let store = DpapiCredentialStore::with_path(dir.path().join("cred.dat"));

        let cred = Credential::UsernamePassword {
            username: "alice".to_string(),
            domain: Some("CORP".to_string()),
            password: "s3cr3t".to_string(),
        };
        store.save(&cred).unwrap();
        assert_eq!(store.load().unwrap(), Some(cred));

        store.delete().unwrap();
        assert!(store.load().unwrap().is_none());
    }
}
