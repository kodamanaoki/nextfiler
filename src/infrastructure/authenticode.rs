//! Verification of Authenticode signatures (#1240). The implementation of
//! [`SignatureVerifier`](crate::application::file_signature::SignatureVerifier) that calls
//! `WinVerifyTrust` directly.
//!
//! **The difference from the OS property sheet is that "it reaches a conclusion".** The shell's
//! `デジタル署名` (Digital Signatures) tab only shows the certificates and does not say valid or
//! invalid. Here the trust decision of `WinVerifyTrust` (revocation, an untrusted root, a
//! modification after signing) is brought back as the conclusion as is.
//!
//! **It must not be called from the UI thread.** Revocation checking (CRL / OCSP) goes out to the
//! network, so on a slow route it blocks for seconds (#1198 / #1206 / #1214). It may be called only
//! from `FileHashJob` (the Concurrent lane).
//!
//! The verification state (`hWVTStateData`), once opened with `WTD_STATEACTION_VERIFY`, **must**
//! be closed with `WTD_STATEACTION_CLOSE`. If it is not closed, the handle leaks together with the
//! certificate chain.
//!
//! **When there is no embedded signature, catalog signatures are looked up too.**
//! `WTD_CHOICE_FILE` looks only at the signature embedded in the file itself, so with that alone
//! the Windows system binaries and drivers (which are signed only through a catalog) would be
//! **wrongly asserted** as "Not signed". The OS sheet merely does not show the tab for such files
//! and does not say "there is none", but this is a screen that reaches a conclusion, so it has no
//! option to stay silent.

use crate::application::file_signature::{
    FileIdentity, SignatureReport, SignatureTrust, SignatureVerifier,
};
use crate::domain::error::AppError;
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use crate::infrastructure::win32_path;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::SystemTime;
use windows::Win32::Foundation::{
    CERT_E_CHAINING, CERT_E_EXPIRED, CERT_E_PURPOSE, CERT_E_REVOKED, CERT_E_UNTRUSTEDROOT,
    CERT_E_UNTRUSTEDTESTROOT, CERT_E_WRONG_USAGE, CRYPT_E_REVOCATION_OFFLINE,
    CRYPT_E_SECURITY_SETTINGS, GENERIC_READ, GetLastError, HANDLE, HWND, TRUST_E_BAD_DIGEST,
    TRUST_E_EXPLICIT_DISTRUST, TRUST_E_NOSIGNATURE, TRUST_E_PROVIDER_UNKNOWN,
    TRUST_E_SUBJECT_FORM_UNKNOWN, TRUST_E_SUBJECT_NOT_TRUSTED,
};
use windows::Win32::Security::Cryptography::Catalog::{
    CATALOG_INFO, CryptCATAdminAcquireContext2, CryptCATAdminCalcHashFromFileHandle2,
    CryptCATAdminEnumCatalogFromHash, CryptCATAdminReleaseCatalogContext,
    CryptCATAdminReleaseContext, CryptCATCatalogInfoFromContext,
};
use windows::Win32::Security::Cryptography::{CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW};
use windows::Win32::Security::WinTrust::{
    CRYPT_PROVIDER_SGNR, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_CATALOG_INFO, WINTRUST_DATA,
    WINTRUST_DATA_0, WINTRUST_DATA_UNION_CHOICE, WINTRUST_FILE_INFO, WTD_CHOICE_CATALOG,
    WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, WTD_REVOKE_WHOLECHAIN,
    WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvCertFromChain,
    WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_BASIC_INFO, FILE_FLAGS_AND_ATTRIBUTES, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FileBasicInfo,
    FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx, OPEN_EXISTING,
};
use windows::core::{Owned, PCWSTR, w};

/// The "show no UI" mark (`INVALID_HANDLE_VALUE`) passed as the `hwnd` of `WinVerifyTrust`.
///
/// It is **always** specified together with `WTD_UI_NONE`. It is called from a job thread, so if a
/// dialog asking about trust in a certificate appeared, nobody could answer it and it would hang.
const NO_UI_WINDOW: HWND = HWND(-1isize as *mut core::ffi::c_void);

/// The upper limit when reading the display name of a certificate. `CertGetNameStringW` returns
/// the required length so this is not needed in principle, but it limits the amount allocated if
/// an abnormal length is returned for a broken certificate.
const MAX_NAME_CHARS: usize = 1024;

pub struct AuthenticodeVerifier;

/// Builds the UTF-16 (NUL-terminated) passed to Win32 for verification. A path with a NUL in the
/// middle gives `None`.
///
/// The target is an actual item held from a listing, so it goes through
/// [`win32_path::existing_item_wide`] (satisfying the long paths of #1327 and the abnormal names of
/// #1727 at the same time). With the default conversion, `C:\dir\dot.` resolves to `C:\dir\dot` in
/// the normal namespace, so if a signed `dot` exists next to it, **that signature would be reported
/// as this item's** — it is quiet because it is not a write, but a false report betrays the very
/// conclusion of the screen, "the signature was checked".
///
/// It is made the verbatim form so that it works beyond `MAX_PATH` (260) (#1327). The same buffer
/// goes to both `CreateFileW` (kernel32) and `WinVerifyTrust` (wintrust), and it has been confirmed
/// by measurement that **wintrust also accepts `\\?\`** — both the `WTD_CHOICE_FILE` route
/// (`a_signed_system_binary_yields_signer_chain_and_timestamp`) and the `WTD_CHOICE_CATALOG` route
/// (`a_catalog_signed_binary_is_not_reported_as_unsigned`) can read the signature even when
/// verbatim. This differs from the shell API (which gives `E_INVALIDARG` regardless of length).
///
/// A NUL in the middle is rejected first because the moment it becomes a `PCWSTR` it is a different
/// path. Saying "it was not verified" is better than silently verifying a different file.
fn verification_wide(path: &Path) -> Option<Vec<u16>> {
    if path.as_os_str().encode_wide().any(|u| u == 0) {
        return None;
    }
    Some(win32_path::existing_item_wide(path))
}

impl SignatureVerifier for AuthenticodeVerifier {
    fn verify(&self, path: &Path) -> Result<SignatureReport, AppError> {
        let Some(wide) = verification_wide(path) else {
            return Err(AppError::InvalidPath(path.display().to_string().into()));
        };

        let embedded = unsafe { verify_embedded(&wide) };
        // **Look up the catalog only when there is no embedded signature.** If a signature is
        // attached the conclusion is already reached and there is no need to consult the catalog
        // (which would mean hashing the file once more).
        if embedded.trust != SignatureTrust::NoSignature {
            return Ok(embedded);
        }
        Ok(unsafe { verify_catalog(&wide) }.unwrap_or(embedded))
    }

    fn identity(&self, path: &Path) -> Option<FileIdentity> {
        unsafe { file_identity(&verification_wide(path)?) }
    }
}

/// Takes a marker of the actual item.
///
/// **Opens with only `FILE_READ_ATTRIBUTES`.** Requesting read permission would fail to get the
/// marker for a file without permission and fall to "cannot be confirmed". All 3 kinds of sharing
/// are allowed so that other processes' reads, writes and deletions are not obstructed (the
/// outside world must not be stopped for the sake of verification).
///
/// # Safety
/// `wide` must be a NUL-terminated path.
unsafe fn file_identity(wide: &[u16]) -> Option<FileIdentity> {
    unsafe {
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;
        // Hand the ownership to the wrapper so that `CloseHandle` is never forgotten on any route
        // from here on (#2182).
        let handle = Owned::new(handle);

        let mut id = FILE_ID_INFO::default();
        GetFileInformationByHandleEx(
            *handle,
            FileIdInfo,
            &mut id as *mut FILE_ID_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
        .ok()?;

        let mut basic = FILE_BASIC_INFO::default();
        GetFileInformationByHandleEx(
            *handle,
            FileBasicInfo,
            &mut basic as *mut FILE_BASIC_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
        .ok()?;

        let mut standard = FILE_STANDARD_INFO::default();
        GetFileInformationByHandleEx(
            *handle,
            FileStandardInfo,
            &mut standard as *mut FILE_STANDARD_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
        .ok()?;

        Some(FileIdentity {
            volume: id.VolumeSerialNumber,
            file_id: id.FileId.Identifier,
            size: standard.EndOfFile as u64,
            last_write: basic.LastWriteTime,
            change_time: basic.ChangeTime,
        })
    }
}

/// The raw result of `WinVerifyTrust`. The material before it is mapped to a verdict.
struct RawVerdict {
    status: i32,
    /// Meaningful only for `TRUST_E_NOSIGNATURE` (see [`classify`]).
    last_error: i32,
    chain: Vec<String>,
    timestamp: Option<SystemTime>,
}

/// Opens the verification state, extracts the verdict and the contents, and **always closes it**.
///
/// The structure that `union` points to (`WINTRUST_FILE_INFO` / `WINTRUST_CATALOG_INFO`) must be
/// kept alive by the caller throughout the call of this function.
///
/// # Safety
/// The content of `union` must correspond to `choice`, and what it points to must be valid.
unsafe fn run_verify(union: WINTRUST_DATA_0, choice: WINTRUST_DATA_UNION_CHOICE) -> RawVerdict {
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        // Apply the revocation check to the whole chain. **Turning this off would lose the reason
        // this module exists (reaching a conclusion on trust)** — showing a distribution signed
        // with a revoked certificate as "Valid" is worse than not judging. The root itself is
        // excluded because it is self-signed and has no notion of revocation.
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: choice,
        Anonymous: union,
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;

    unsafe {
        let status = WinVerifyTrust(
            NO_UI_WINDOW,
            &mut action,
            &mut data as *mut WINTRUST_DATA as *mut core::ffi::c_void,
        );
        // `TRUST_E_NOSIGNATURE` is returned both for "there is no signature" and for "there is a
        // signature but it cannot be read". The distinction shows only in the `GetLastError`
        // right after (the same procedure as the MSDN verification sample), so read it before
        // making any other Win32 call.
        let last_error = GetLastError().0 as i32;
        let (chain, timestamp) = collect_details(data.hWVTStateData);

        // Always close the verification state that was opened. If it is forgotten, it leaks
        // together with the certificate chain.
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(
            NO_UI_WINDOW,
            &mut action,
            &mut data as *mut WINTRUST_DATA as *mut core::ffi::c_void,
        );

        RawVerdict {
            status,
            last_error,
            chain,
            timestamp,
        }
    }
}

/// Maps the raw result to a [`SignatureReport`].
///
/// It never happens that the contents of a signature remain although "no signature" was decided
/// (if the signer cannot be obtained, the chain and the countersignature come back empty too), but
/// **guarding only one side does not make an invariant**. A display where a signer or a timestamp
/// is listed right after "Not signed" is the kind of contradiction this screen must not show, so the
/// verdict and the contents are aligned here at once.
fn to_report(verdict: RawVerdict, catalog: bool) -> SignatureReport {
    let trust = classify(verdict.status, verdict.last_error);
    let (chain, timestamp) = if trust.has_signature() {
        (verdict.chain, verdict.timestamp)
    } else {
        (Vec::new(), None)
    };
    SignatureReport {
        trust,
        chain,
        timestamp,
        catalog,
    }
}

/// Verifies the signature embedded in the file.
///
/// # Safety
/// `wide` must be a NUL-terminated path.
unsafe fn verify_embedded(wide: &[u16]) -> SignatureReport {
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wide.as_ptr()),
        hFile: HANDLE::default(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    // SAFETY: `file_info` / `wide` are referenced only while this function is alive and do not
    // move during the call.
    let verdict = unsafe {
        run_verify(
            WINTRUST_DATA_0 {
                pFile: &mut file_info,
            },
            WTD_CHOICE_FILE,
        )
    };
    to_report(verdict, false)
}

/// Looks up the catalog the file belongs to and verifies it. `None` if no catalog is found.
///
/// **Without this, a Windows system binary or driver would be wrongly asserted as "Not signed".**
/// Whereas `WTD_CHOICE_FILE` looks only at the embedded signature, this route finds the catalog
/// the file belongs to from the hash of the file and verifies the signature of that catalog.
///
/// It hashes the file once more (`CryptCATAdminCalcHashFromFileHandle2`), so call it only when it
/// is known that there is no embedded signature.
///
/// # Safety
/// `wide` must be a NUL-terminated path.
unsafe fn verify_catalog(wide: &[u16]) -> Option<SignatureReport> {
    unsafe {
        let mut admin: isize = 0;
        // Target SHA-256 catalogs (the SHA-1 version, `CryptCATAdminAcquireContext`, cannot look up
        // the catalogs of the current Windows).
        CryptCATAdminAcquireContext2(&mut admin, None, w!("SHA256"), None, None).ok()?;
        let admin = CatAdminHandle(admin);

        // Allow all 3 kinds of sharing. It is opened only for verification, so it must not obstruct
        // other processes' reads, writes and deletions.
        let file = CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;
        let file = Owned::new(file);

        // The first call is to obtain the required length, and it **returns a failure** as the
        // buffer is insufficient. Using `?` here would mean always giving up.
        let mut hash_len: u32 = 0;
        let _ = CryptCATAdminCalcHashFromFileHandle2(admin.0, *file, &mut hash_len, None, None);
        if hash_len == 0 {
            return None;
        }
        let mut hash = vec![0u8; hash_len as usize];
        CryptCATAdminCalcHashFromFileHandle2(
            admin.0,
            *file,
            &mut hash_len,
            Some(hash.as_mut_ptr()),
            None,
        )
        .ok()?;

        let catalog = CryptCATAdminEnumCatalogFromHash(admin.0, &hash, None, None);
        if catalog == 0 {
            // It belongs to no catalog, i.e. it is really unsigned.
            return None;
        }
        let catalog = CatalogContext {
            admin: admin.0,
            context: catalog,
        };

        let mut info = CATALOG_INFO {
            cbStruct: std::mem::size_of::<CATALOG_INFO>() as u32,
            ..Default::default()
        };
        CryptCATCatalogInfoFromContext(catalog.context, &mut info, 0).ok()?;

        // The member tag is the uppercase hexadecimal notation of the file hash (the item name
        // inside the catalog).
        let mut tag: Vec<u16> = hex_upper(&hash).encode_utf16().collect();
        tag.push(0);

        let mut catalog_info = WINTRUST_CATALOG_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_CATALOG_INFO>() as u32,
            pcwszCatalogFilePath: PCWSTR(info.wszCatalogFile.as_ptr()),
            pcwszMemberTag: PCWSTR(tag.as_ptr()),
            pcwszMemberFilePath: PCWSTR(wide.as_ptr()),
            hMemberFile: *file,
            pbCalculatedFileHash: hash.as_mut_ptr(),
            cbCalculatedFileHash: hash_len,
            hCatAdmin: admin.0,
            ..Default::default()
        };
        let verdict = run_verify(
            WINTRUST_DATA_0 {
                pCatalog: &mut catalog_info,
            },
            WTD_CHOICE_CATALOG,
        );
        Some(to_report(verdict, true))
    }
}

/// The handle of `CryptCATAdminAcquireContext2`. Held so that it is **always released even on an
/// early return**.
struct CatAdminHandle(isize);

impl Drop for CatAdminHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CryptCATAdminReleaseContext(self.0, 0);
        }
    }
}

/// The catalog context that `CryptCATAdminEnumCatalogFromHash` returned.
struct CatalogContext {
    admin: isize,
    context: isize,
}

impl Drop for CatalogContext {
    fn drop(&mut self) {
        unsafe {
            let _ = CryptCATAdminReleaseCatalogContext(self.admin, self.context, 0);
        }
    }
}

/// Converts a byte sequence to uppercase hexadecimal (the notation of the catalog's member tag).
fn hex_upper(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        // `write!` to a `String` does not fail.
        let _ = write!(s, "{b:02X}");
    }
    s
}

/// Maps the return value of `WinVerifyTrust` (and the `GetLastError` for `TRUST_E_NOSIGNATURE`) to
/// a verdict.
///
/// **The HRESULT is not passed to the UI as is.** The action the user should take is completely
/// different for "there is no signature", "it has been tampered with" and "the root is not
/// trusted", so it is folded into meaningful units before being handed over. A value not in the
/// table is carried along with its value as [`SignatureTrust::Other`] (collapsing it would lose the
/// reason).
///
/// It is made a pure function that does not call Win32 because this mapping table is the substance
/// of the verdict — if it took a shape that cannot be checked without preparing real files, a mix-up
/// would go unnoticed.
fn classify(status: i32, last_error: i32) -> SignatureTrust {
    // `HRESULT` constants cannot be written in a pattern as they are (field access is not allowed),
    // so they are mapped to i32 consts and then matched.
    const NO_SIGNATURE: i32 = TRUST_E_NOSIGNATURE.0;
    const FORM_UNKNOWN: i32 = TRUST_E_SUBJECT_FORM_UNKNOWN.0;
    const PROVIDER_UNKNOWN: i32 = TRUST_E_PROVIDER_UNKNOWN.0;
    const BAD_DIGEST: i32 = TRUST_E_BAD_DIGEST.0;
    const EXPLICIT_DISTRUST: i32 = TRUST_E_EXPLICIT_DISTRUST.0;
    const UNTRUSTED_ROOT: i32 = CERT_E_UNTRUSTEDROOT.0;
    const UNTRUSTED_TEST_ROOT: i32 = CERT_E_UNTRUSTEDTESTROOT.0;
    const EXPIRED: i32 = CERT_E_EXPIRED.0;
    const REVOKED: i32 = CERT_E_REVOKED.0;
    const REVOCATION_OFFLINE: i32 = CRYPT_E_REVOCATION_OFFLINE.0;
    const NOT_TRUSTED: i32 = TRUST_E_SUBJECT_NOT_TRUSTED.0;
    const CHAINING: i32 = CERT_E_CHAINING.0;
    const PURPOSE: i32 = CERT_E_PURPOSE.0;
    const WRONG_USAGE: i32 = CERT_E_WRONG_USAGE.0;
    const SECURITY_SETTINGS: i32 = CRYPT_E_SECURITY_SETTINGS.0;

    if status == 0 {
        return SignatureTrust::Trusted;
    }
    match status {
        // "There is no signature" and "there is a signature but it is broken" are separated only
        // here.
        NO_SIGNATURE => match last_error {
            NO_SIGNATURE | FORM_UNKNOWN | PROVIDER_UNKNOWN => SignatureTrust::NoSignature,
            _ => SignatureTrust::Malformed,
        },
        // This format is outside Authenticode (it cannot carry a signature).
        FORM_UNKNOWN | PROVIDER_UNKNOWN => SignatureTrust::NotApplicable,
        // The file changed after it was signed. **The heaviest fact on this screen.**
        BAD_DIGEST => SignatureTrust::BadDigest,
        EXPLICIT_DISTRUST => SignatureTrust::ExplicitDistrust,
        UNTRUSTED_ROOT | UNTRUSTED_TEST_ROOT => SignatureTrust::UntrustedRoot,
        EXPIRED => SignatureTrust::Expired,
        REVOKED => SignatureTrust::Revoked,
        // Whether it is revoked is **unknown**. It can be called neither "Valid" nor "revoked".
        REVOCATION_OFFLINE => SignatureTrust::RevocationUnavailable,
        NOT_TRUSTED | CHAINING | PURPOSE | WRONG_USAGE | SECURITY_SETTINGS => {
            SignatureTrust::NotTrusted
        }
        // The file cannot be opened (it vanished, it is locked) and the like. It is not a problem
        // of the signature, so it is not called "not trusted" and the value is shown as is.
        _ => SignatureTrust::Other(status),
    }
}

/// Extracts the signer, the certificate chain and the timestamp from the verification state.
///
/// If there is no signature the signer cannot be obtained and the result is `(empty, None)`.
/// **The verdict itself is decided by the caller from the return value of `WinVerifyTrust`**, so
/// even if this is empty it does not necessarily mean "there is no signature" (with a broken
/// signature only the verdict comes out).
///
/// # Safety
/// `state` must be a valid verification state that `WTD_STATEACTION_VERIFY` returned and that has
/// not been closed yet.
unsafe fn collect_details(state: HANDLE) -> (Vec<String>, Option<SystemTime>) {
    if state.is_invalid() {
        return (Vec::new(), None);
    }
    unsafe {
        let prov = WTHelperProvDataFromStateData(state);
        if prov.is_null() {
            return (Vec::new(), None);
        }
        // Several signatures can be attached (dual signing), but the verdict is given for the first
        // one that `WinVerifyTrust` chose, so the display is matched to it.
        let signer = WTHelperGetProvSignerFromChain(prov, 0, false, 0);
        if signer.is_null() {
            return (Vec::new(), None);
        }

        let chain = (0..(*signer).csCertChain)
            .filter_map(|index| {
                let cert = WTHelperGetProvCertFromChain(signer, index);
                if cert.is_null() {
                    return None;
                }
                cert_display_name((*cert).pCert)
            })
            .collect();

        (chain, timestamp_of(signer))
    }
}

/// The time of the countersignature (timestamp). `None` if there is none.
///
/// The signer's own `sftVerifyAsOf` **becomes the current time when there is no timestamp**, so it
/// cannot be used (it would look as if it was "signed today"). The time is taken only when a
/// countersignature exists.
///
/// # Safety
/// `signer` must point to a valid `CRYPT_PROVIDER_SGNR`.
unsafe fn timestamp_of(signer: *mut CRYPT_PROVIDER_SGNR) -> Option<SystemTime> {
    unsafe {
        if (*signer).csCounterSigners == 0 || (*signer).pasCounterSigners.is_null() {
            return None;
        }
        filetime_to_system_time((*(*signer).pasCounterSigners).sftVerifyAsOf)
    }
}

/// The display name of a certificate (the `CN` if there is one, otherwise another name attribute).
/// `None` if empty.
///
/// # Safety
/// `cert` must point to a valid `CERT_CONTEXT`.
unsafe fn cert_display_name(
    cert: *const windows::Win32::Security::Cryptography::CERT_CONTEXT,
) -> Option<String> {
    if cert.is_null() {
        return None;
    }
    unsafe {
        // First ask for the required length (the number of characters including the terminating
        // NUL). When there is no name, 1 is returned.
        let len = CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, None) as usize;
        if len <= 1 {
            return None;
        }
        let mut buf = vec![0u16; len.min(MAX_NAME_CHARS)];
        let written =
            CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut buf))
                as usize;
        if written <= 1 {
            return None;
        }
        // The return value is the number of characters including the terminating NUL.
        let name = String::from_utf16_lossy(&buf[..written - 1]);
        (!name.trim().is_empty()).then_some(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::CRYPT_E_FILE_ERROR;

    /// Only `S_OK` (0) is a success. **`GetLastError` is not looked at** — a success would turn into
    /// a failure because of a value left by an unrelated API called just before.
    #[test]
    fn success_is_trusted_regardless_of_last_error() {
        assert_eq!(classify(0, 0), SignatureTrust::Trusted);
        assert_eq!(
            classify(0, TRUST_E_BAD_DIGEST.0),
            SignatureTrust::Trusted,
            "with S_OK, last_error is irrelevant"
        );
    }

    /// **`TRUST_E_NOSIGNATURE` has 2 meanings.** "There is no signature" and "there is a signature
    /// but it cannot be read" are separated only by `GetLastError`, and if the latter were displayed
    /// as "Not signed", a broken signature (i.e. a state to be suspicious of) would look like "merely
    /// unsigned".
    #[test]
    fn no_signature_and_malformed_signature_are_distinguished_by_last_error() {
        for last in [
            TRUST_E_NOSIGNATURE.0,
            TRUST_E_SUBJECT_FORM_UNKNOWN.0,
            TRUST_E_PROVIDER_UNKNOWN.0,
        ] {
            assert_eq!(
                classify(TRUST_E_NOSIGNATURE.0, last),
                SignatureTrust::NoSignature,
                "last_error={last:#x}"
            );
        }
        assert_eq!(
            classify(TRUST_E_NOSIGNATURE.0, CRYPT_E_FILE_ERROR.0),
            SignatureTrust::Malformed
        );
    }

    /// The HRESULTs that can actually be returned must each fall to a **different** verdict. If they
    /// collapsed into the same verdict, the distinction between "revoked" and "unknown whether
    /// revoked" would vanish.
    #[test]
    fn known_failures_map_to_distinct_verdicts() {
        let cases = [
            (
                TRUST_E_SUBJECT_FORM_UNKNOWN.0,
                SignatureTrust::NotApplicable,
            ),
            (TRUST_E_BAD_DIGEST.0, SignatureTrust::BadDigest),
            (
                TRUST_E_EXPLICIT_DISTRUST.0,
                SignatureTrust::ExplicitDistrust,
            ),
            (CERT_E_UNTRUSTEDROOT.0, SignatureTrust::UntrustedRoot),
            (CERT_E_UNTRUSTEDTESTROOT.0, SignatureTrust::UntrustedRoot),
            (CERT_E_EXPIRED.0, SignatureTrust::Expired),
            (CERT_E_REVOKED.0, SignatureTrust::Revoked),
            (
                CRYPT_E_REVOCATION_OFFLINE.0,
                SignatureTrust::RevocationUnavailable,
            ),
            (TRUST_E_SUBJECT_NOT_TRUSTED.0, SignatureTrust::NotTrusted),
            (CERT_E_CHAINING.0, SignatureTrust::NotTrusted),
            (CERT_E_PURPOSE.0, SignatureTrust::NotTrusted),
            (CERT_E_WRONG_USAGE.0, SignatureTrust::NotTrusted),
            (CRYPT_E_SECURITY_SETTINGS.0, SignatureTrust::NotTrusted),
        ];
        for (status, expected) in cases {
            assert_eq!(classify(status, 0), expected, "status={status:#x}");
        }
        // The 3 states of revocation (revoked / not revoked / unknown) must not be folded together.
        assert_ne!(
            classify(CERT_E_REVOKED.0, 0),
            classify(CRYPT_E_REVOCATION_OFFLINE.0, 0)
        );
    }

    /// An unknown HRESULT is carried back together with its value. **Collapsing it would leave only
    /// "we do not know why it is no good".**
    #[test]
    fn unknown_status_keeps_the_code() {
        let status = 0x8007_0005_u32 as i32; // E_ACCESSDENIED
        assert_eq!(classify(status, 0), SignatureTrust::Other(status));
    }

    /// A format that cannot carry a signature is "not applicable". **It is not "Not signed"** — if
    /// "Not signed" appeared every time for text and images, the fact that really should be seen,
    /// that an executable is unsigned, would be buried among them.
    #[test]
    fn a_plain_data_file_is_reported_as_not_applicable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"not signed").unwrap();

        // Call it repeatedly: this is also a route that breaks if the verification state was not
        // closed.
        for _ in 0..3 {
            let report = AuthenticodeVerifier.verify(&path).unwrap();
            assert_eq!(report.trust, SignatureTrust::NotApplicable);
            assert!(report.chain.is_empty());
            assert_eq!(report.timestamp, None);
        }
    }

    /// From an actually signed file, the signer, the certificate chain and the timestamp can be
    /// extracted (the `WTHelper*` wiring is alive).
    ///
    /// **The trust verdict itself is not asserted.** Revocation checking goes out to the network, so
    /// in a blocked environment it does not become `Trusted`. What is to be confirmed here is
    /// "whether the signature is found and its contents can be read". The target is
    /// `kernel32.dll`, which has an embedded signature, rather than `notepad.exe` and the like,
    /// which have only catalog signatures (`WTD_CHOICE_FILE` does not look up catalogs).
    #[test]
    fn a_signed_system_binary_yields_signer_chain_and_timestamp() {
        let path = std::path::Path::new(r"C:\Windows\System32\kernel32.dll");
        if !path.exists() {
            return;
        }
        let report = AuthenticodeVerifier.verify(path).unwrap();

        assert!(
            report.trust.has_signature(),
            "a signed binary was judged unsigned: {:?}",
            report.trust
        );
        assert!(
            report.chain.len() >= 2,
            "the chain from the signer to the root was not obtained: {:?}",
            report.chain
        );
        assert!(
            report.chain.iter().all(|n| !n.trim().is_empty()),
            "there is a certificate with an empty name: {:?}",
            report.chain
        );
        assert!(
            report.timestamp.is_some(),
            "the countersignature (timestamp) was not extracted"
        );
        assert!(
            !report.catalog,
            "it is an embedded signature, so not a catalog"
        );
    }

    /// **A file that has only a catalog signature is not called "Not signed"** (review finding P1).
    ///
    /// `notepad.exe` is signed only through a Windows catalog, and looks unsigned to
    /// `WTD_CHOICE_FILE`, which looks only at embedded signatures. If this fails, the opposite
    /// conclusion would be displayed for ordinary Windows binaries and drivers (`sys` is included in
    /// `is_normally_signed`).
    #[test]
    fn a_catalog_signed_binary_is_not_reported_as_unsigned() {
        let path = std::path::Path::new(r"C:\Windows\System32\notepad.exe");
        if !path.exists() {
            return;
        }
        let report = AuthenticodeVerifier.verify(path).unwrap();

        assert!(
            report.trust.has_signature(),
            "a catalog signature was overlooked and it was judged unsigned: {:?}",
            report.trust
        );
        assert!(
            report.catalog,
            "the fact that it was verified through a catalog does not reach the caller"
        );
        assert!(
            !report.chain.is_empty(),
            "the signer of the catalog was not obtained: {:?}",
            report.chain
        );
    }

    /// A genuinely unsigned file that belongs to no catalog stays "no signature", as before. A
    /// confirmation that **adding the catalog search does not tip everything over to "signed"**.
    #[test]
    fn a_genuinely_unsigned_binary_stays_unsigned() {
        let path = std::env::current_exe().unwrap();
        let report = AuthenticodeVerifier.verify(&path).unwrap();

        assert_eq!(
            report.trust,
            SignatureTrust::NoSignature,
            "the test binary built by ourselves is not signed"
        );
        assert!(!report.catalog);
    }

    /// **Even if it is replaced with a file of the same size and the modification time is written
    /// back, the marker changes.** This is a route that slips through if only the size and the
    /// modification time are looked at, and if this does not work, the results of seeing different
    /// actual items with the hash and with the signature would be lined up in one row.
    #[test]
    fn a_same_size_replacement_with_a_restored_timestamp_changes_the_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload.bin");
        std::fs::write(&path, b"aaaa").unwrap();
        let original_write = std::fs::metadata(&path).unwrap().modified().unwrap();

        let before = AuthenticodeVerifier
            .identity(&path)
            .expect("the marker should be obtainable");

        // Replace (delete → create with the same size) + write back the modification time.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"bbbb").unwrap();
        set_last_write(&path, original_write);

        let after = AuthenticodeVerifier
            .identity(&path)
            .expect("the marker should be obtainable");
        assert_eq!(
            before.size, after.size,
            "the size is the same (a premise of this test)"
        );
        assert_eq!(
            before.last_write, after.last_write,
            "the modification time was also written back (a premise of this test)"
        );
        assert_ne!(
            before, after,
            "it must not be judged to be the same actual item although it was replaced"
        );
    }

    /// If it was not touched, the marker does not change (a regression guard against over-detection).
    #[test]
    fn an_untouched_file_keeps_the_same_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload.bin");
        std::fs::write(&path, b"aaaa").unwrap();

        let first = AuthenticodeVerifier.identity(&path).unwrap();
        let second = AuthenticodeVerifier.identity(&path).unwrap();
        assert_eq!(first, second);
    }

    /// The marker can be taken even for a file beyond `MAX_PATH` (260) (#1327 / PR#1703 review
    /// finding P2).
    ///
    /// What makes this hole nasty is that **the way the failure shows up is not a "verification
    /// error" but "the hash result vanishes"**. If the `CreateFileW` of `file_identity` cannot open a
    /// long path, `identity` returns `None` both before and after, and the `(before, after)`
    /// comparison of [`FileHashJob::execute`] falls to the `_` arm — "it could not be confirmed that
    /// it has not changed". That arm replaces the successful hash result with the error
    /// `file-verify-identity-unknown` and also erases the signature result, so **only the file
    /// verification feature fails** even though listing and reading both work.
    ///
    /// Taking it twice, before and after, and checking that they match is because even if only one
    /// could be taken, the comparison would fall to the `_` arm.
    ///
    /// [`FileHashJob::execute`]: crate::application::job_manager::jobs
    #[test]
    fn a_file_longer_than_max_path_still_yields_an_identity() {
        let dir = tempfile::tempdir().unwrap();
        let deep = crate::tests::long_paths::deep_dir(dir.path());
        let path = deep.join("payload.bin");
        std::fs::write(&path, b"aaaa").unwrap();

        let before = AuthenticodeVerifier
            .identity(&path)
            .expect("the marker can be taken even for a long path (if it cannot, the hash result is thrown away with it)");
        let after = AuthenticodeVerifier
            .identity(&path)
            .expect("it can be taken the second time too");
        assert_eq!(
            before, after,
            "it was not touched, so the marker does not change"
        );
    }

    /// The signature can be read even for a file beyond `MAX_PATH` (the same P2).
    ///
    /// A signed binary is copied under a long path and verified. Authenticode is a signature over
    /// the contents, so the embedded signature stays valid after copying — only whether the
    /// `WTD_CHOICE_FILE` route works with a long path shows up. A buffer with `\\?\` is also passed to
    /// `WinVerifyTrust` ([`verification_wide`]), so this doubles as a confirmation that **wintrust
    /// accepts verbatim**.
    #[test]
    fn a_signed_binary_under_a_long_path_still_reports_its_signature() {
        let source = std::path::Path::new(r"C:\Windows\System32\kernel32.dll");
        if !source.exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let deep = crate::tests::long_paths::deep_dir(dir.path());
        let copy = deep.join("kernel32.dll");
        std::fs::copy(source, &copy).expect("it can be copied to a long path");

        let report = AuthenticodeVerifier.verify(&copy).unwrap();
        assert!(
            report.trust.has_signature(),
            "a signed binary under a long path was judged unsigned: {:?}",
            report.trust
        );
        assert!(
            !report.chain.is_empty(),
            "the signer was not extracted: {:?}",
            report.chain
        );
    }

    /// Signature verification of a file with an abnormal name must not look at the **neighboring
    /// item** (#1727).
    ///
    /// With the default conversion, `C:\dir\sig.` resolves to `C:\dir\sig` in the normal namespace.
    /// If the neighbor exists, `CreateFileW` and `WinVerifyTrust` both **succeed and report the
    /// neighbor's signature** — it is quiet because it is not a write, but the very conclusion "this
    /// executable is signed" would belong to a different file.
    ///
    /// **The signed side is given the abnormal name.** With only the opposite (abnormal name =
    /// unsigned), the case where wintrust could not open an abnormal name with `\\?\` would also look
    /// "unsigned" and pass. If the signed one is placed on the abnormal-name side, the fact that a
    /// report appears is itself a confirmation that **the signature could be read with verbatim +
    /// an abnormal name**. The opposite direction (an unsigned abnormal name does not borrow the
    /// neighbor's signature) is looked at with the same pair of materials.
    #[test]
    fn signature_verification_does_not_look_at_the_normalized_neighbour() {
        use crate::tests::abnormal_names as fixture;

        let source = std::path::Path::new(r"C:\Windows\System32\kernel32.dll");
        if !source.exists() {
            return;
        }

        // The signed one has the abnormal name / the unsigned one is the neighbor.
        let dir = tempfile::tempdir().unwrap();
        let neighbour = dir.path().join("sig");
        std::fs::write(&neighbour, b"not a signed binary").expect("the neighbor can be created");
        let odd = fixture::create_file(dir.path(), "sig.");
        std::fs::copy(source, win32_path::exact_path(&odd))
            .expect("it can be copied to the abnormal name");

        let report = AuthenticodeVerifier.verify(&odd).unwrap();
        assert!(
            report.trust.has_signature(),
            "the signature on the abnormal-name side was not read (it is looking at the neighboring unsigned file): {:?}",
            report.trust
        );
        let odd_id = AuthenticodeVerifier
            .identity(&odd)
            .expect("the marker can be taken even for an abnormal name");
        let neighbour_id = AuthenticodeVerifier
            .identity(&neighbour)
            .expect("the neighbor's marker can be taken too");
        assert_ne!(
            odd_id, neighbour_id,
            "it must not take the same actual item as the neighbor"
        );

        // The opposite direction: the unsigned one has the abnormal name / the signed one is the
        // neighbor. The neighbor's signature is not reported as this item's.
        let dir = tempfile::tempdir().unwrap();
        let neighbour = dir.path().join("sig");
        std::fs::copy(source, &neighbour).expect("it can be copied to the neighbor");
        let odd = fixture::create_file(dir.path(), "sig.");
        std::fs::write(win32_path::exact_path(&odd), b"not a signed binary").expect("write");

        assert!(
            AuthenticodeVerifier
                .verify(&neighbour)
                .unwrap()
                .trust
                .has_signature(),
            "confirmation of the material: the neighbor must be signed"
        );
        let report = AuthenticodeVerifier.verify(&odd).unwrap();
        assert!(
            !report.trust.has_signature(),
            "the neighbor's signature must not be reported as this item's: {:?}",
            report.trust
        );
    }

    /// The marker of a nonexistent file cannot be taken (i.e. the caller treats it as "cannot be
    /// confirmed").
    #[test]
    fn a_missing_file_has_no_identity() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            AuthenticodeVerifier.identity(&dir.path().join("nope")),
            None
        );
    }

    /// A helper that writes back only the modification time (`SetFileTime`).
    fn set_last_write(path: &std::path::Path, time: SystemTime) {
        use crate::infrastructure::filetime_utils::system_time_to_filetime;
        use windows::Win32::Storage::FileSystem::{FILE_GENERIC_WRITE, SetFileTime};

        // Go through the same conversion as the code under test. If only this were in the normal
        // form, the checks that use the long-path (#1327) or abnormal-name (#1727) materials would
        // fail because of **the helper's circumstances**, not a "hole in the implementation".
        let wide = win32_path::existing_item_wide(path);
        let ft = system_time_to_filetime(time).unwrap();
        unsafe {
            let handle = CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
            .unwrap();
            let handle = Owned::new(handle);
            SetFileTime(*handle, None, None, Some(&ft)).unwrap();
        }
    }

    /// It does not fail even for a nonexistent path (it returns an `Err`, or a verdict equivalent to
    /// no signature).
    #[test]
    fn verifying_a_missing_file_does_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let report = AuthenticodeVerifier.verify(&dir.path().join("nope.exe"));
        if let Ok(report) = report {
            assert!(!matches!(report.trust, SignatureTrust::Trusted));
        }
    }
}
