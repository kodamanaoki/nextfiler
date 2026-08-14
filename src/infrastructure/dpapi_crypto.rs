//! Windows DPAPI（`CryptProtectData` / `CryptUnprotectData`）による暗号化プリミティブ。
//!
//! 現在の Windows ユーザーに紐づく鍵で任意バイト列を暗号化・復号する。OAuth トークン
//! （[`super::auth::dpapi_token_storage`]）・BYO シークレット（[`super::auth::dpapi_secret_store`]）・
//! 汎用資格情報（[`super::credential`]）が共有する下位プリミティブ。

use crate::domain::error::AppError;

/// DPAPI で暗号化する（`CRYPTPROTECT_UI_FORBIDDEN`）。
pub(crate) fn encrypt(data: &[u8]) -> Result<Vec<u8>, AppError> {
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| {
            AppError::AuthenticationError(format!("DPAPI encrypt failed: {}", e).into())
        })?;
        let encrypted = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            output.pbData as _,
        )));
        Ok(encrypted)
    }
}

/// DPAPI で復号する（`CRYPTPROTECT_UI_FORBIDDEN`）。
pub(crate) fn decrypt(data: &[u8]) -> Result<Vec<u8>, AppError> {
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| {
            AppError::AuthenticationError(format!("DPAPI decrypt failed: {}", e).into())
        })?;
        let decrypted = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            output.pbData as _,
        )));
        Ok(decrypted)
    }
}
