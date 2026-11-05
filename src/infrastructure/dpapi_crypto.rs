//! Encryption primitive built on Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`).
//!
//! Encrypts and decrypts arbitrary bytes with a key tied to the current Windows user. A low-level
//! primitive shared by OAuth tokens ([`super::auth::dpapi_token_storage`]), BYO secrets
//! ([`super::auth::dpapi_secret_store`]) and general-purpose credentials ([`super::credential`]).

use crate::domain::error::{AppError, ErrorDetail};

/// Encrypts with DPAPI (`CRYPTPROTECT_UI_FORBIDDEN`).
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
            AppError::AuthenticationError(ErrorDetail::key_with(
                "error-detail-credential-encrypt-failed",
                vec![("message", e.to_string())],
            ))
        })?;
        let encrypted = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            output.pbData as _,
        )));
        Ok(encrypted)
    }
}

/// Decrypts with DPAPI (`CRYPTPROTECT_UI_FORBIDDEN`).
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
            AppError::AuthenticationError(ErrorDetail::key_with(
                "error-detail-credential-decrypt-failed",
                vec![("message", e.to_string())],
            ))
        })?;
        let decrypted = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            output.pbData as _,
        )));
        Ok(decrypted)
    }
}
