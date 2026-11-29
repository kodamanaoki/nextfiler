//! The shared holder of WebDAV connections (#870).
//!
//! One instance is shared by the whole application through an [`Arc`], and it gathers scheme
//! resolution (obtaining a [`FileSystem`]), the persistence of connection profiles / credentials,
//! and certificate TOFU. It has the same shape as FTP's
//! [`FtpConnections`](crate::infrastructure::ftp_filesystem::FtpConnections), but since WebDAV is
//! HTTP it has no connection pool (reqwest's internal pool handles that), and it caches
//! [`WebDavFileSystem`] directly as an `Arc<dyn FileSystem>`.
//!
//! # Endpoint identity
//!
//! An endpoint is identified by **(scheme, host, port)** (`webdav://` and `davs://` are different
//! endpoints; the user name is not included). One set of profile / credentials is kept per
//! server and scheme.

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::FileSystem;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cert_tofu::{
    CapturedCert, CertMode, TrustedCertsStore, trust_record_is_shared_with_other_profile,
};
use crate::infrastructure::connection_filesystem::{
    CachedFileSystem, Registration, select_endpoint_profile, user_matches,
};
use crate::infrastructure::webdav_filesystem::client::{
    WEBDAV_DEFAULT_PORT_HTTP, WEBDAV_DEFAULT_PORT_HTTPS, WebDavClient,
};
use crate::infrastructure::webdav_filesystem::filesystem::WebDavFileSystem;
use crate::infrastructure::webdav_filesystem::repository::WebDavConnectionRepository;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// The timeout for establishing a connection and for probes.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// The timeout for no traffic (waiting for a response). It is not an upper limit on the whole
/// transfer (a large file is not cut off).
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Returns the `webdav://` / `davs://` scheme string from `secure`.
fn scheme_str(secure: bool) -> &'static str {
    if secure { "davs" } else { "webdav" }
}

/// Returns the default port for `secure` (HTTPS 443 / HTTP 80).
pub fn default_port(secure: bool) -> u16 {
    if secure {
        WEBDAV_DEFAULT_PORT_HTTPS
    } else {
        WEBDAV_DEFAULT_PORT_HTTP
    }
}

/// Builds a WebDAV endpoint profile from (secure, host, port, user).
/// `path` is None (the browse path on the server is not part of the endpoint identifier).
///
/// This is the **single source** that decides the connection identity of WebDAV. The connection
/// management UI (#1329) judges with [`ConnectionProfile::same_endpoint`] whether an edit
/// replaced the destination, so it uses the profile built here.
pub fn endpoint_profile(host: &str, port: u16, user: &str, secure: bool) -> ConnectionProfile {
    ConnectionProfile {
        scheme: scheme_str(secure).to_string(),
        host: host.to_string(),
        port: Some(port),
        path: None,
        username: (!user.is_empty()).then(|| user.to_string()),
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

/// Extracts the user name and password from the credentials. For anonymous (`None`), both are
/// treated as empty.
fn user_password(credential: Option<&Credential>) -> Result<(String, Option<String>), AppError> {
    match credential {
        Some(Credential::UsernamePassword {
            username, password, ..
        }) => Ok((username.clone(), Some(password.clone()))),
        None => Ok((String::new(), None)),
        Some(Credential::PrivateKey { .. })
        | Some(Credential::SshAgent { .. })
        | Some(Credential::AccessKey { .. })
        | Some(Credential::ApiToken { .. })
        | Some(Credential::MegaSession { .. })
        | Some(Credential::Oauth(_)) => Err(AppError::AuthenticationError(ErrorDetail::key(
            "error-detail-credentials-unusable",
        ))),
    }
}

/// The shared holder of WebDAV connections.
pub struct WebDavConnections {
    /// The store for the server-certificate TOFU of `davs://` (shared by connections and the TOFU
    /// probe).
    trusted_certs: Arc<TrustedCertsStore>,
    /// Persistence of profiles (JSON) / credentials (DPAPI).
    repository: WebDavConnectionRepository,
    /// A cache from endpoint (`credential_key`, which includes the scheme) to the created
    /// [`FileSystem`].
    cache: RwLock<HashMap<String, CachedFileSystem<dyn FileSystem>>>,
}

impl Default for WebDavConnections {
    fn default() -> Self {
        Self::new()
    }
}

impl WebDavConnections {
    /// Builds the holder with the store / repository at their default paths.
    pub fn new() -> Self {
        Self {
            trusted_certs: Arc::new(TrustedCertsStore::for_scheme("webdav")),
            repository: WebDavConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// For tests: builds it by injecting a certificate store / repository at temporary paths (so
    /// real data is not polluted).
    #[cfg(test)]
    pub(super) fn with_parts(
        trusted_certs: Arc<TrustedCertsStore>,
        repository: WebDavConnectionRepository,
    ) -> Self {
        Self {
            trusted_certs,
            repository,
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// For tests: returns a holder at the default paths as an `Arc` (a dummy for wiring tests).
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// Borrows the trust store used for certificate TOFU.
    pub fn trusted_certs(&self) -> &Arc<TrustedCertsStore> {
        &self.trusted_certs
    }

    /// Assembles a client (it does not connect at this point).
    fn build_client(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        credential: Option<&Credential>,
        cert_mode: CertMode,
    ) -> Result<WebDavClient, AppError> {
        let (user, password) = user_password(credential)?;
        WebDavClient::new(
            host,
            port,
            secure,
            &user,
            password.as_deref(),
            self.trusted_certs.clone(),
            CONNECT_TIMEOUT,
            READ_TIMEOUT,
            cert_mode,
        )
    }

    /// Builds a [`FileSystem`] from a profile and credentials.
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let secure = profile.scheme.eq_ignore_ascii_case("davs");
        let port = profile.port.unwrap_or_else(|| default_port(secure));
        let client =
            self.build_client(&profile.host, port, secure, credential, CertMode::Strict)?;
        let endpoint = format!("{}:{}", profile.host, port);
        Ok(Arc::new(WebDavFileSystem::new(client, endpoint)))
    }

    /// Obtains only the server certificate of `davs://` (the TOFU probe). The UI uses it to decide
    /// whether to accept.
    ///
    /// It does not authenticate (the certificate can be captured from the handshake of
    /// `OPTIONS /` alone).
    pub fn probe_cert(&self, host: &str, port: u16) -> Result<CapturedCert, AppError> {
        let client = self.build_client(host, port, true, None, CertMode::CaptureOnly)?;
        block_on_async(client.probe_handshake())??;
        client.captured_cert().ok_or_else(|| {
            AppError::InternalError(ErrorDetail::with_diagnostic(
                "error-detail-unexpected-state",
                "WebDAV server certificate was not captured during handshake",
            ))
        })
    }

    /// Records a server certificate as trusted (when TOFU acceptance or a certificate update is
    /// confirmed).
    pub fn trust_cert(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        self.trusted_certs.insert(host, port, fingerprint)
    }

    /// Records a server certificate that Windows accepted without a prompt (#3223). The record
    /// carries the `WIN:` mark, so it is never taken for the user's approval.
    pub fn trust_cert_accepted_by_windows(
        &self,
        host: &str,
        port: u16,
        fingerprint: &str,
    ) -> Result<(), AppError> {
        self.trusted_certs
            .insert_accepted_by_windows(host, port, fingerprint)
    }

    /// Pre-verifies the credentials and path: it actually sends `PROPFIND Depth: 0` to check.
    ///
    /// [`register`](Self::register) connects lazily, so it does not fail at that point even if the
    /// credentials are wrong. In the connection dialog flow, this function is used to check
    /// **before** register, and on failure the error is shown to the user immediately, avoiding
    /// saving and caching. For `davs://`, [`trust_cert`](Self::trust_cert) must have been done
    /// beforehand (call it after TOFU acceptance).
    pub fn probe_auth(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        path: &str,
        credential: Option<&Credential>,
    ) -> Result<(), AppError> {
        let client = self.build_client(host, port, secure, credential, CertMode::Strict)?;
        block_on_async(client.validate_access(path))?
    }

    /// Called after the connection dialog is established: persists the profile (and optionally the
    /// credentials), creates a [`FileSystem`], caches it and returns it.
    pub fn register(
        &self,
        host: &str,
        port: u16,
        user: &str,
        secure: bool,
        credential: Option<Credential>,
        save_credentials: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let mut profile = endpoint_profile(host, port, user, secure);
        profile.credential_kind = credential.as_ref().map(|c| c.kind());
        self.repository.upsert_profile(&profile)?;
        match (save_credentials, credential.as_ref()) {
            (true, Some(cred)) => self.repository.save_credential(&profile, cred)?,
            // Both "do not save" and "changed to anonymous" are **declarations of state**. Leaving
            // a previously saved `.dat` would let an automatic reconnect after a restart use the
            // old credentials even if the checkbox was cleared in an edit (a review finding of
            // #1329).
            _ => self.repository.delete_credential(&profile)?,
        }
        let key = profile.credential_key();
        let registration = Registration {
            username: profile.username.clone(),
            credential: credential.clone(),
        };
        // Replace and retire the old one only when the registration changed (#2877). If it is the
        // same, return the existing one — so that a reconnect that does not change the credentials
        // does not drop a running job that holds the old instance.
        if let Some((fs, existing)) = self.cache.read().unwrap().get(&key)
            && *existing == registration
        {
            return Ok(fs.clone());
        }
        let fs = self.build_fs(&profile, credential.as_ref())?;
        let replaced = self
            .cache
            .write()
            .unwrap()
            .insert(key, (fs.clone(), registration));
        if let Some((old, _)) = replaced {
            // The old instance replaced by the changed registration is invalidated (so it is not
            // allowed to keep communicating with the old credentials).
            old.retire();
        }
        Ok(fs)
    }

    /// Returns the list of saved connection profiles (for the connection management UI #1329 and
    /// [`ConnectionRegistry`]).
    pub fn list(&self) -> Vec<ConnectionProfile> {
        self.repository.load_all()
    }

    /// Resolves the [`FileSystem`] of the endpoint (secure, host, port) (called from scheme
    /// resolution).
    ///
    /// On a cache hit it returns that. If not cached, it creates one lazily from the saved
    /// profile / credentials (so it can reconnect with the saved credentials even after the
    /// application restarts). If the profile is not saved, it returns
    /// [`AppError::ConnectionNotRegistered`], and the caller (navigation) leads the user to the
    /// connection dialog.
    ///
    /// How the credentials are handled branches on the profile's `credential_kind` (whether
    /// credentials accompanied the registration).
    ///
    /// - `credential_kind == None` (a connection registered **anonymous from the start**) → it is
    ///   built anonymously as it is, so that it can connect to a public WebDAV server that needs
    ///   no authentication.
    /// - `credential_kind == Some(_)` but the credentials cannot be read (the user chose not to
    ///   save them / DPAPI decryption failed) → it returns [`AppError::ConnectionNotRegistered`].
    ///   If an anonymous client were created here, the caller's (navigation's) not-connected
    ///   fallback would not fire, and instead of the connection dialog only a 401 from the
    ///   background initial enumeration would appear (the behavior would disagree with FTP, and a
    ///   true cause such as a DPAPI decryption failure would also be hidden).
    pub fn resolve(
        &self,
        host: &str,
        port: u16,
        user: &str,
        secure: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let key = endpoint_profile(host, port, "", secure).credential_key();
        let scheme = scheme_str(secure);
        if let Some((fs, registration)) = self.cache.read().unwrap().get(&key) {
            // The repository holds the same single user per endpoint, so a mismatch does not
            // fall through to it (#3337).
            if user_matches(user, registration.username.as_deref()) {
                return Ok(fs.clone());
            }
            return Err(AppError::ConnectionNotRegistered(format!(
                "{scheme}://{host}:{port}"
            )));
        }
        // Look up the saved profile by (scheme, host, port, user).
        let profile = select_endpoint_profile(
            self.repository.load_all(),
            &endpoint_profile(host, port, "", secure),
            user,
        )?;
        let credential = self.repository.load_credential(&profile);
        // If a connection registered with credentials cannot be read, it is treated as "not
        // connected" and led to the connection dialog, instead of connecting anonymously and
        // getting a 401 (see the doc comment).
        if credential.is_none() && profile.credential_kind.is_some() {
            return Err(AppError::ConnectionNotRegistered(format!(
                "{scheme}://{host}:{port}"
            )));
        }
        let registration = Registration {
            username: profile.username.clone(),
            credential: credential.clone(),
        };
        let fs = self.build_fs(&profile, credential.as_ref())?;
        self.cache
            .write()
            .unwrap()
            .insert(key, (fs.clone(), registration));
        Ok(fs)
    }
}

impl ConnectionRegistry for WebDavConnections {
    fn list(&self) -> Vec<ConnectionProfile> {
        WebDavConnections::list(self)
    }

    fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
        self.cache
            .read()
            .unwrap()
            .contains_key(&profile.credential_key())
    }

    /// Removes it from the cache and **invalidates the removed instance** (#1593).
    ///
    /// WebDAV is HTTP and has no connection pool, but in its place [`WebDavClient`] holds the
    /// credentials. Merely removing it from the cache would let tabs and running jobs that were
    /// already handed the `Arc` **keep communicating with the credentials that were supposed to be
    /// gone**. [`FileSystem::retire`] invalidates the client and closes that hole too.
    fn disconnect(&self, profile: &ConnectionProfile) {
        let removed = self
            .cache
            .write()
            .unwrap()
            .remove(&profile.credential_key());
        if let Some((fs, _)) = removed {
            fs.retire();
        }
    }

    /// Deletes the secrets and the trust record first, and **if any of them fails, aborts leaving
    /// the profile in place**.
    ///
    /// If the profile were deleted first (or the failure ignored), only the row would vanish from
    /// the list, the same operation could not be retried from the UI, and the credentials and
    /// trust record that were meant to be deleted would remain as orphans.
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        ConnectionRegistry::disconnect(self, profile);
        self.repository.delete_credential(profile)?;
        if let Some(port) = profile.port
            && !trust_record_is_shared_with_other_profile(&self.repository.load_all(), profile)
        {
            // Certificate TOFU shares one store between `webdav` / `davs` (the key is host:port).
            self.trusted_certs.remove(&profile.host, port)?;
        }
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connections(dir: &std::path::Path) -> WebDavConnections {
        WebDavConnections::with_parts(
            Arc::new(TrustedCertsStore::with_path(
                dir.join("webdav_trusted_certs.json"),
            )),
            WebDavConnectionRepository::with_profile_path(dir.join("webdav.json")),
        )
    }

    fn credential() -> Credential {
        Credential::UsernamePassword {
            username: "alice".to_string(),
            domain: None,
            password: "secret".to_string(),
        }
    }

    #[test]
    fn test_scheme_and_default_port_follow_secure() {
        assert_eq!(scheme_str(true), "davs");
        assert_eq!(scheme_str(false), "webdav");
        assert_eq!(default_port(true), 443);
        assert_eq!(default_port(false), 80);
    }

    #[test]
    fn test_endpoint_profile_excludes_browse_path() {
        // The browse path is not part of the endpoint identifier (one profile per server).
        let profile = endpoint_profile("cloud.example.com", 443, "alice", true);
        assert_eq!(profile.scheme, "davs");
        assert_eq!(profile.port, Some(443));
        assert_eq!(profile.path, None);
        assert_eq!(profile.credential_key(), "davs_cloud_example_com_p443");
    }

    #[test]
    fn test_endpoint_profile_omits_empty_user() {
        let profile = endpoint_profile("host", 80, "", false);
        assert_eq!(profile.username, None);
    }

    #[test]
    fn test_resolve_unregistered_endpoint_reports_not_connected() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        // `dyn FileSystem` does not implement Debug, so check with match rather than expect_err.
        match conns.resolve("cloud.example.com", 443, "", true) {
            Err(AppError::ConnectionNotRegistered(_)) => {}
            Err(other) => panic!("expected ConnectionNotRegistered, got {other:?}"),
            Ok(_) => panic!("an unregistered endpoint should not resolve"),
        }
    }

    #[test]
    fn test_register_then_resolve_hits_cache() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        // The credentials are not saved (so the real DPAPI data is not polluted).
        let fs = conns
            .register(
                "cloud.example.com",
                443,
                "alice",
                true,
                Some(credential()),
                false,
            )
            .expect("register builds lazily, so no network is needed");
        let resolved = conns
            .resolve("cloud.example.com", 443, "", true)
            .expect("it resolves from the cache");
        assert!(Arc::ptr_eq(&fs, &resolved), "the same instance is returned");
    }

    #[test]
    fn test_register_persists_profile() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        conns
            .register("nas.local", 5006, "bob", true, Some(credential()), false)
            .unwrap();
        let profiles = conns.list();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].host, "nas.local");
        assert_eq!(profiles[0].port, Some(5006));
        assert_eq!(profiles[0].scheme, "davs");
    }

    #[test]
    fn test_registry_disconnect_keeps_the_saved_connection() {
        // #1329: disconnect only removes it from the cache. The saved connection remains and is
        // rebuilt on the next resolution.
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let profile = endpoint_profile("cloud.example.com", 443, "alice", true);
        conns
            .register(
                "cloud.example.com",
                443,
                "alice",
                true,
                Some(credential()),
                false,
            )
            .unwrap();
        assert!(ConnectionRegistry::is_mounted(&conns, &profile));

        ConnectionRegistry::disconnect(&conns, &profile);
        assert!(!ConnectionRegistry::is_mounted(&conns, &profile));
        assert_eq!(
            ConnectionRegistry::list(&conns).len(),
            1,
            "disconnecting must not delete the saved connection"
        );
    }

    /// **Disconnecting and deleting invalidate even the `Arc` that was already handed out**
    /// (#1593).
    ///
    /// In WebDAV the client holds the credentials, so merely removing it from the cache would
    /// leave a state where "the list shows it as not connected, yet an open tab can still operate
    /// with the credentials that were supposed to be gone". What is checked is not the holder's
    /// state but **that it can no longer be operated from the side it was handed to**.
    #[test]
    fn test_releasing_a_connection_retires_the_filesystem_already_handed_out() {
        for release in [
            &ConnectionRegistry::disconnect as &dyn Fn(&WebDavConnections, &ConnectionProfile),
            &|h, p| ConnectionRegistry::forget(h, p).unwrap(),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let conns = connections(dir.path());
            let profile = endpoint_profile("webdav-retire-test.invalid", 443, "alice", true);
            let handed_out = conns
                .register(
                    "webdav-retire-test.invalid",
                    443,
                    "alice",
                    true,
                    Some(credential()),
                    false,
                )
                .unwrap();

            release(&conns, &profile);

            assert!(
                matches!(
                    handed_out.get_item(std::path::Path::new("/dav")),
                    Err(AppError::FileSystemRetired(_))
                ),
                "the FS of a released connection must not be operable from where it was handed out"
            );
        }
    }

    /// #2877: re-registering the same endpoint (an edit in connection management that does not
    /// change host:port) invalidates the old instance that was already handed out. If only the
    /// cache were replaced, the old FS held by tabs and running jobs would keep communicating with
    /// the old credentials.
    #[test]
    fn test_reregistering_the_same_endpoint_retires_the_filesystem_already_handed_out() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let host = "webdav-reregister-test.invalid";
        let handed_out = conns
            .register(host, 443, "alice", true, Some(credential()), false)
            .unwrap();
        let current = conns
            .register(host, 443, "bob", true, Some(credential()), false)
            .unwrap();
        assert!(
            matches!(
                handed_out.get_item(std::path::Path::new("/dav")),
                Err(AppError::FileSystemRetired(_))
            ),
            "the replaced old instance must not be operable from where it was handed out"
        );
        assert!(
            !std::ptr::eq(
                Arc::as_ptr(&handed_out) as *const (),
                Arc::as_ptr(&current) as *const ()
            ),
            "re-registration creates a new instance"
        );
        // get_item is not called on current (it would try a real connection). Only check that it
        // is the current one in the cache.
        let resolved = conns.resolve(host, 443, "", true).unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&resolved) as *const (),
                Arc::as_ptr(&current) as *const ()
            ),
            "the current instance in the cache is the FS returned by re-registration"
        );
    }

    /// #2877: a re-registration with the same user name that only corrects the password also
    /// retires the old instance, as the registration changed. If the equality check regresses to
    /// looking only at the user name, only this test fails.
    #[test]
    fn test_reregistering_with_only_a_new_password_retires_the_filesystem_already_handed_out() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let host = "webdav-reregister-test.invalid";
        let handed_out = conns
            .register(host, 443, "alice", true, Some(credential()), false)
            .unwrap();
        let corrected = Credential::UsernamePassword {
            username: "alice".to_string(),
            domain: None,
            password: "corrected".to_string(),
        };
        conns
            .register(host, 443, "alice", true, Some(corrected), false)
            .unwrap();
        assert!(matches!(
            handed_out.get_item(std::path::Path::new("/dav")),
            Err(AppError::FileSystemRetired(_))
        ));
    }

    /// #2877: a reconnect that changes neither the credentials nor the user name (e.g. OK in a
    /// connection management edit without changing anything) does not replace the instance that
    /// was handed out — if it were retired, a running job holding it would hit
    /// `FileSystemRetired` at the next file and fail midway. Only check that it is the same
    /// instance (`get_item` is not called because it would try a real connection).
    #[test]
    fn test_reconnecting_with_the_same_registration_keeps_the_filesystem_already_handed_out() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let host = "webdav-reconnect-test.invalid";
        let handed_out = conns
            .register(host, 443, "alice", true, Some(credential()), false)
            .unwrap();
        let again = conns
            .register(host, 443, "alice", true, Some(credential()), false)
            .unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&handed_out) as *const (),
                Arc::as_ptr(&again) as *const ()
            ),
            "re-registering the same registration returns the instance already handed out"
        );
        let resolved = conns.resolve(host, 443, "", true).unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&resolved) as *const (),
                Arc::as_ptr(&handed_out) as *const ()
            ),
            "the instance in the cache also stays the one already handed out"
        );
    }

    #[test]
    fn test_registry_forget_removes_profile_and_cert() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let profile = endpoint_profile("webdav-registry-test.invalid", 443, "alice", true);
        conns
            .register(
                "webdav-registry-test.invalid",
                443,
                "alice",
                true,
                Some(credential()),
                false,
            )
            .unwrap();
        conns
            .trust_cert("webdav-registry-test.invalid", 443, "SHA256:ABC")
            .unwrap();

        ConnectionRegistry::forget(&conns, &profile).unwrap();

        assert!(!ConnectionRegistry::is_mounted(&conns, &profile));
        assert!(ConnectionRegistry::list(&conns).is_empty());
        assert!(
            conns
                .trusted_certs()
                .get("webdav-registry-test.invalid", 443)
                .is_none(),
            "the trust record of the server certificate is deleted too"
        );
    }

    #[test]
    fn test_webdav_and_davs_are_distinct_endpoints() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        conns
            .register("host", 443, "u", true, Some(credential()), false)
            .unwrap();
        // The plain-text side is a different endpoint, so it stays unregistered.
        assert!(conns.resolve("host", 443, "", false).is_err());
        assert_eq!(conns.list().len(), 1);
    }

    #[test]
    fn test_resolve_without_saved_credential_builds_anonymous_client() {
        // Even if the user chose not to save the credentials, it can be built anonymously as long
        // as there is a profile.
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        conns
            .register("public.example.com", 80, "", false, None, false)
            .unwrap();
        // Go through the rebuild route from the saved profile, without the cache.
        conns.cache.write().unwrap().clear();
        assert!(conns.resolve("public.example.com", 80, "", false).is_ok());
    }

    #[test]
    fn test_resolve_without_saved_credential_prompts_reconnect() {
        // If it was registered with credentials but they were not saved, it is treated as not
        // connected without an implicit fallback to anonymous (so that navigation can lead the
        // user to the connection dialog).
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        conns
            .register(
                "cloud.example.com",
                443,
                "alice",
                true,
                Some(credential()),
                false,
            )
            .unwrap();
        // Go through the rebuild route from the saved profile (equivalent to a restart), without
        // the cache.
        conns.cache.write().unwrap().clear();
        match conns.resolve("cloud.example.com", 443, "", true) {
            Err(AppError::ConnectionNotRegistered(_)) => {}
            Err(other) => panic!("expected ConnectionNotRegistered, got {other:?}"),
            Ok(_) => panic!(
                "if the credentials cannot be read, it should prompt a reconnect instead of connecting anonymously"
            ),
        }
    }

    #[test]
    fn test_user_password_rejects_non_password_credentials() {
        assert!(user_password(None).unwrap().1.is_none());
        let (user, pass) = user_password(Some(&credential())).unwrap();
        assert_eq!(user, "alice");
        assert_eq!(pass.as_deref(), Some("secret"));

        let key = Credential::PrivateKey {
            username: "u".to_string(),
            key_path: std::path::PathBuf::from("k"),
            passphrase: None,
        };
        assert!(matches!(
            user_password(Some(&key)),
            Err(AppError::AuthenticationError(_))
        ));
    }

    /// #3337: An address whose user name differs from the saved connection's is not resolved to it
    /// (it would silently sign in with the other user's credentials).
    #[test]
    fn test_resolve_refuses_a_saved_connection_of_another_user() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        conns
            .register("host", 443, "alice", true, Some(credential()), false)
            .unwrap();
        assert!(matches!(
            conns.resolve("host", 443, "bob", true),
            Err(AppError::ConnectionNotRegistered(_))
        ));
        // Also when the cache is gone and the saved profile is looked up.
        conns.cache.write().unwrap().clear();
        assert!(matches!(
            conns.resolve("host", 443, "bob", true),
            Err(AppError::ConnectionNotRegistered(_))
        ));
    }

    /// #3337: An address without a user name uses the saved connection (and so does the same
    /// user name).
    #[test]
    fn test_resolve_without_user_uses_the_saved_connection() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let registered = conns
            .register("host", 443, "alice", true, Some(credential()), false)
            .unwrap();
        for user in ["", "alice"] {
            let resolved = conns.resolve("host", 443, user, true).unwrap();
            assert!(
                std::ptr::eq(
                    Arc::as_ptr(&resolved) as *const (),
                    Arc::as_ptr(&registered) as *const ()
                ),
                "user {user:?} must resolve to the registered instance"
            );
        }
    }
}
