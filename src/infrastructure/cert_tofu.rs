//! TOFU (Trust On First Use) verification of TLS server certificates and persistence of trusted
//! certificates.
//!
//! FTPS (#871) and WebDAV over HTTPS (`davs://`, #870) present a variety of certificates: public
//! CA, internal CA and self-signed. Root verification that trusts only public CAs cannot connect to
//! servers with self-signed or internal-CA certificates (NAS, self-hosted Nextcloud/ownCloud,
//! etc.), so, in the same spirit as the SFTP host key TOFU
//! ([`crate::infrastructure::sftp_filesystem::host_key`]), the fingerprint of the server
//! certificate (SHA256 over DER) is recorded the first time and a match is required afterwards.
//!
//! - **Unknown (New)**: the first connection. The UI confirms acceptance in the TOFU dialog, and if
//!   accepted records it with [`TrustedCertsStore::insert`].
//! - **Match**: the same as the recorded one. It is fine to connect as it is.
//! - **Mismatch**: a certificate different from the recorded one. Either a man-in-the-middle attack
//!   or a certificate renewal. It is rejected by default, and the UI allows an update only after an
//!   explicit warning (acceptance is asked for again even for a certificate renewal).
//! - **Verifiable by Windows** ([`CapturedCert::platform_trusted`]): a certificate that the Windows
//!   certificate store verifies for this host name is accepted **without a prompt**, whether it is
//!   New, Match or Mismatch (#3223). When it is accepted through the connection dialog the
//!   fingerprint is still recorded, so if the server later switches to a certificate Windows cannot
//!   verify, that is reported as a changed certificate. The verifier itself records nothing: a
//!   host only ever reached by Strict connections (a saved profile) has no record.
//!
//! The fingerprint itself is not confidential information, so it is saved as plain-text JSON
//! (credentials are encrypted separately with DPAPI; see [`crate::infrastructure::credential`]).
//! The trust store is a separate file per scheme ([`TrustedCertsStore::for_scheme`]), so that the
//! trust of FTPS and WebDAV is not confused.
//!
//! # Module structure
//!
//! - [`TrustedCertsStore`] / [`CertStatus`] / [`fingerprint_of_der`] — decision and persistence
//!   independent of rustls. Can be unit-tested without a network or TLS.
//! - [`TofuCertVerifier`] / [`build_tofu_tls_config`] — the layer that connects the above to
//!   rustls's [`ServerCertVerifier`]. Shared regardless of protocol (FTPS / HTTPS).
//! - [`platform_trust`] — a layer that looks, **separately** from TOFU, at whether the certificate
//!   can also be verified by the Windows certificate store (#1035). A certificate it verifies is
//!   accepted without a prompt (#3223), and it is also the material for deciding whether a URL may
//!   be handed to an external app. It also extracts the leaf's subject and issuer names for the
//!   confirmation text.

pub mod platform_trust;

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::error::AppError;
use crate::infrastructure::cert_tofu::platform_trust::ChainVerifier;
use crate::infrastructure::fingerprint_store::FingerprintStore;
use crate::infrastructure::json_file::StoreLoadProblem;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The result of checking the presented certificate against the recorded one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CertStatus {
    /// An unknown server (first connection). Subject to TOFU.
    New,
    /// Matches the recorded one.
    Match,
    /// The record exists but was made when Windows accepted the certificate without a prompt
    /// (`WIN:` prefix, see [`ACCEPTED_BY_WINDOWS_PREFIX`]); the user never approved it. The
    /// presented certificate is the same as that record.
    AcceptedByWindows,
    /// **Does not match** the recorded one (suspected man-in-the-middle attack or certificate
    /// renewal). `stored` is the recorded fingerprint.
    Mismatch { stored: String },
}

/// The certificate the server presented, captured in the TLS handshake, and its evaluation result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedCert {
    /// The SHA256 fingerprint of the leaf certificate the server presented (in the `SHA256:HEX`
    /// form).
    pub fingerprint: String,
    /// The result of checking against the recorded one.
    pub status: CertStatus,
    /// Whether the presented chain could also be verified by the **Windows certificate store**
    /// (#1035).
    ///
    /// Independent of the TOFU verdict (`status`). It is the ground for accepting the certificate
    /// without a prompt: [`CertMode::Strict`] accepts such a certificate even when it is unknown or
    /// differs from the record, and the connection flow skips the confirmation for it (#3223, see
    /// [`CapturedCert::accepted_without_prompt`]). It is also the material for deciding **whether
    /// a URL may be handed to an external app (desktop Office)**. False when no verifier was passed
    /// or when verification was not possible.
    pub platform_trusted: bool,
    /// The subject display name of the leaf certificate, for the confirmation text (empty if it
    /// could not be extracted).
    pub subject: String,
    /// The issuer display name of the leaf certificate, for the confirmation text (empty if it
    /// could not be extracted).
    pub issuer: String,
    /// Whether the leaf certificate is self-signed: its issuer name equals its subject name and its
    /// signature verifies with its own public key. Comparing the display names is not enough (an
    /// internal CA may share the leaf's CN).
    pub self_signed: bool,
}

/// What to record in the trust store after the connection was accepted (see
/// [`CapturedCert::record_after_accept`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustRecord {
    /// The store already holds the right record; write nothing.
    Keep,
    /// The user approved the certificate in a prompt: record `SHA256:HEX`.
    ApprovedByUser,
    /// Windows accepted the certificate without a prompt: record `WIN:SHA256:HEX`.
    AcceptedByWindows,
}

/// The prefix of a trust record made when Windows accepted the certificate without a prompt. A
/// record the user approved has no prefix. [`TrustedCertsStore::evaluate`] tells the two apart, and
/// the Strict verifier does not accept a prefixed record on its own.
pub const ACCEPTED_BY_WINDOWS_PREFIX: &str = "WIN:";

impl CapturedCert {
    /// Whether the certificate is accepted without asking the user.
    ///
    /// True when Windows verifies it for this host name. This keeps a public certificate's routine
    /// renewal from raising a changed-certificate warning every time, which would train the user
    /// to press "Yes" on such warnings (#3222 / #3223). Whether the status is `Match` is left to
    /// the caller's `match` on [`CapturedCert::status`] (a `Match` needs no prompt either way).
    pub fn accepted_without_prompt(&self) -> bool {
        self.platform_trusted
    }

    /// What the connection flow should record once the connection was accepted (with or without a
    /// prompt).
    ///
    /// A certificate accepted without a prompt is recorded with the `WIN:` mark so that it never
    /// counts as one the user approved: once Windows stops verifying it (expiry, revocation), the
    /// record alone must not let Strict through.
    ///
    /// `persisted` says whether the record the store holds now is saved in the file (a
    /// session-only record is not). A failed save leaves the certificate trusted for this session
    /// only (#2876); a record that merely matches would then never be saved again, so while the
    /// store holds only a session-only record the save is retried at the next connection dialog,
    /// once the destination is writable again.
    pub fn record_after_accept(&self, persisted: bool) -> TrustRecord {
        if self.status == CertStatus::Match {
            return if persisted {
                TrustRecord::Keep
            } else {
                TrustRecord::ApprovedByUser
            };
        }
        if self.accepted_without_prompt() {
            if self.status == CertStatus::AcceptedByWindows && persisted {
                TrustRecord::Keep
            } else {
                TrustRecord::AcceptedByWindows
            }
        } else {
            TrustRecord::ApprovedByUser
        }
    }
}

/// Returns the SHA256 fingerprint of a leaf certificate (DER) as `SHA256:HEX` (upper-case hex).
///
/// The notation differs from SSH's `SHA256:base64`, but certificate fingerprints conventionally use
/// upper-case hex, so it is expressed in hex.
pub fn fingerprint_of_der(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    let hex: String = digest.iter().map(|b| format!("{b:02X}")).collect();
    format!("SHA256:{hex}")
}

/// A store that persists trusted certificate fingerprints keyed by `host:port`.
///
/// It is shared across threads, so the inside is protected by a [`Mutex`]. It is shared as an
/// [`Arc`] within one process, and used by TLS verification (checking) and the UI (updates on TOFU
/// acceptance). The certificate version of
/// [`crate::infrastructure::sftp_filesystem::host_key::KnownHostsStore`].
///
/// The contents are a [`FingerprintStore`] (the store common to SFTP and certificate TOFU).
#[derive(Debug)]
pub struct TrustedCertsStore {
    inner: FingerprintStore,
}

/// The record value for a certificate Windows accepted without a prompt.
fn marked(fingerprint: &str) -> String {
    format!("{ACCEPTED_BY_WINDOWS_PREFIX}{fingerprint}")
}

/// Whether another profile remains that uses **the same (host, port)** as the connection about to
/// be deleted (#1329).
///
/// The key of a trust record is only `host:port` and does not include the scheme. So for `ftp` /
/// `ftps` (or `webdav` / `davs` for WebDAV), which share one store, deleting one also deletes the
/// other's record.
///
/// What one really steps on is **switching the scheme by editing**: `ftp://h:21` -> `ftps://h:21`
/// happens routinely because explicit FTPS (AUTH TLS) stays on port 21. Right after the new FTPS
/// connection accepts and saves the certificate, the deletion of the FTP profile being replaced
/// removes the record under the same key, and the next reconnect asks the TOFU question again as an
/// "unregistered certificate". If the side that remains uses the same key, the record is left
/// alone.
pub fn trust_record_is_shared_with_other_profile(
    profiles: &[ConnectionProfile],
    target: &ConnectionProfile,
) -> bool {
    profiles
        .iter()
        .any(|p| p.host == target.host && p.port == target.port && !p.same_endpoint(target))
}

impl TrustedCertsStore {
    /// Builds a store that uses the scheme-specific save destination
    /// `<data_dir>/nextfiler/<scheme>_trusted_certs.json`, and loads the existing contents.
    ///
    /// It is split per scheme because FTPS and WebDAV (HTTPS) may be separate services with
    /// separate certificates even on the same host (so that trust is not confused). With
    /// `scheme="ftp"` it matches the previous `ftp_trusted_certs.json`, so existing trust records
    /// are carried over as they are.
    pub fn for_scheme(scheme: &str) -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push(format!("{scheme}_trusted_certs.json"));
        Self::with_path(path)
    }

    /// Builds a store with the save destination file given explicitly, and loads the existing
    /// contents.
    pub fn with_path(file_path: PathBuf) -> Self {
        Self {
            inner: FingerprintStore::with_path(file_path, "trusted certs"),
        }
    }

    /// Whether there was a problem at load time. Used so that the connection flow can tell the user
    /// in the TOFU dialog.
    pub fn load_problem(&self) -> Option<StoreLoadProblem> {
        self.inner.load_problem()
    }

    /// Returns the recorded fingerprint (`None` if not recorded).
    /// This includes trust for this session only that was put in with [`Self::trust_for_session`].
    pub fn get(&self, host: &str, port: u16) -> Option<String> {
        self.inner.get(host, port)
    }

    /// Checks the presented fingerprint against the recorded one (no side effects).
    pub fn evaluate(&self, host: &str, port: u16, presented: &str) -> CertStatus {
        match self.get(host, port) {
            None => CertStatus::New,
            Some(stored) if stored == presented => CertStatus::Match,
            Some(stored) => match stored.strip_prefix(ACCEPTED_BY_WINDOWS_PREFIX) {
                Some(marked) if marked == presented => CertStatus::AcceptedByWindows,
                Some(marked) => CertStatus::Mismatch {
                    stored: marked.to_string(),
                },
                None => CertStatus::Mismatch { stored },
            },
        }
    }

    /// Records and persists the fingerprint (called when TOFU acceptance or a certificate renewal
    /// is finalized). An existing entry is overwritten.
    ///
    /// It is reflected in memory after the write to the file succeeds. On failure (`Err`) memory is
    /// not changed at all, so it does not count as recorded. If it cannot be saved but the current
    /// connection should continue, use [`Self::trust_for_session`].
    pub fn insert(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        self.inner.insert(host, port, fingerprint)
    }

    /// Like [`Self::insert`], for a certificate Windows accepted without a prompt: the record gets
    /// the `WIN:` mark ([`ACCEPTED_BY_WINDOWS_PREFIX`]).
    pub fn insert_accepted_by_windows(
        &self,
        host: &str,
        port: u16,
        fingerprint: &str,
    ) -> Result<(), AppError> {
        self.insert(host, port, &marked(fingerprint))
    }

    /// Trusts for this session only (not written to the file; gone after a restart).
    pub fn trust_for_session(&self, host: &str, port: u16, fingerprint: &str) {
        self.inner.trust_for_session(host, port, fingerprint);
    }

    /// Whether the server's current record is a session-only trust (not saved in the file).
    pub fn is_session_only(&self, host: &str, port: u16) -> bool {
        self.inner.is_session_only(host, port)
    }

    /// Like [`Self::trust_for_session`], with the `WIN:` mark.
    pub fn trust_for_session_accepted_by_windows(&self, host: &str, port: u16, fingerprint: &str) {
        self.trust_for_session(host, port, &marked(fingerprint));
    }

    /// Deletes the server's record and persists that (called when a connection profile is deleted).
    /// Does nothing if it does not exist.
    ///
    /// Whether it is **fine to delete** must be confirmed first with
    /// [`trust_record_is_shared_with_other_profile`]. The key of a record is only `host:port` and
    /// does not include the scheme, so if a connection with a different scheme that uses the same
    /// host and port remains, it is deleted as collateral.
    ///
    /// Trust for the session only is always removed. A saved record is removed after the file
    /// update succeeds.
    pub fn remove(&self, host: &str, port: u16) -> Result<(), AppError> {
        self.inner.remove(host, port)
    }
}

// ─── rustls integration (TOFU verifier) ───────────────────────────────────

/// The certificate verification policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertMode {
    /// Accepts only a certificate that is recorded and matches (a normal connection).
    Strict,
    /// Accepts any certificate and only captures the presented certificate and the evaluation
    /// result (a TOFU probe).
    CaptureOnly,
}

/// Returns a CryptoProvider with ring as the crypto backend (used for TLS signature verification).
///
/// Because reqwest is configured as `rustls-no-provider`, the process default may be unset, so it
/// is built explicitly without depending on the process default.
fn ring_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The rustls [`ServerCertVerifier`] that verifies the server certificate with fingerprint TOFU.
///
/// It does not verify the public CA chain or the host name (TOFU replaces that), and checks the
/// SHA256 fingerprint of the leaf certificate against [`TrustedCertsStore`]. The handshake
/// signature (proof that the server holds the private key) is verified with the default algorithms
/// of the crypto provider, preventing impersonation.
#[derive(Debug)]
pub struct TofuCertVerifier {
    store: Arc<TrustedCertsStore>,
    host: String,
    port: u16,
    mode: CertMode,
    /// The presented certificate and the evaluation result captured during verification (the caller
    /// refers to it after the connection).
    captured: Arc<Mutex<Option<CapturedCert>>>,
    provider: Arc<CryptoProvider>,
    /// A verifier that also verifies the chain with the OS's trust settings (#1035). If `None`, no
    /// verification is done (= `platform_trusted` is always false).
    chain_verifier: Option<Arc<dyn ChainVerifier>>,
    /// The names of the latest leaf, keyed by its fingerprint. FTPS redoes the TLS handshake for
    /// every data connection against the same verifier, and the names of one leaf never change, so
    /// they are not extracted again. The Windows verdict is **not** kept: it accepts the connection,
    /// and an expiry, a changed intermediate or a revocation that reaches the cache must count on
    /// the next full handshake (WebDAV keeps one verifier for the life of its client).
    name_memo: Mutex<Option<NameMemo>>,
}

/// The names of one leaf certificate (see [`TofuCertVerifier::name_memo`]).
#[derive(Debug, Clone)]
struct NameMemo {
    fingerprint: String,
    subject: String,
    issuer: String,
    self_signed: bool,
}

impl TofuCertVerifier {
    /// Returns `(platform_trusted, names)` of the presented leaf. The chain is judged on every
    /// handshake; only the names are reused when the leaf is the same.
    fn judge_chain(
        &self,
        fingerprint: &str,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
    ) -> (bool, NameMemo) {
        // The OS-side verification is done here (during the handshake). The presented chain is at
        // hand only at this moment, and trying to decide later would mean redoing the connection
        // (#1035).
        let platform_trusted = self.chain_verifier.as_ref().is_some_and(|verifier| {
            let mut chain: Vec<&[u8]> = Vec::with_capacity(1 + intermediates.len());
            chain.push(end_entity.as_ref());
            chain.extend(intermediates.iter().map(|der| der.as_ref()));
            verifier.is_trusted(&chain, &self.host)
        });
        let mut memo = self.name_memo.lock().unwrap();
        if let Some(names) = memo.as_ref()
            && names.fingerprint == fingerprint
        {
            return (platform_trusted, names.clone());
        }
        let names = platform_trust::certificate_names(end_entity.as_ref()).unwrap_or_default();
        let names = NameMemo {
            fingerprint: fingerprint.to_string(),
            subject: names.subject,
            issuer: names.issuer,
            self_signed: names.self_signed,
        };
        *memo = Some(names.clone());
        (platform_trusted, names)
    }
}

impl ServerCertVerifier for TofuCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fingerprint = fingerprint_of_der(end_entity.as_ref());
        let status = self.store.evaluate(&self.host, self.port, &fingerprint);
        let (platform_trusted, names) = self.judge_chain(&fingerprint, end_entity, intermediates);
        *self.captured.lock().unwrap() = Some(CapturedCert {
            fingerprint,
            status: status.clone(),
            platform_trusted,
            subject: names.subject,
            issuer: names.issuer,
            self_signed: names.self_signed,
        });
        match self.mode {
            // A TOFU probe accepts any certificate and only captures the fingerprint.
            CertMode::CaptureOnly => Ok(ServerCertVerified::assertion()),
            // Windows can verify the certificate for this host: accepted whatever the record says
            // (#3223). Otherwise only a recorded match gets through, and a record made by that
            // acceptance (`WIN:`) is no reason to pass once Windows stops verifying.
            CertMode::Strict if platform_trusted => Ok(ServerCertVerified::assertion()),
            CertMode::Strict => match status {
                CertStatus::Match => Ok(ServerCertVerified::assertion()),
                CertStatus::AcceptedByWindows => Err(rustls::Error::General(
                    "server certificate is no longer verified by Windows (accepted without a \
                     prompt before)"
                        .to_string(),
                )),
                CertStatus::New => Err(rustls::Error::General(
                    "unknown server certificate (not yet trusted)".to_string(),
                )),
                CertStatus::Mismatch { .. } => Err(rustls::Error::General(
                    "server certificate mismatch (possible man-in-the-middle)".to_string(),
                )),
            },
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Builds a rustls [`ClientConfig`] with the fingerprint TOFU verifier built in.
///
/// The second return value is a shared cell for receiving the presented certificate captured during
/// the handshake. It is referred to after the connection and used for what the TOFU dialog shows
/// (the fingerprint and the check result) (it is always filled in a [`CertMode::CaptureOnly`]
/// probe).
///
/// If `chain_verifier` is passed, verification is also done with the OS's trust settings,
/// separately from TOFU, and the result is put in [`CapturedCert::platform_trusted`] (#1035). A
/// certificate it verifies is accepted by [`CertMode::Strict`] without a record (#3223). Both
/// protocols pass [`WindowsChainVerifier`](platform_trust::WindowsChainVerifier) (`None` is for
/// tests). The chain is judged on every full handshake; only the leaf's names are reused.
pub fn build_tofu_tls_config(
    store: Arc<TrustedCertsStore>,
    host: &str,
    port: u16,
    mode: CertMode,
    chain_verifier: Option<Arc<dyn ChainVerifier>>,
) -> (Arc<ClientConfig>, Arc<Mutex<Option<CapturedCert>>>) {
    let captured = Arc::new(Mutex::new(None));
    let provider = ring_provider();
    let verifier = Arc::new(TofuCertVerifier {
        store,
        host: host.to_string(),
        port,
        mode,
        captured: captured.clone(),
        provider: provider.clone(),
        chain_verifier,
        name_memo: Mutex::new(None),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring provider supports safe default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    (Arc::new(config), captured)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, TrustedCertsStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustedCertsStore::with_path(dir.path().join("trusted_certs.json"));
        (dir, store)
    }

    #[test]
    fn test_fingerprint_of_der_is_stable_uppercase_hex() {
        // Known vector: SHA256("") = e3b0c442.... Upper-case hex, `SHA256:` prefix.
        let fp = fingerprint_of_der(b"");
        assert_eq!(
            fp,
            "SHA256:E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
        );
        // The same input gives the same fingerprint, a different input a different one.
        assert_eq!(
            fingerprint_of_der(b"cert-bytes"),
            fingerprint_of_der(b"cert-bytes")
        );
        assert_ne!(fingerprint_of_der(b"a"), fingerprint_of_der(b"b"));
    }

    #[test]
    fn test_unknown_server_is_new() {
        let (_d, store) = temp_store();
        assert_eq!(
            store.evaluate("example.com", 21, "SHA256:ABC"),
            CertStatus::New
        );
    }

    #[test]
    fn test_insert_then_match() {
        let (_d, store) = temp_store();
        store.insert("example.com", 21, "SHA256:ABC").unwrap();
        assert_eq!(
            store.evaluate("example.com", 21, "SHA256:ABC"),
            CertStatus::Match
        );
        assert_eq!(store.get("example.com", 21).as_deref(), Some("SHA256:ABC"));
    }

    #[test]
    fn test_mismatch_reports_stored() {
        let (_d, store) = temp_store();
        store.insert("example.com", 21, "SHA256:ABC").unwrap();
        assert_eq!(
            store.evaluate("example.com", 21, "SHA256:XYZ"),
            CertStatus::Mismatch {
                stored: "SHA256:ABC".to_string()
            }
        );
    }

    fn tofu_profile(scheme: &str, host: &str, port: Option<u16>) -> ConnectionProfile {
        ConnectionProfile {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port,
            path: None,
            username: None,
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    #[test]
    fn test_trust_record_sharing_is_decided_by_host_and_port_only() {
        // #1329: The key of a trust record does not include the scheme. This is the decision that keeps
        // the deletion of the pre-replacement profile from taking the newer one's record along when
        // an edit switches ftp://h:21 -> ftps://h:21.
        let plain = tofu_profile("ftp", "h", Some(21));
        let secure = tofu_profile("ftps", "h", Some(21));
        let other_port = tofu_profile("ftps", "h", Some(990));
        let other_host = tofu_profile("ftps", "other", Some(21));

        assert!(
            trust_record_is_shared_with_other_profile(&[plain.clone(), secure], &plain),
            "it is shared if a different scheme with the same host:port remains"
        );
        assert!(
            !trust_record_is_shared_with_other_profile(std::slice::from_ref(&plain), &plain),
            "it is not shared if there is only itself"
        );
        assert!(
            !trust_record_is_shared_with_other_profile(&[plain.clone(), other_port], &plain),
            "a different port is a different key"
        );
        assert!(
            !trust_record_is_shared_with_other_profile(&[plain.clone(), other_host], &plain),
            "a different host is a different key"
        );
    }

    #[test]
    fn test_port_disambiguates_host() {
        // A different port on the same host is a different service. The certificate is not shared.
        let (_d, store) = temp_store();
        store.insert("example.com", 21, "SHA256:AAA").unwrap();
        assert_eq!(
            store.evaluate("example.com", 990, "SHA256:BBB"),
            CertStatus::New
        );
    }

    #[test]
    fn test_persistence_across_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted_certs.json");
        {
            let store = TrustedCertsStore::with_path(path.clone());
            store.insert("host", 21, "SHA256:PERSISTED").unwrap();
        }
        let reloaded = TrustedCertsStore::with_path(path);
        assert_eq!(
            reloaded.get("host", 21).as_deref(),
            Some("SHA256:PERSISTED")
        );
    }

    #[test]
    fn test_insert_overwrites_on_accepted_cert_change() {
        let (_d, store) = temp_store();
        store.insert("host", 21, "SHA256:OLD").unwrap();
        // An explicit certificate renewal (the case where the UI accepted it after a warning).
        store.insert("host", 21, "SHA256:NEW").unwrap();
        assert_eq!(store.evaluate("host", 21, "SHA256:NEW"), CertStatus::Match);
    }

    #[test]
    fn test_remove_forgets_server() {
        let (_d, store) = temp_store();
        store.insert("host", 21, "SHA256:ABC").unwrap();
        store.remove("host", 21).unwrap();
        assert_eq!(store.evaluate("host", 21, "SHA256:ABC"), CertStatus::New);
        // Deleting a server that does not exist does nothing (it is not made an error).
        store.remove("host", 21).unwrap();
    }

    #[test]
    fn test_for_scheme_uses_separate_files_per_scheme() {
        // The trust stores of FTPS and WebDAV (HTTPS) are separated (separate services even on the
        // same host).
        let ftp = TrustedCertsStore::for_scheme("ftp");
        let webdav = TrustedCertsStore::for_scheme("webdav");
        assert_ne!(ftp.inner.file_path(), webdav.inner.file_path());
        assert!(
            ftp.inner.file_path().ends_with("ftp_trusted_certs.json"),
            "the previous file name is kept to carry over existing FTP trust records: {:?}",
            ftp.inner.file_path()
        );
        assert!(
            webdav
                .inner
                .file_path()
                .ends_with("webdav_trusted_certs.json")
        );
    }

    #[test]
    fn test_build_tofu_tls_config_constructs() {
        // The invariant that build_tofu_tls_config expects: "the ring provider has the safe default
        // versions".
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TrustedCertsStore::with_path(
            dir.path().join("trusted_certs.json"),
        ));
        let (_config, captured) =
            build_tofu_tls_config(store, "example.com", 443, CertMode::CaptureOnly, None);
        // Not captured before the handshake.
        assert!(captured.lock().unwrap().is_none());
    }

    #[test]
    fn test_tofu_verifier_supports_signature_schemes() {
        let verifier = verifier_with_chain_verifier(CertMode::CaptureOnly, None);
        assert!(!verifier.supported_verify_schemes().is_empty());
    }

    // ─── Capturing the OS trust verdict (#1035) ──────────────────────────

    /// A [`ChainVerifier`] that always returns a fixed answer. Verifies only the capture route
    /// without calling Win32.
    #[derive(Debug)]
    struct FixedChainVerifier(bool);

    impl ChainVerifier for FixedChainVerifier {
        fn is_trusted(&self, _chain: &[&[u8]], _host: &str) -> bool {
            self.0
        }
    }

    fn verifier_with_chain_verifier(
        mode: CertMode,
        chain_verifier: Option<Arc<dyn ChainVerifier>>,
    ) -> TofuCertVerifier {
        let dir = tempfile::tempdir().unwrap();
        TofuCertVerifier {
            store: Arc::new(TrustedCertsStore::with_path(
                dir.path().join("trusted_certs.json"),
            )),
            host: "nas.local".to_string(),
            port: 443,
            mode,
            captured: Arc::new(Mutex::new(None)),
            provider: ring_provider(),
            chain_verifier,
            name_memo: Mutex::new(None),
        }
    }

    /// Runs one handshake and returns the captured [`CapturedCert`].
    fn capture_through_handshake(verifier: &TofuCertVerifier) -> CapturedCert {
        verifier
            .verify_server_cert(
                &CertificateDer::from(b"leaf-der".to_vec()),
                &[CertificateDer::from(b"intermediate-der".to_vec())],
                &ServerName::try_from("nas.local").unwrap(),
                &[],
                UnixTime::now(),
            )
            .expect("CaptureOnly accepts any certificate");
        verifier
            .captured
            .lock()
            .unwrap()
            .clone()
            .expect("it is captured in the handshake")
    }

    #[test]
    fn test_platform_trust_is_captured_during_handshake() {
        // If the verifier returns true, platform_trusted is also true. Independent of the TOFU
        // check result (unknown = New).
        let verifier = verifier_with_chain_verifier(
            CertMode::CaptureOnly,
            Some(Arc::new(FixedChainVerifier(true))),
        );
        let captured = capture_through_handshake(&verifier);
        assert!(captured.platform_trusted);
        assert_eq!(captured.status, CertStatus::New);
    }

    #[test]
    fn test_platform_trust_is_false_when_chain_is_rejected() {
        let verifier = verifier_with_chain_verifier(
            CertMode::CaptureOnly,
            Some(Arc::new(FixedChainVerifier(false))),
        );
        assert!(!capture_through_handshake(&verifier).platform_trusted);
    }

    #[test]
    fn test_platform_trust_is_false_without_a_chain_verifier() {
        // A protocol that passes no verifier (FTPS) is "not judged" = falls to false.
        let verifier = verifier_with_chain_verifier(CertMode::CaptureOnly, None);
        assert!(!capture_through_handshake(&verifier).platform_trusted);
    }

    // ─── Accepting a platform-trusted certificate without a record (#3223) ──

    fn handshake(
        verifier: &TofuCertVerifier,
        leaf: &[u8],
    ) -> Result<ServerCertVerified, rustls::Error> {
        verifier.verify_server_cert(
            &CertificateDer::from(leaf.to_vec()),
            &[],
            &ServerName::try_from("nas.local").unwrap(),
            &[],
            UnixTime::now(),
        )
    }

    #[test]
    fn test_strict_accepts_platform_trusted_cert_without_record() {
        let verifier = verifier_with_chain_verifier(
            CertMode::Strict,
            Some(Arc::new(FixedChainVerifier(true))),
        );
        assert!(handshake(&verifier, b"leaf-der").is_ok());
        let captured = verifier.captured.lock().unwrap().clone().unwrap();
        assert_eq!(captured.status, CertStatus::New);
        assert!(captured.platform_trusted);
    }

    #[test]
    fn test_strict_accepts_platform_trusted_cert_after_renewal() {
        let verifier = verifier_with_chain_verifier(
            CertMode::Strict,
            Some(Arc::new(FixedChainVerifier(true))),
        );
        verifier
            .store
            .insert("nas.local", 443, "SHA256:OLD")
            .unwrap();
        assert!(handshake(&verifier, b"leaf-der").is_ok());
        let captured = verifier.captured.lock().unwrap().clone().unwrap();
        assert_eq!(
            captured.status,
            CertStatus::Mismatch {
                stored: "SHA256:OLD".to_string()
            }
        );
    }

    #[test]
    fn test_strict_rejects_untrusted_mismatch() {
        let verifier = verifier_with_chain_verifier(
            CertMode::Strict,
            Some(Arc::new(FixedChainVerifier(false))),
        );
        assert!(
            handshake(&verifier, b"leaf-der").is_err(),
            "unknown and untrusted"
        );
        verifier
            .store
            .insert("nas.local", 443, "SHA256:OLD")
            .unwrap();
        assert!(
            handshake(&verifier, b"leaf-der").is_err(),
            "mismatch and untrusted"
        );
    }

    /// Counts how many times the chain was judged.
    #[derive(Debug)]
    struct CountingChainVerifier(Arc<std::sync::atomic::AtomicUsize>);

    impl ChainVerifier for CountingChainVerifier {
        fn is_trusted(&self, _chain: &[&[u8]], _host: &str) -> bool {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            true
        }
    }

    #[test]
    fn test_chain_verdict_is_judged_on_every_handshake() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let verifier = verifier_with_chain_verifier(
            CertMode::Strict,
            Some(Arc::new(CountingChainVerifier(calls.clone()))),
        );
        let count = || calls.load(std::sync::atomic::Ordering::SeqCst);
        handshake(&verifier, b"leaf-a").unwrap();
        handshake(&verifier, b"leaf-a").unwrap();
        assert_eq!(
            count(),
            2,
            "the verdict accepts the connection, so the same leaf is judged again (an expiry or a \
             revocation must count on the next handshake)"
        );
    }

    #[test]
    fn test_evaluate_tells_accepted_by_windows_from_approved() {
        let (_d, store) = temp_store();
        store
            .insert_accepted_by_windows("example.com", 21, "SHA256:ABC")
            .unwrap();
        assert_eq!(
            store.get("example.com", 21).as_deref(),
            Some("WIN:SHA256:ABC")
        );
        assert_eq!(
            store.evaluate("example.com", 21, "SHA256:ABC"),
            CertStatus::AcceptedByWindows
        );
        assert_eq!(
            store.evaluate("example.com", 21, "SHA256:XYZ"),
            CertStatus::Mismatch {
                stored: "SHA256:ABC".to_string()
            },
            "the mark is stripped from the displayed fingerprint"
        );
        store.insert("example.com", 21, "SHA256:ABC").unwrap();
        assert_eq!(
            store.evaluate("example.com", 21, "SHA256:ABC"),
            CertStatus::Match,
            "a user approval is a plain Match"
        );
        store.remove("example.com", 21).unwrap();
        store.trust_for_session_accepted_by_windows("example.com", 21, "SHA256:ABC");
        assert_eq!(
            store.evaluate("example.com", 21, "SHA256:ABC"),
            CertStatus::AcceptedByWindows
        );
    }

    #[test]
    fn test_strict_rejects_accepted_by_windows_record_when_windows_no_longer_verifies() {
        let fingerprint = fingerprint_of_der(b"leaf-der");
        let strict = |verdict: bool| {
            let verifier = verifier_with_chain_verifier(
                CertMode::Strict,
                Some(Arc::new(FixedChainVerifier(verdict))),
            );
            verifier
                .store
                .insert_accepted_by_windows("nas.local", 443, &fingerprint)
                .unwrap();
            verifier
        };
        assert!(
            handshake(&strict(false), b"leaf-der").is_err(),
            "a record made without a prompt is no reason to pass"
        );
        assert!(handshake(&strict(true), b"leaf-der").is_ok());
    }

    #[test]
    fn test_record_after_accept() {
        let cert = |status: CertStatus, platform_trusted: bool| CapturedCert {
            fingerprint: "SHA256:AA".to_string(),
            status,
            platform_trusted,
            subject: String::new(),
            issuer: String::new(),
            self_signed: false,
        };
        let mismatch = || CertStatus::Mismatch {
            stored: "SHA256:OLD".to_string(),
        };
        // Match: the record is already right, with or without Windows' verdict.
        assert_eq!(
            cert(CertStatus::Match, false).record_after_accept(true),
            TrustRecord::Keep
        );
        assert_eq!(
            cert(CertStatus::Match, true).record_after_accept(true),
            TrustRecord::Keep
        );
        // Accepted without a prompt: marked record, unless the marked record exists already.
        assert_eq!(
            cert(CertStatus::New, true).record_after_accept(true),
            TrustRecord::AcceptedByWindows
        );
        assert_eq!(
            cert(mismatch(), true).record_after_accept(true),
            TrustRecord::AcceptedByWindows
        );
        assert_eq!(
            cert(CertStatus::AcceptedByWindows, true).record_after_accept(true),
            TrustRecord::Keep
        );
        // A prompt was shown and the user said yes.
        assert_eq!(
            cert(CertStatus::New, false).record_after_accept(true),
            TrustRecord::ApprovedByUser
        );
        assert_eq!(
            cert(mismatch(), false).record_after_accept(true),
            TrustRecord::ApprovedByUser
        );
        assert_eq!(
            cert(CertStatus::AcceptedByWindows, false).record_after_accept(true),
            TrustRecord::ApprovedByUser
        );
        // The held record is session-only (an earlier save failed): try the save again.
        assert_eq!(
            cert(CertStatus::Match, false).record_after_accept(false),
            TrustRecord::ApprovedByUser
        );
        assert_eq!(
            cert(CertStatus::AcceptedByWindows, true).record_after_accept(false),
            TrustRecord::AcceptedByWindows
        );
    }

    #[test]
    fn is_session_only_follows_trust_for_session_and_insert() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustedCertsStore::with_path(dir.path().join("certs.json"));
        assert!(!store.is_session_only("h", 443), "no record");
        store.trust_for_session("h", 443, "SHA256:AA");
        assert!(store.is_session_only("h", 443));
        store.insert("h", 443, "SHA256:AA").unwrap();
        assert!(!store.is_session_only("h", 443), "saved");
    }

    #[test]
    fn test_accepted_without_prompt_follows_platform_trust() {
        let cert = |status: CertStatus, platform_trusted: bool| CapturedCert {
            fingerprint: "SHA256:AA".to_string(),
            status,
            platform_trusted,
            subject: String::new(),
            issuer: String::new(),
            self_signed: false,
        };
        let mismatch = || CertStatus::Mismatch {
            stored: "SHA256:OLD".to_string(),
        };
        assert!(cert(CertStatus::New, true).accepted_without_prompt());
        assert!(cert(mismatch(), true).accepted_without_prompt());
        assert!(!cert(CertStatus::New, false).accepted_without_prompt());
        assert!(!cert(mismatch(), false).accepted_without_prompt());
    }

    #[test]
    fn corrupt_file_is_kept_in_backup_across_insert() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted_certs.json");
        {
            let store = TrustedCertsStore::with_path(path.clone());
            store.insert("a", 21, "SHA256:aaa").unwrap();
            store.insert("b", 21, "SHA256:bbb").unwrap();
        }
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 3);
        std::fs::write(&path, &bytes).unwrap();

        let store = TrustedCertsStore::with_path(path.clone());
        let backup = dir.path().join("trusted_certs.json.invalid");
        assert_eq!(
            store.load_problem(),
            Some(StoreLoadProblem::Preserved(backup.clone()))
        );
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        // The records could not be read, so b is treated as unknown.
        assert_eq!(store.evaluate("b", 21, "SHA256:bbb"), CertStatus::New);

        store.insert("c", 21, "SHA256:ccc").unwrap();
        // The set-aside original stays as the broken JSON that contains a and b.
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
    }

    #[test]
    fn unpreservable_corrupt_file_refuses_insert_and_keeps_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted_certs.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        // Block every set-aside destination name with a directory, so that setting aside fails.
        crate::infrastructure::json_file::block_all_backups(&path);

        let store = TrustedCertsStore::with_path(path.clone());
        assert_eq!(store.load_problem(), Some(StoreLoadProblem::NotWritable));
        assert!(store.insert("c", 21, "SHA256:ccc").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not valid json");
    }

    #[test]
    fn backup_keeps_reporting_after_the_original_is_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted_certs.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        let backup = dir.path().join("trusted_certs.json.invalid");

        let store = TrustedCertsStore::with_path(path.clone());
        assert_eq!(
            store.load_problem(),
            Some(StoreLoadProblem::Preserved(backup.clone()))
        );
        store.insert("c", 21, "SHA256:ccc").unwrap();

        // The main file was replaced with correct JSON, but while the set-aside copy remains it
        // keeps being reported as a problem.
        let reloaded = TrustedCertsStore::with_path(path.clone());
        assert_eq!(
            reloaded.load_problem(),
            Some(StoreLoadProblem::Preserved(backup.clone()))
        );
        assert_eq!(reloaded.evaluate("c", 21, "SHA256:ccc"), CertStatus::Match);

        std::fs::remove_file(&backup).unwrap();
        let cleared = TrustedCertsStore::with_path(path);
        assert_eq!(cleared.load_problem(), None);
    }

    #[test]
    fn remove_is_refused_without_touching_memory_when_not_writable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted_certs.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        crate::infrastructure::json_file::block_all_backups(&path);

        let store = TrustedCertsStore::with_path(path.clone());
        assert_eq!(store.load_problem(), Some(StoreLoadProblem::NotWritable));
        // A rejected insert does not remain in memory either (#2876).
        assert!(store.insert("c", 21, "SHA256:ccc").is_err());
        assert!(store.get("c", 21).is_none());
        // Trust for the session only goes in, and even though remove cannot write the file and
        // returns Err, that share is removed.
        store.trust_for_session("c", 21, "SHA256:ccc");
        assert!(store.get("c", 21).is_some());
        assert!(store.remove("c", 21).is_err());
        assert!(store.get("c", 21).is_none());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not valid json");
    }
}
