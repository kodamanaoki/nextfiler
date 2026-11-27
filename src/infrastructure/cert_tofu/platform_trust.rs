//! Verifies the presented server certificate chain with the **Windows certificate store** (#1035).
//!
//! This project's TLS verification is fingerprint TOFU alone (the parent module
//! [`crate::infrastructure::cert_tofu`]) and looks at neither the public CA chain nor the host
//! name. That is right for connecting to a self-signed NAS, but it is not enough to decide "may
//! this connection be handed to an **external app** (desktop Office)". Office does not know
//! NextFiler's TOFU decision and redoes verification with schannel, so even when we are connected,
//! it drops the TLS handshake. Moreover, `ShellExecuteW` returns success at the moment the URI is
//! passed, so **the failure cannot be detected and a fallback cannot be taken** (an empty Office
//! launches and that is the end).
//!
//! So whether "it is a certificate that can be verified by the **same** Windows certificate store
//! as Office / schannel" is decided during the handshake and carried in
//! [`CapturedCert`](super::CapturedCert). A direct Office link is shown only for connections where
//! this can be decided ([`WebDavFileSystem`](crate::infrastructure::webdav_filesystem)).
//!
//! Since #3223 the verdict also **accepts the connection**: a certificate Windows verifies for the
//! host name is accepted without the TOFU prompt, in the connection dialog and in Strict
//! connections alike. A false "true" therefore no longer only misroutes an Office link; it skips
//! the prompt. A false "false" still falls to the safe side (the ordinary TOFU prompt).
//!
//! # Structure
//!
//! - [`ChainVerifier`] — an abstraction that receives only the DER chain and the host name. The
//!   caller (rustls's verifier) can stay ignorant of Win32, and tests can plug in a fake
//!   implementation.
//! - [`certificate_names`] — the leaf's subject and issuer display names and whether it is
//!   self-signed, for the confirmation text.
//! - [`WindowsChainVerifier`] — the implementation with crypt32 (`CertGetCertificateChain` +
//!   `CertVerifyCertificateChainPolicy`). The Win32 dependency is confined within this type.

use std::ffi::c_void;
use std::fmt::Debug;
use std::ptr::null_mut;
use windows::Win32::Security::Cryptography::{
    AUTHTYPE_SERVER, CERT_CHAIN_CACHE_END_CERT, CERT_CHAIN_CONTEXT, CERT_CHAIN_DISABLE_AIA,
    CERT_CHAIN_PARA, CERT_CHAIN_POLICY_BASE, CERT_CHAIN_POLICY_IGNORE_CA_REV_UNKNOWN_FLAG,
    CERT_CHAIN_POLICY_IGNORE_CTL_SIGNER_REV_UNKNOWN_FLAG,
    CERT_CHAIN_POLICY_IGNORE_END_REV_UNKNOWN_FLAG, CERT_CHAIN_POLICY_IGNORE_ROOT_REV_UNKNOWN_FLAG,
    CERT_CHAIN_POLICY_PARA, CERT_CHAIN_POLICY_SSL, CERT_CHAIN_POLICY_STATUS,
    CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY, CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
    CERT_CONTEXT, CERT_NAME_ISSUER_FLAG, CERT_NAME_SIMPLE_DISPLAY_TYPE, CERT_OPEN_STORE_FLAGS,
    CERT_STORE_ADD_ALWAYS, CERT_STORE_PROV_MEMORY, CERT_USAGE_MATCH, CRYPT_VERIFY_CERT_FLAGS,
    CRYPT_VERIFY_CERT_SIGN_ISSUER_CERT, CRYPT_VERIFY_CERT_SIGN_SUBJECT_CERT, CTL_USAGE,
    CertAddEncodedCertificateToStore, CertCloseStore, CertCompareCertificateName,
    CertCreateCertificateContext, CertFreeCertificateChain, CertFreeCertificateContext,
    CertGetCertificateChain, CertGetNameStringW, CertOpenStore, CertVerifyCertificateChainPolicy,
    CryptVerifyCertificateSignatureEx, HCERTCHAINENGINE, HCERTSTORE, HTTPSPolicyCallbackData,
    HTTPSPolicyCallbackData_0, USAGE_MATCH_TYPE_AND, X509_ASN_ENCODING, szOID_PKIX_KP_SERVER_AUTH,
};
use windows_core::{PCSTR, PSTR, PWSTR};

/// An abstraction that verifies a server certificate chain with the OS's trust settings.
///
/// The arguments are only the DER leaf + intermediate certificates (in the order the server
/// presented them) and the host name, and it depends on neither rustls nor Win32. It returns true
/// only when it can be asserted that "**even if handed to an external app, the app will make the
/// same decision**", and if it cannot decide, it falls to false. False is the safe side: the
/// browser route for Office links, and the ordinary TOFU prompt for the connection (#3223). True
/// accepts the connection without a prompt.
pub trait ChainVerifier: Debug + Send + Sync {
    /// Returns whether, taking `chain[0]` as the leaf and the rest as intermediate certificates, it
    /// can be verified as a server certificate for `host`.
    fn is_trusted(&self, chain: &[&[u8]], host: &str) -> bool;
}

/// A [`ChainVerifier`] that verifies the chain with the Windows certificate store (crypt32).
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsChainVerifier;

impl ChainVerifier for WindowsChainVerifier {
    fn is_trusted(&self, chain: &[&[u8]], host: &str) -> bool {
        match verify_chain(chain, Some(host)) {
            Ok(()) => true,
            Err(reason) => {
                // Failure is routine (a self-signed NAS is typical). The connection then goes
                // through the TOFU prompt, so it is not made a warning.
                log::debug!("certificate chain is not trusted by Windows for {host}: {reason}");
                false
            }
        }
    }
}

/// Lifetime management of a certificate context made with `CertCreateCertificateContext`.
struct CertContextGuard(*mut CERT_CONTEXT);

impl Drop for CertContextGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CertFreeCertificateContext(Some(self.0));
        }
    }
}

/// Lifetime management of a store opened with `CertOpenStore`.
struct CertStoreGuard(HCERTSTORE);

impl Drop for CertStoreGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CertCloseStore(Some(self.0), 0);
        }
    }
}

/// Lifetime management of the chain context built by `CertGetCertificateChain`.
struct CertChainGuard(*mut CERT_CHAIN_CONTEXT);

impl Drop for CertChainGuard {
    fn drop(&mut self) {
        unsafe { CertFreeCertificateChain(self.0) }
    }
}

/// The names of a leaf certificate, for the TOFU confirmation text (#3223).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CertificateNames {
    /// The subject display name (empty if the certificate carries none).
    pub subject: String,
    /// The issuer display name (empty if the certificate carries none).
    pub issuer: String,
    /// Whether the certificate is self-signed (see [`certificate_names`]).
    pub self_signed: bool,
}

/// Returns the subject and issuer display names of a leaf certificate (DER) and whether it is
/// self-signed, for the TOFU confirmation text (#3223).
///
/// The names use `CertGetNameStringW` with `CERT_NAME_SIMPLE_DISPLAY_TYPE`, which picks the most
/// readable name (CN, then SAN, ...). Returns `None` if the DER cannot be parsed. A name the
/// certificate does not carry comes back as an empty string.
///
/// `self_signed` is true only when the encoded issuer name equals the encoded subject name
/// (`CertCompareCertificateName`) **and** the signature verifies with the certificate's own public
/// key (`CryptVerifyCertificateSignatureEx`). The display names alone cannot tell: an internal CA
/// may share the leaf's CN.
pub fn certificate_names(der: &[u8]) -> Option<CertificateNames> {
    unsafe {
        let context = CertCreateCertificateContext(X509_ASN_ENCODING, der);
        if context.is_null() {
            return None;
        }
        let context = CertContextGuard(context);
        Some(CertificateNames {
            subject: display_name(context.0, 0),
            issuer: display_name(context.0, CERT_NAME_ISSUER_FLAG),
            self_signed: is_self_signed(context.0),
        })
    }
}

/// Whether the certificate names itself as issuer and its signature verifies with its own key.
///
/// # Safety
///
/// `context` must be a valid certificate context.
unsafe fn is_self_signed(context: *const CERT_CONTEXT) -> bool {
    unsafe {
        let info = (*context).pCertInfo;
        if info.is_null() {
            return false;
        }
        let same_name =
            CertCompareCertificateName(X509_ASN_ENCODING, &(*info).Subject, &(*info).Issuer)
                .as_bool();
        same_name
            && CryptVerifyCertificateSignatureEx(
                None,
                X509_ASN_ENCODING,
                CRYPT_VERIFY_CERT_SIGN_SUBJECT_CERT,
                context as *const c_void,
                CRYPT_VERIFY_CERT_SIGN_ISSUER_CERT,
                Some(context as *const c_void),
                CRYPT_VERIFY_CERT_FLAGS(0),
                None,
            )
            .is_ok()
    }
}

/// One `CertGetNameStringW` query: the length first, then the text (without the trailing NUL).
///
/// # Safety
///
/// `context` must be a valid certificate context.
unsafe fn display_name(context: *const CERT_CONTEXT, flags: u32) -> String {
    unsafe {
        let len = CertGetNameStringW(context, CERT_NAME_SIMPLE_DISPLAY_TYPE, flags, None, None);
        if len <= 1 {
            return String::new();
        }
        let mut buffer = vec![0u16; len as usize];
        let written = CertGetNameStringW(
            context,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            flags,
            None,
            Some(&mut buffer),
        );
        let written = (written as usize).min(buffer.len());
        let text = &buffer[..written];
        let text = text.strip_suffix(&[0]).unwrap_or(text);
        String::from_utf16_lossy(text)
    }
}

/// Converts to a UTF-16 buffer with a NUL appended at the end (for `PWSTR`).
fn to_wide_nul(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Builds the chain and applies the trust policy. `Ok(())` on success, otherwise returns the
/// reason.
///
/// Passing `Some` for `server_name` **also checks the host name** with the SSL policy
/// (`CERT_CHAIN_POLICY_SSL` + `AUTHTYPE_SERVER`) — fingerprint TOFU looks at the name not at all,
/// so unless a certificate that is "valid for Windows but for another host" is rejected here, it
/// fails silently after being handed to Office. `None` is `CERT_CHAIN_POLICY_BASE`, which only
/// validates the chain (an entry point for testing with the name check separated; production is
/// always `Some`).
///
/// # Requiring a usage (EKU)
///
/// `RequestedUsage` specifies **TLS server authentication** (`szOID_PKIX_KP_SERVER_AUTH`). Without
/// it, nothing is narrowed by usage, and even a "certificate issued by a trusted CA but not usable
/// for serverAuth", which schannel refuses, gets through; only this side would be true, and it
/// would fail silently on the Office side.
///
/// # Does not go out to the network
///
/// `CERT_CHAIN_DISABLE_AIA` suppresses fetching missing intermediate certificates, and the
/// revocation check is done with `CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY` = **only the cached
/// information**. The decision runs during the handshake, so starting an outbound fetch here would
/// make the connection wait that long. A server that does not send intermediate certificates gets
/// "cannot be verified", but the consequence is a fallback to the browser route and to the TOFU
/// prompt, so it falls to the safe side.
///
/// Revocation is handled asymmetrically — **those known to be revoked are rejected, and unknown
/// ones are passed** (`CERT_CHAIN_POLICY_IGNORE_*_REV_UNKNOWN_FLAG`). Since we do not go to fetch,
/// "unknown" happens routinely, and making that a failure would drop even normal certificates to
/// the browser route and kill the feature. On the other hand, passing one known from the cache to
/// be revoked would be a false positive to avoid, where schannel refuses but this side is true.
///
/// Since a true verdict accepts the connection without a prompt (#3223), this soft-fail means a
/// revoked public certificate whose revocation is not in the cache is accepted silently. That is
/// the same as a browser that does not fetch revocation online, and it is recorded as an accepted
/// risk in `docs/dev/development/security_review.md`.
fn verify_chain(chain: &[&[u8]], server_name: Option<&str>) -> Result<(), String> {
    verify_chain_with(chain, server_name, szOID_PKIX_KP_SERVER_AUTH, None)
}

/// The body of [`verify_chain`].
///
/// Only two things can be swapped out, for tests (in production the former is
/// `szOID_PKIX_KP_SERVER_AUTH` and the latter is `None` = the default chain engine = the machine's
/// trust settings):
///
/// - `usage_oid` — the requested usage (EKU). Confirms that it really is narrowed by usage
/// - `engine` — the chain engine. If a dedicated engine with its trusted roots swapped is passed,
///   the "certificate issued by a trusted CA" side can be verified **without changing the machine's
///   certificate store at all**
fn verify_chain_with(
    chain: &[&[u8]],
    server_name: Option<&str>,
    usage_oid: PCSTR,
    engine: Option<HCERTCHAINENGINE>,
) -> Result<(), String> {
    let (leaf, intermediates) = chain
        .split_first()
        .ok_or_else(|| "empty certificate chain".to_string())?;

    unsafe {
        let leaf_context = CertCreateCertificateContext(X509_ASN_ENCODING, leaf);
        if leaf_context.is_null() {
            return Err(format!(
                "CertCreateCertificateContext failed: {}",
                windows_core::Error::from_thread()
            ));
        }
        let leaf_context = CertContextGuard(leaf_context);

        // Put the intermediate certificates in a temporary memory store, and pass it as the
        // additional store for building the chain.
        let store = CertOpenStore(
            CERT_STORE_PROV_MEMORY,
            X509_ASN_ENCODING,
            None,
            CERT_OPEN_STORE_FLAGS(0),
            None,
        )
        .map_err(|e| format!("CertOpenStore failed: {e}"))?;
        let store = CertStoreGuard(store);
        for der in intermediates {
            CertAddEncodedCertificateToStore(
                Some(store.0),
                X509_ASN_ENCODING,
                der,
                CERT_STORE_ADD_ALWAYS,
                None,
            )
            .map_err(|e| format!("CertAddEncodedCertificateToStore failed: {e}"))?;
        }

        // The requested usage. `para` points at it, so keep it alive until the chain is built.
        let mut usages = [PSTR(usage_oid.0.cast_mut())];
        let para = CERT_CHAIN_PARA {
            cbSize: size_of::<CERT_CHAIN_PARA>() as u32,
            RequestedUsage: CERT_USAGE_MATCH {
                dwType: USAGE_MATCH_TYPE_AND,
                Usage: CTL_USAGE {
                    cUsageIdentifier: usages.len() as u32,
                    rgpszUsageIdentifier: usages.as_mut_ptr(),
                },
            },
            ..Default::default()
        };
        let mut chain_context: *mut CERT_CHAIN_CONTEXT = null_mut();
        CertGetCertificateChain(
            engine,
            leaf_context.0,
            None,
            Some(store.0),
            &para,
            CERT_CHAIN_CACHE_END_CERT
                | CERT_CHAIN_DISABLE_AIA
                | CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT
                | CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY,
            None,
            &mut chain_context,
        )
        .map_err(|e| format!("CertGetCertificateChain failed: {e}"))?;
        let chain_context = CertChainGuard(chain_context);

        // The additional parameters of the SSL policy. `policy_para` points at them, so keep them
        // alive until verification.
        let mut name = server_name.map(to_wide_nul).unwrap_or_default();
        let mut ssl_para = HTTPSPolicyCallbackData {
            Anonymous: HTTPSPolicyCallbackData_0 {
                cbStruct: size_of::<HTTPSPolicyCallbackData>() as u32,
            },
            dwAuthType: AUTHTYPE_SERVER,
            fdwChecks: 0,
            pwszServerName: PWSTR(name.as_mut_ptr()),
        };
        // Allow only revocation "unknown" (it happens routinely since we do not go to fetch). Those
        // known to be revoked are not passed.
        let ignore_unknown_revocation = CERT_CHAIN_POLICY_IGNORE_END_REV_UNKNOWN_FLAG
            | CERT_CHAIN_POLICY_IGNORE_CA_REV_UNKNOWN_FLAG
            | CERT_CHAIN_POLICY_IGNORE_CTL_SIGNER_REV_UNKNOWN_FLAG
            | CERT_CHAIN_POLICY_IGNORE_ROOT_REV_UNKNOWN_FLAG;
        let (policy_oid, policy_para) = match server_name {
            Some(_) => (
                CERT_CHAIN_POLICY_SSL,
                CERT_CHAIN_POLICY_PARA {
                    cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
                    dwFlags: ignore_unknown_revocation,
                    pvExtraPolicyPara: std::ptr::from_mut(&mut ssl_para).cast(),
                },
            ),
            None => (
                CERT_CHAIN_POLICY_BASE,
                CERT_CHAIN_POLICY_PARA {
                    cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
                    dwFlags: ignore_unknown_revocation,
                    pvExtraPolicyPara: null_mut(),
                },
            ),
        };

        let mut status = CERT_CHAIN_POLICY_STATUS {
            cbSize: size_of::<CERT_CHAIN_POLICY_STATUS>() as u32,
            ..Default::default()
        };
        let called = CertVerifyCertificateChainPolicy(
            policy_oid,
            chain_context.0,
            &policy_para,
            &mut status,
        );
        if !called.as_bool() {
            return Err(format!(
                "CertVerifyCertificateChainPolicy failed: {}",
                windows_core::Error::from_thread()
            ));
        }
        if status.dwError != 0 {
            return Err(format!("chain policy error 0x{:08X}", status.dwError));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use windows::Win32::Security::Cryptography::{
        CERT_CHAIN_ENGINE_CONFIG, CertCloseStore, CertCreateCertificateChainEngine,
        CertEnumCertificatesInStore, CertFreeCertificateChainEngine, CertOpenSystemStoreW,
    };

    /// The DER of a self-signed certificate (CN / SAN = `nextfiler-selfsigned.invalid`, valid until
    /// the year 2120).
    ///
    /// It is not chained to any CA, so it **can never** be verified on Windows. So that the result
    /// does not change by expiry, one valid far into the future is placed as a fixed value
    /// (generating one needs a private key, and doing it at run time would slow the test by the key
    /// generation).
    const SELF_SIGNED_DER_BASE64: &str = concat!(
        "MIIC/jCCAeagAwIBAgIJAIcx8KcwNjp+MA0GCSqGSIb3DQEBCwUAMCcxJTAjBgNVBAMTHG5leHRmaWxlci1zZWxmc2ln",
        "bmVkLmludmFsaWQwIBcNMjAwMTAxMDAwMDAwWhgPMjEyMDAxMDEwMDAwMDBaMCcxJTAjBgNVBAMTHG5leHRmaWxlci1z",
        "ZWxmc2lnbmVkLmludmFsaWQwggEiMA0GCSqGSIb3DQEBAQUAA4IBDwAwggEKAoIBAQDJmCleEOl6ziN2ovzzZCWFmf8a",
        "B4yZmlosBsv9DVtLF1s7vSgnoZFYfuVQa9LF3+vPKYQx57eGD4yUEMjOY1L4JGp0C56mArHZyyknwn/wViJFznqcFYSx",
        "9nFpTJXc2ShO7+RSOIPX8LAHETEIDYTGGVhOVZWxvc0heUXFSGQK024+m0a6Wr3rlA3aslue8P2dDQGZWVrf0aG81FQE",
        "8uDSsW6wcWIQM+qYfYxijjlzj2zeuXdmmJQLWJi486imFGpCP5nd4RxsyoMswPsaseD/r6qI0Hh3gViU/qJmzvdf1Sec",
        "ihF5mEh6qFLasO6mspO8D+wQiAlqfqE+g5jiEYmBAgMBAAGjKzApMCcGA1UdEQQgMB6CHG5leHRmaWxlci1zZWxmc2ln",
        "bmVkLmludmFsaWQwDQYJKoZIhvcNAQELBQADggEBAFBdgmbhBfnJhViC5dHL+UolNUYcfBenWtJm2qV4ixZ2gpcNVF22",
        "t0tooG9Q82vnXpfOlHm1QfhOyg49vG1KUO6UzrSwMDf/ood95cxau/1vcsD8gwubDjR91bqB5mgLPil1WDb330gk+ih8",
        "NbVdhUDkS2r+UQHQQRJ6+Fv0IwnmhWbXMAycgnFR+9xTF4pMKF5PICZ6gBnX7ckPGWwZSWYrVRh2i/K3If4V48tzcgIc",
        "e2oDoBCMDIfRg7EwybqtFpkYtZxvEyP89IZw45BCuF1KJTbj08ZEovdzZpNUG2hWto97EsZJt7vl7jnvtUUQ+2V2yqP8",
        "61XoSIJvd9ljuIw=",
    );

    const SELF_SIGNED_HOST: &str = "nextfiler-selfsigned.invalid";

    pub(super) fn self_signed_der() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(SELF_SIGNED_DER_BASE64)
            .expect("fixture is valid base64")
    }

    #[test]
    fn test_names_of_self_signed_cert() {
        let names =
            certificate_names(&self_signed_der()).expect("the fixture is a valid certificate");
        assert_eq!(names.subject, SELF_SIGNED_HOST);
        assert_eq!(
            names.issuer, names.subject,
            "a self-signed certificate is its own issuer"
        );
        assert!(names.self_signed);
    }

    #[test]
    fn test_names_of_ca_issued_cert_is_not_self_signed() {
        let leaf = decode(FIXTURE_LEAF_DER_BASE64);
        let names = certificate_names(&leaf).expect("the fixture is a valid certificate");
        assert!(!names.self_signed, "issued by a CA: {names:?}");
    }

    #[test]
    fn test_names_of_malformed_der_is_none() {
        assert!(certificate_names(b"not a certificate").is_none());
        assert!(certificate_names(&[]).is_none());
    }

    /// Enumerates the certificates of the machine's trusted root store as DER.
    ///
    /// When it is empty (= the store cannot be opened / not a single one can be read), tests that
    /// use a trusted certificate are skipped. From a test process under a sandbox the enumeration
    /// result can be empty, and that is not a defect in the implementation, so it is not made a
    /// failure.
    pub(super) fn all_root_ders() -> Vec<Vec<u8>> {
        let mut ders = Vec::new();
        unsafe {
            let Ok(store) = CertOpenSystemStoreW(None, windows_core::w!("ROOT")) else {
                return ders;
            };
            let mut context = CertEnumCertificatesInStore(store, None);
            while !context.is_null() {
                ders.push(
                    std::slice::from_raw_parts(
                        (*context).pbCertEncoded,
                        (*context).cbCertEncoded as usize,
                    )
                    .to_vec(),
                );
                context = CertEnumCertificatesInStore(store, Some(context));
            }
            let _ = CertCloseStore(Some(store), 0);
        }
        ders
    }

    /// Finds, in the trusted root store, one certificate that passes chain verification on its own.
    ///
    /// A root certificate is itself the origin of trust, so the chain holds even when it is passed
    /// as a leaf. Expired roots and roots with usage restrictions are mixed in, so **the first one
    /// that passes** is taken.
    pub(super) fn a_trusted_root_der() -> Option<Vec<u8>> {
        all_root_ders()
            .into_iter()
            .find(|der| verify_chain(&[der], None).is_ok())
    }

    /// The prefix of tests that need a trusted certificate. Skipped in an environment where the
    /// store is empty.
    fn trusted_root_or_skip() -> Option<Vec<u8>> {
        if all_root_ders().is_empty() {
            eprintln!("skipping because this environment cannot enumerate the trusted root store");
            return None;
        }
        Some(a_trusted_root_der().expect("the trusted root store has no verifiable certificate"))
    }

    #[test]
    fn test_self_signed_certificate_is_not_trusted() {
        // Self-signed = the configuration for which #1030 confirmed on a real machine that "Office
        // drops the TLS handshake". If this becomes true, the route where an empty Office launches
        // and that is the end comes back.
        let der = self_signed_der();
        assert!(verify_chain(&[&der], Some(SELF_SIGNED_HOST)).is_err());
        // The host name matches (the SAN matches). Pins down that the reason for failing is on the
        // chain verification side.
        assert!(verify_chain(&[&der], None).is_err());
        assert!(!WindowsChainVerifier.is_trusted(&[&der], SELF_SIGNED_HOST));
    }

    #[test]
    fn test_trusted_root_certificate_is_trusted() {
        // The "trustworthy certificate" side. Borrows the machine's trusted roots to confirm that a
        // route where verification passes really exists (a fixed-value certificate would always
        // break someday through revocation or expiry).
        //
        // Revocation checking is enabled with the cache only (= "unknown" for most certificates),
        // so this passing also guarantees that "unknown is not made a failure". If it were, even
        // normal certificates would fall to the browser route and the feature would die.
        let Some(der) = trusted_root_or_skip() else {
            return;
        };
        assert!(verify_chain(&[&der], None).is_ok());
    }

    #[test]
    fn test_host_name_mismatch_is_not_trusted() {
        // Fingerprint TOFU does not look at the name, so the name check works only here. A trusted
        // root is not a server certificate, so passing it through the SSL policy always fails on
        // the host name.
        let Some(der) = trusted_root_or_skip() else {
            return;
        };
        assert!(verify_chain(&[&der], None).is_ok());
        assert!(verify_chain(&[&der], Some("nas.example.invalid")).is_err());
    }

    // ─── Verify a "certificate issued by a trusted CA" without touching the trust store ──────
    //
    // A dedicated chain engine (`hExclusiveRoot`) is given only the fixed-value CA as its trusted
    // root. It changes the machine's certificate store not at all, so it also runs in CI, and can
    // pass the same shape as real-world HTTPS (two levels CA -> leaf, SAN, EKU serverAuth).

    /// The DER of the test CA (`CN=NextFiler Fixture CA`, valid until the year 2126).
    const FIXTURE_CA_DER_BASE64: &str = concat!(
        "MIIDVDCCAjygAwIBAgIUNm31Z/0FxC2q0Z1AUibFfiCi9l0wDQYJKoZIhvcNAQELBQAwQTEdMBsGA1UEAwwUTmV4dEZpbGVy",
        "IEZpeHR1cmUgQ0ExIDAeBgNVBAoMF05leHRGaWxlciBUZXN0IEZpeHR1cmVzMCAXDTI2MDcyNjA3MjcyN1oYDzIxMjYwNzAy",
        "MDcyNzI3WjBBMR0wGwYDVQQDDBROZXh0RmlsZXIgRml4dHVyZSBDQTEgMB4GA1UECgwXTmV4dEZpbGVyIFRlc3QgRml4dHVy",
        "ZXMwggEiMA0GCSqGSIb3DQEBAQUAA4IBDwAwggEKAoIBAQDaS4YLwRxmQYbiF9/hUM5NCR74yw3fGoj7o78qbJWD22kzG6DN",
        "tRNTo6Y+ybi4WfwBDEvBCSRT5kAf5zUyKbf/W8Kgb/+qynE1By8NItVfPNLy7rb80XgBqUmZrAYIOMhPEQbkS4fcWdStM98V",
        "XEqsqAllfmOU+AOUgvMuVFonaytzCIL2U+a6C7eBpdS/Wu8d5B9g/fejP9att5wDdJwCUTqaANIKOe0/LY4oKeR2HKJMmjhY",
        "fjQFfE54Nq9D1xRxAklimDCxIHpp1nGMBngs5vI4B/VEjKQBXldYjaOTRUJ8pKpTNv5opt09uqPxpA2CZaUvhFbkDbGsrDUL",
        "RrKLAgMBAAGjQjBAMA8GA1UdEwEB/wQFMAMBAf8wDgYDVR0PAQH/BAQDAgEGMB0GA1UdDgQWBBTYvNGOAvbIQjIEoz84A1WA",
        "yFo1VjANBgkqhkiG9w0BAQsFAAOCAQEAov0gTpDUNGG+pSDqUqcmHbcGhw1dngMZ8FAoNrphC1v/CfsN6Gn5qkONtS5yVZyB",
        "FsoenN5eyhPpW0JMZrMi5WTKiYDZ03R9WVa+d+SxPlZ+txcsuFDBpPWQ7U++sZ0KEwfh3sL3Mem+BKJq1jCueWuJLbJTSPsb",
        "B1uiWtN96QbtYYl/b9idzBM8Sc/aIpwCLjjh8iJ/ATqp4b2iOv1T+Y/c9IFjl8qMbpgOekI6Px34wi5gFrDs2vf6jmRjOU4v",
        "lBHLUauXvcJ+O8By5pakKElzCotDz3nL7i5v/o7/rMGVBBQse79IbJX9PSxWUBylDZ1W0ZsWNUwPKFdVkub19g==",
    );

    /// A server certificate issued by the CA above (SAN `nextfiler-fixture.invalid`, EKU
    /// serverAuth).
    const FIXTURE_LEAF_DER_BASE64: &str = concat!(
        "MIIDtDCCApygAwIBAgIUcudpZce5TMR+LV5tm1UdKaTjk2IwDQYJKoZIhvcNAQELBQAwQTEdMBsGA1UEAwwUTmV4dEZpbGVy",
        "IEZpeHR1cmUgQ0ExIDAeBgNVBAoMF05leHRGaWxlciBUZXN0IEZpeHR1cmVzMCAXDTI2MDcyNjA3MjcyN1oYDzIxMjYwNzAy",
        "MDcyNzI3WjBGMSIwIAYDVQQDDBluZXh0ZmlsZXItZml4dHVyZS5pbnZhbGlkMSAwHgYDVQQKDBdOZXh0RmlsZXIgVGVzdCBG",
        "aXh0dXJlczCCASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBAOA/BaD6wzbP+PWfjBNFxFCvZHxT2dL8s6gvIyEL30HJ",
        "E7CNCOCcQVtcCD7aV8H+X0Y2UNs9wR3FGZOgeXaVTPByX8D5pUMRSkgry/s/n43dT769V7SdKgaSEj9ERkNfH5vLURMgKPBi",
        "bol4ezgdTp+kpHzZQMVAClJxb1DJprsyKwlt1xQ2eXvEFGYWJ8FEfrhitxhQCUMeZXuGYCm9teTiv5lJWMGMc+7HYu414AzW",
        "xlTbH5VDn42GVPA8i/VLNMGtTRP1IrW+zbPeFPB1NSZtfPQcfTYb5gGH0Kvu2tUc/r2sU5FwTycRUXBsB6AOQKYZMzHVaBkH",
        "7U3h93yn098CAwEAAaOBnDCBmTAMBgNVHRMBAf8EAjAAMA4GA1UdDwEB/wQEAwIFoDATBgNVHSUEDDAKBggrBgEFBQcDATAk",
        "BgNVHREEHTAbghluZXh0ZmlsZXItZml4dHVyZS5pbnZhbGlkMB0GA1UdDgQWBBTTCv65FDa0UaNUMjsS6gqrqY9aUjAfBgNV",
        "HSMEGDAWgBTYvNGOAvbIQjIEoz84A1WAyFo1VjANBgkqhkiG9w0BAQsFAAOCAQEABK1XwEmrDZBdrFdLouQEmAIiHQi4Tpwg",
        "D02bx18x6k+Gx57q/jjrV7TnbWB+obzb3u7G+YyH+NYF/xua8CF//Uqfer3DMoZDM+2KhfK2eZvlIqX5XCUCixVrnA+Z21l2",
        "JTwcR8OQQrkfbYURJMzfLUQQGCAIxWfRAsgs3HRnZLEIQrP3DldDfLwBmxBOZbtHOmL3yuXqWJrgFfjCZ9Ae+hWVpo9AvS3s",
        "EiWEIi6pB/Nmz8YYVv/a82/kmEqAW7zSDTsBx5PSmdnHdcyMvd/z975PCbIMc4pKI+t3ECBRjlFlOhYDiciqSDNhZ53HjYvu",
        "WmlIiUSgCDj7mrZkeyEhHA==",
    );

    const FIXTURE_LEAF_HOST: &str = "nextfiler-fixture.invalid";
    const CODE_SIGNING: PCSTR = windows_core::s!("1.3.6.1.5.5.7.3.3");

    fn decode(base64_der: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(base64_der)
            .expect("fixture is valid base64")
    }

    /// A chain engine that has only the fixed-value CA as its trusted root. Released on `Drop`.
    struct FixtureEngine {
        engine: HCERTCHAINENGINE,
        _root_store: CertStoreGuard,
    }

    impl FixtureEngine {
        fn new() -> Self {
            unsafe {
                let root_store = CertOpenStore(
                    CERT_STORE_PROV_MEMORY,
                    X509_ASN_ENCODING,
                    None,
                    CERT_OPEN_STORE_FLAGS(0),
                    None,
                )
                .expect("memory store");
                CertAddEncodedCertificateToStore(
                    Some(root_store),
                    X509_ASN_ENCODING,
                    &decode(FIXTURE_CA_DER_BASE64),
                    CERT_STORE_ADD_ALWAYS,
                    None,
                )
                .expect("add fixture CA");
                let config = CERT_CHAIN_ENGINE_CONFIG {
                    cbSize: size_of::<CERT_CHAIN_ENGINE_CONFIG>() as u32,
                    hExclusiveRoot: root_store,
                    ..Default::default()
                };
                let mut engine = HCERTCHAINENGINE::default();
                CertCreateCertificateChainEngine(&config, &mut engine).expect("chain engine");
                Self {
                    engine,
                    _root_store: CertStoreGuard(root_store),
                }
            }
        }
    }

    impl Drop for FixtureEngine {
        fn drop(&mut self) {
            unsafe { CertFreeCertificateChainEngine(Some(self.engine)) }
        }
    }

    /// A server certificate issued by a trusted CA can be verified if the host name matches.
    ///
    /// This is a route that passes the same conditions as production at once (a serverAuth
    /// requirement, a cache-only revocation check, the SSL policy), and also guarantees that **even
    /// normal certificates are not rejected because of "unknown" revocation information** (since
    /// the revocation check was enabled in response to the PR#1040 review [P1]).
    #[test]
    fn test_ca_issued_certificate_is_trusted_for_its_host() {
        let engine = FixtureEngine::new();
        let leaf = decode(FIXTURE_LEAF_DER_BASE64);
        assert_eq!(
            verify_chain_with(
                &[&leaf],
                Some(FIXTURE_LEAF_HOST),
                szOID_PKIX_KP_SERVER_AUTH,
                Some(engine.engine)
            ),
            Ok(())
        );
    }

    /// Even the same certificate cannot be verified if the host name differs (fingerprint TOFU does
    /// not look at the name, so this is the only bastion).
    #[test]
    fn test_ca_issued_certificate_is_rejected_for_another_host() {
        let engine = FixtureEngine::new();
        let leaf = decode(FIXTURE_LEAF_DER_BASE64);
        assert!(
            verify_chain_with(
                &[&leaf],
                Some("nas.example.invalid"),
                szOID_PKIX_KP_SERVER_AUTH,
                Some(engine.engine)
            )
            .is_err()
        );
    }

    /// A certificate that cannot be used for TLS server authentication cannot be verified even if
    /// it is from a trusted CA (PR#1040 review [P1]). Without specifying `RequestedUsage`, nothing
    /// is narrowed by usage, even what schannel refuses becomes true, and only the Office side
    /// fails, leaving an empty Office.
    ///
    /// The material is the same certificate (EKU is serverAuth only), and **only the requested
    /// usage** is changed. The other conditions are known to pass in the test above, so it can be
    /// asserted that the reason for failing is the usage.
    #[test]
    fn test_certificate_not_valid_for_the_requested_usage_is_rejected() {
        let engine = FixtureEngine::new();
        let leaf = decode(FIXTURE_LEAF_DER_BASE64);
        assert!(
            verify_chain_with(
                &[&leaf],
                Some(FIXTURE_LEAF_HOST),
                CODE_SIGNING,
                Some(engine.engine)
            )
            .is_err()
        );
    }

    /// A self-signed certificate cannot be verified even by an engine that trusts that CA (because
    /// it does not chain).
    #[test]
    fn test_self_signed_is_rejected_even_by_the_fixture_engine() {
        let engine = FixtureEngine::new();
        let der = self_signed_der();
        assert!(
            verify_chain_with(
                &[&der],
                Some(SELF_SIGNED_HOST),
                szOID_PKIX_KP_SERVER_AUTH,
                Some(engine.engine)
            )
            .is_err()
        );
    }

    #[test]
    fn test_malformed_and_empty_chains_are_not_trusted() {
        // Even input that cannot be parsed as a certificate, or an empty chain, does not panic and
        // falls to "not trusted".
        let garbage = vec![0x30, 0x82, 0x00, 0x01];
        assert!(!WindowsChainVerifier.is_trusted(&[&garbage], "nas.example.invalid"));
        assert!(!WindowsChainVerifier.is_trusted(&[], "nas.example.invalid"));
    }
}
