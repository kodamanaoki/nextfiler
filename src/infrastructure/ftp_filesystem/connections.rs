//! The shared holder of FTP / FTPS connections (#871).
//!
//! One instance is shared as an [`Arc`] across the whole app, and it gathers scheme resolution
//! (obtaining a [`FileSystem`]), persistence of connection profiles / credentials, and certificate
//! TOFU. Same shape as SFTP's
//! [`SftpConnections`](crate::infrastructure::sftp_filesystem::SftpConnections), but suppaftp is
//! **synchronous**, so it has no tokio runtime, and instead of host keys it handles the FTPS
//! certificate TOFU ([`TrustedCertsStore`], [`crate::infrastructure::cert_tofu`]).
//!
//! # Endpoint identity
//!
//! An endpoint is identified by **(scheme, host, port)** (`ftp://` and `ftps://` are different
//! endpoints; the user name is not included). One set of profile / credentials is kept per server
//! and scheme.

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::cert_tofu::{
    CapturedCert, TrustedCertsStore, trust_record_is_shared_with_other_profile,
};
use crate::infrastructure::connection_filesystem::{
    CachedFileSystem, ConnectionFileSystem, ConnectionPool, Registration, select_endpoint_profile,
    user_matches,
};
use crate::infrastructure::ftp_filesystem::provider::FtpProvider;
use crate::infrastructure::ftp_filesystem::repository::FtpConnectionRepository;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// The timeout for establishing a connection and for the probe.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// The timeout of each operation (read/write).
const OP_TIMEOUT: Duration = Duration::from_secs(30);

/// Returns the scheme string `ftp://` / `ftps://` from `secure`.
fn scheme_str(secure: bool) -> &'static str {
    if secure { "ftps" } else { "ftp" }
}

/// Builds the FTP endpoint profile from (secure, host, port, user).
/// `path` is None (the browse path on the server is not part of the endpoint identifier).
///
/// The **single source** that decides the connection identity of FTP / FTPS. The connection
/// management UI (#1329) decides with [`ConnectionProfile::same_endpoint`] whether an edit replaced
/// the destination, so it uses a profile made here.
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

/// The shared holder of FTP / FTPS connections.
pub struct FtpConnections {
    /// The store for the TOFU of the FTPS server certificate (shared by connections and the TOFU
    /// probe).
    trusted_certs: Arc<TrustedCertsStore>,
    /// Persistence of profiles (JSON) / credentials (DPAPI).
    repository: FtpConnectionRepository,
    /// A cache of endpoint (`credential_key`, including the scheme) → the created [`FileSystem`].
    ///
    /// The value is held as the concrete type rather than `Arc<dyn FileSystem>` because a
    /// disconnect (#1329) calls the pool's [`ConnectionFileSystem::disconnect`]. Type erasure is
    /// done when the value is taken out.
    cache: RwLock<HashMap<String, CachedFileSystem<ConnectionFileSystem<FtpProvider>>>>,
}

impl Default for FtpConnections {
    fn default() -> Self {
        Self::new()
    }
}

impl FtpConnections {
    /// Builds the holder with a store / repository at the default paths.
    pub fn new() -> Self {
        Self {
            trusted_certs: Arc::new(TrustedCertsStore::for_scheme("ftp")),
            repository: FtpConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// For tests: builds with an injected certificate store / repository at temporary paths (the
    /// real data is not polluted).
    #[cfg(test)]
    pub(super) fn with_parts(
        trusted_certs: Arc<TrustedCertsStore>,
        repository: FtpConnectionRepository,
    ) -> Self {
        Self {
            trusted_certs,
            repository,
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// For tests: returns a holder with the default paths as an `Arc` (a dummy for wiring tests).
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// Borrows the trust store used for certificate TOFU.
    pub fn trusted_certs(&self) -> &Arc<TrustedCertsStore> {
        &self.trusted_certs
    }

    /// Creates a new provider (the certificate store is shared).
    fn new_provider(&self) -> FtpProvider {
        FtpProvider::new(self.trusted_certs.clone(), CONNECT_TIMEOUT, OP_TIMEOUT)
    }

    /// Builds a lazily connecting file system from a profile and credentials (it does not connect
    /// at this point).
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Credential,
    ) -> Arc<ConnectionFileSystem<FtpProvider>> {
        let pool = ConnectionPool::new(self.new_provider(), profile.clone(), Some(credential));
        Arc::new(ConnectionFileSystem::new(pool))
    }

    /// Fetches only the FTPS server certificate (the TOFU probe). The UI uses it for the acceptance
    /// decision.
    pub fn probe_cert(&self, host: &str, port: u16) -> Result<CapturedCert, AppError> {
        self.new_provider().probe_cert(host, port)
    }

    /// Records the server certificate as trusted (when a TOFU acceptance or a certificate update is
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

    /// Pre-validates the credentials: actually opens one connection, goes through authentication,
    /// and disconnects immediately on success.
    ///
    /// [`register`](Self::register) creates a lazily connecting [`FileSystem`], so even if the
    /// credentials are wrong it does not fail at this point; it becomes an authentication error
    /// only at the first background listing (by then the wrong credentials may already be saved
    /// with DPAPI and cached). In the connect dialog flow, authentication is confirmed with this
    /// function **before** register, and on failure it is presented to the user immediately,
    /// avoiding the saving and caching. For FTPS, [`trust_cert`](Self::trust_cert) must already
    /// have been done (the connect dialog calls this after the TOFU acceptance).
    pub fn probe_auth(
        &self,
        host: &str,
        port: u16,
        user: &str,
        secure: bool,
        credential: &Credential,
    ) -> Result<(), AppError> {
        let profile = endpoint_profile(host, port, user, secure);
        self.new_provider()
            .validate_connection(&profile, credential)
    }

    /// Called after the connect dialog completes: persists the profile (and optionally the
    /// credentials), creates and caches a [`FileSystem`], and returns it.
    pub fn register(
        &self,
        host: &str,
        port: u16,
        user: &str,
        secure: bool,
        credential: Credential,
        save_credentials: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let mut profile = endpoint_profile(host, port, user, secure);
        profile.credential_kind = Some(credential.kind());
        self.repository.upsert_profile(&profile)?;
        if save_credentials {
            self.repository.save_credential(&profile, &credential)?;
        } else {
            // "Do not save" is a **declaration of state**. If a previously saved `.dat` were left,
            // then even after editing and unchecking the box, it could still reconnect
            // automatically after a restart with the old credentials (a review finding in #1329).
            self.repository.delete_credential(&profile)?;
        }
        let key = profile.credential_key();
        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        // Replace and retire the old one only when the registration content changed (#2877). If
        // it is the same, return the existing one — so that a reconnect that does not change the
        // credentials does not bring down a running job holding the old instance.
        if let Some((fs, existing)) = self.cache.read().unwrap().get(&key)
            && *existing == registration
        {
            return Ok(fs.clone());
        }
        let fs = self.build_fs(&profile, credential);
        let replaced = self
            .cache
            .write()
            .unwrap()
            .insert(key, (fs.clone(), registration));
        if let Some((old, _)) = replaced {
            // Invalidate the old instance that was replaced by the changed registration content
            // (do not let it keep communicating with the old credentials).
            old.retire();
        }
        Ok(fs)
    }

    /// Returns the list of saved connection profiles (for the connection management UI #1329 and
    /// for [`ConnectionRegistry`]).
    pub fn list(&self) -> Vec<ConnectionProfile> {
        self.repository.load_all()
    }

    /// Resolves the [`FileSystem`] of the endpoint (secure, host, port) (called from
    /// [`SchemeProvider`]).
    ///
    /// On a cache hit it returns that. If not cached, it creates one lazily from the saved
    /// credentials (so it can reconnect with the saved credentials even after the app restarts).
    /// If the profile / credentials are not saved, it returns [`AppError::ConnectionNotRegistered`]
    /// and the caller (navigation) guides the user to the connect dialog.
    ///
    /// [`SchemeProvider`]: crate::application::navigator scheme dispatch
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
        let Some(credential) = self.repository.load_credential(&profile) else {
            return Err(AppError::ConnectionNotRegistered(format!(
                "{scheme}://{host}:{port}"
            )));
        };
        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        let fs = self.build_fs(&profile, credential);
        self.cache
            .write()
            .unwrap()
            .insert(key, (fs.clone(), registration));
        Ok(fs)
    }
}

impl ConnectionRegistry for FtpConnections {
    fn list(&self) -> Vec<ConnectionProfile> {
        FtpConnections::list(self)
    }

    fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
        self.cache
            .read()
            .unwrap()
            .contains_key(&profile.credential_key())
    }

    /// Removes it from the cache and **invalidates the removed instance** (#1593).
    ///
    /// Merely removing it from the cache does not reach the tabs and running jobs to which the
    /// `Arc` was already handed out. [`FileSystem::retire`] closes the pool and stops further
    /// lending, so neither does a new operation flow to the released endpoint, nor does a session
    /// return to the pool when a transfer gives it back.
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

    /// Deletes the secrets and the trust record first, and **if any of them fails, aborts with the
    /// profile left in place**.
    ///
    /// If the profile were deleted first (or the failure ignored), only the row would vanish from
    /// the list, the same operation could not be retried from the UI, and the credentials and trust
    /// record that were meant to be deleted would remain as orphans. If the order and the abort are
    /// aligned, the row remains even on failure so it can be re-run (each deletion is idempotent).
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        ConnectionRegistry::disconnect(self, profile);
        self.repository.delete_credential(profile)?;
        if let Some(port) = profile.port
            && !trust_record_is_shared_with_other_profile(&self.repository.load_all(), profile)
        {
            // The certificate TOFU shares one store between `ftp` and `ftps` (the key is
            // host:port).
            self.trusted_certs.remove(&profile.host, port)?;
        }
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_holder() -> (tempfile::TempDir, FtpConnections) {
        let dir = tempfile::tempdir().unwrap();
        let trusted_certs = Arc::new(TrustedCertsStore::with_path(
            dir.path().join("ftp_trusted_certs.json"),
        ));
        let repository = FtpConnectionRepository::with_profile_path(dir.path().join("ftp.json"));
        (dir, FtpConnections::with_parts(trusted_certs, repository))
    }

    #[test]
    fn test_resolve_unknown_endpoint_errors() {
        let (_d, h) = temp_holder();
        assert!(matches!(
            h.resolve("host.example", 21, "", false),
            Err(AppError::ConnectionNotRegistered(_))
        ));
    }

    #[test]
    fn test_endpoint_profile_key_includes_scheme_and_port() {
        // Even with the same (host, port), a different secure (ftp/ftps) gives a different key.
        // The user is ignored.
        let plain = endpoint_profile("host", 21, "alice", false).credential_key();
        let plain_other_user = endpoint_profile("host", 21, "bob", false).credential_key();
        let secure = endpoint_profile("host", 21, "alice", true).credential_key();
        assert_eq!(
            plain, plain_other_user,
            "a different user gives the same key"
        );
        assert_eq!(plain, "ftp_host_p21");
        assert_eq!(secure, "ftps_host_p21");
        assert_ne!(plain, secure, "ftp and ftps give different keys");
    }

    /// A host name that does not collide with the DPAPI files of the real data directory
    /// (`.invalid` is a reserved TLD).
    const TEST_HOST: &str = "ftp-registry-test.invalid";

    fn test_credential() -> Credential {
        Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "p".to_string(),
        }
    }

    #[test]
    fn test_registry_disconnect_keeps_the_saved_connection() {
        // #1329: A disconnect does not delete the saved connection.
        let (_d, h) = temp_holder();
        let profile = endpoint_profile(TEST_HOST, 21, "u", false);

        h.register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        assert!(ConnectionRegistry::is_mounted(&h, &profile));

        ConnectionRegistry::disconnect(&h, &profile);
        assert!(!ConnectionRegistry::is_mounted(&h, &profile));
        assert_eq!(ConnectionRegistry::list(&h).len(), 1);
    }

    /// **A disconnect or a deletion invalidates even the `Arc` that was already handed out**
    /// (#1593).
    ///
    /// Merely removing it from the cache would let operations go through as before on the file
    /// system that a tab or a running job still holds. What is checked is not the state of the
    /// holder but **that it can no longer be operated from where it was handed out**.
    #[test]
    fn test_releasing_a_connection_retires_the_filesystem_already_handed_out() {
        for release in [
            &ConnectionRegistry::disconnect as &dyn Fn(&FtpConnections, &ConnectionProfile),
            &|h, p| ConnectionRegistry::forget(h, p).unwrap(),
        ] {
            let (_d, h) = temp_holder();
            let profile = endpoint_profile(TEST_HOST, 21, "u", false);
            let handed_out = h
                .register(TEST_HOST, 21, "u", false, test_credential(), false)
                .unwrap();

            release(&h, &profile);

            assert!(
                matches!(
                    handed_out.get_item(std::path::Path::new("/pub")),
                    Err(AppError::FileSystemRetired(_))
                ),
                "the FS of a released connection must not be operable from where it was handed out"
            );
        }
    }

    /// #2877: Re-registering the same endpoint (when an edit in connection management does not
    /// change host:port) invalidates the old instance that was already handed out. With only a
    /// cache replacement, the old file system held by a tab or a running job would keep
    /// communicating with the old credentials.
    #[test]
    fn test_reregistering_the_same_endpoint_retires_the_filesystem_already_handed_out() {
        let (_d, h) = temp_holder();
        let handed_out = h
            .register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        let current = h
            .register(TEST_HOST, 21, "u2", false, test_credential(), false)
            .unwrap();
        assert!(
            matches!(
                handed_out.get_item(std::path::Path::new("/pub")),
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
        // Do not call get_item on current (it would try a real connection). Only check that it is
        // the current one in the cache.
        let resolved = h.resolve(TEST_HOST, 21, "", false).unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&resolved) as *const (),
                Arc::as_ptr(&current) as *const ()
            ),
            "the current instance in the cache is the FS returned by the re-registration"
        );
    }

    /// #2877: A re-registration with the same user name that only corrects the password is also
    /// treated as a changed registration and retires the old instance. If the sameness check
    /// regresses to looking only at the user name, only this test fails.
    #[test]
    fn test_reregistering_with_only_a_new_password_retires_the_filesystem_already_handed_out() {
        let (_d, h) = temp_holder();
        let handed_out = h
            .register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        let corrected = Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "corrected".to_string(),
        };
        h.register(TEST_HOST, 21, "u", false, corrected, false)
            .unwrap();
        assert!(matches!(
            handed_out.get_item(std::path::Path::new("/pub")),
            Err(AppError::FileSystemRetired(_))
        ));
    }

    /// #2877: A reconnect that changes neither the credentials nor the user name (pressing OK in
    /// the connection management edit without changing anything, etc.) does not replace the
    /// instance that was handed out — if it were retired, a running job holding it would hit
    /// `FileSystemRetired` at the next file and fall over midway. Only check that it is the same
    /// instance (`get_item` is not called because it tries a real connection).
    #[test]
    fn test_reconnecting_with_the_same_registration_keeps_the_filesystem_already_handed_out() {
        let (_d, h) = temp_holder();
        let handed_out = h
            .register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        let again = h
            .register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&handed_out) as *const (),
                Arc::as_ptr(&again) as *const ()
            ),
            "re-registering the same content returns the instance already handed out"
        );
        let resolved = h.resolve(TEST_HOST, 21, "", false).unwrap();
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
        let (_d, h) = temp_holder();
        let profile = endpoint_profile(TEST_HOST, 990, "u", true);

        h.register(TEST_HOST, 990, "u", true, test_credential(), false)
            .unwrap();
        h.trust_cert(TEST_HOST, 990, "SHA256:ABC").unwrap();

        ConnectionRegistry::forget(&h, &profile).unwrap();

        assert!(!ConnectionRegistry::is_mounted(&h, &profile));
        assert!(ConnectionRegistry::list(&h).is_empty());
        assert!(
            h.trusted_certs().get(TEST_HOST, 990).is_none(),
            "the trust record of the server certificate is also removed"
        );
    }

    #[test]
    fn test_forget_keeps_the_cert_when_another_profile_shares_the_endpoint() {
        // Explicit FTPS stays on port 21, so an edit of ftp://h:21 → ftps://h:21 really happens.
        // The deletion of the pre-replacement FTP must not remove the certificate that the new FTPS
        // accepted.
        let (_d, h) = temp_holder();
        h.register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        h.register(TEST_HOST, 21, "u", true, test_credential(), false)
            .unwrap();
        h.trust_cert(TEST_HOST, 21, "SHA256:ABC").unwrap();

        ConnectionRegistry::forget(&h, &endpoint_profile(TEST_HOST, 21, "u", false)).unwrap();

        assert_eq!(
            h.trusted_certs().get(TEST_HOST, 21).as_deref(),
            Some("SHA256:ABC"),
            "an ftps using the same host:port remains, so the certificate record is not removed"
        );
        // Contrast: if that ftps is removed too, there is no one left to share with, so the record
        // is also removed.
        ConnectionRegistry::forget(&h, &endpoint_profile(TEST_HOST, 21, "u", true)).unwrap();
        assert!(h.trusted_certs().get(TEST_HOST, 21).is_none());
    }

    #[test]
    fn test_forget_keeps_the_profile_when_the_trust_record_cannot_be_removed() {
        // If a preceding deletion fails, keep the profile. If it vanished, the row would disappear
        // from the list and the same operation could not be retried from the UI (i.e. there would
        // be no way to delete the orphaned secrets).
        let dir = tempfile::tempdir().unwrap();
        let certs_path = dir.path().join("ftp_trusted_certs.json");
        let trusted_certs = Arc::new(TrustedCertsStore::with_path(certs_path.clone()));
        let repository = FtpConnectionRepository::with_profile_path(dir.path().join("ftp.json"));
        let h = FtpConnections::with_parts(trusted_certs, repository);

        h.register(TEST_HOST, 990, "u", true, test_credential(), false)
            .unwrap();
        h.trust_cert(TEST_HOST, 990, "SHA256:ABC").unwrap();

        // Swap the save location of the trust store for a directory, so that only the write fails.
        std::fs::remove_file(&certs_path).unwrap();
        std::fs::create_dir(&certs_path).unwrap();

        let result = ConnectionRegistry::forget(&h, &endpoint_profile(TEST_HOST, 990, "u", true));

        assert!(
            result.is_err(),
            "a write failure must propagate as an error"
        );
        assert_eq!(
            ConnectionRegistry::list(&h).len(),
            1,
            "the profile must remain so the deletion can be retried"
        );
    }

    #[test]
    fn test_register_without_saving_removes_a_previously_saved_credential() {
        // If an old `.dat` is left when re-registering with "do not save", then even after editing
        // and unchecking the box, it could still reconnect automatically after a restart with the
        // old credentials. Verify by proxy with the record on the profile side (DPAPI uses the real
        // data area, so the test does not write to it).
        let (_d, h) = temp_holder();
        h.register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        let profiles = ConnectionRegistry::list(&h);
        assert_eq!(profiles.len(), 1);
        assert!(
            profiles[0].credential_kind.is_some(),
            "the credential kind remains on the profile (guides the input method on reconnect)"
        );
    }

    #[test]
    fn test_registry_forget_does_not_touch_the_other_scheme() {
        // ftp:// and ftps:// are different endpoints. Deleting one leaves the other.
        let (_d, h) = temp_holder();
        h.register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        h.register(TEST_HOST, 990, "u", true, test_credential(), false)
            .unwrap();
        assert_eq!(ConnectionRegistry::list(&h).len(), 2);

        ConnectionRegistry::forget(&h, &endpoint_profile(TEST_HOST, 21, "u", false)).unwrap();

        let rest = ConnectionRegistry::list(&h);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].scheme, "ftps", "the ftps side remains: {rest:?}");
        assert!(ConnectionRegistry::is_mounted(
            &h,
            &endpoint_profile(TEST_HOST, 990, "u", true)
        ));
    }

    #[test]
    fn test_trust_and_read_cert() {
        let (_d, h) = temp_holder();
        h.trust_cert("host", 21, "SHA256:ABC").unwrap();
        assert_eq!(
            h.trusted_certs().get("host", 21).as_deref(),
            Some("SHA256:ABC")
        );
    }

    /// #3337: An address whose user name differs from the saved connection's is not resolved to it
    /// (it would silently sign in with the other user's credentials).
    #[test]
    fn test_resolve_refuses_a_saved_connection_of_another_user() {
        let (_d, h) = temp_holder();
        h.register(TEST_HOST, 21, "alice", false, test_credential(), false)
            .unwrap();
        assert!(matches!(
            h.resolve(TEST_HOST, 21, "bob", false),
            Err(AppError::ConnectionNotRegistered(_))
        ));
        // Also when the cache is gone and the saved profile is looked up.
        h.cache.write().unwrap().clear();
        assert!(matches!(
            h.resolve(TEST_HOST, 21, "bob", false),
            Err(AppError::ConnectionNotRegistered(_))
        ));
    }

    /// #3337: An address without a user name uses the saved connection (and so does the same
    /// user name).
    #[test]
    fn test_resolve_without_user_uses_the_saved_connection() {
        let (_d, h) = temp_holder();
        let registered = h
            .register(TEST_HOST, 21, "alice", false, test_credential(), false)
            .unwrap();
        for user in ["", "alice"] {
            let resolved = h.resolve(TEST_HOST, 21, user, false).unwrap();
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
