//! The shared holder of SFTP connections (#539 Phase 2c).
//!
//! One instance is shared as an [`Arc`] across the whole app, and it gathers scheme resolution
//! (obtaining a [`FileSystem`]), persistence of connection profiles / credentials, and host key
//! TOFU. It corresponds to the cloud's
//! [`CloudFileSystems`](crate::application::navigator::CloudFileSystems), but instead of a fixed
//! number of services it lazily creates and caches a [`FileSystem`] **per destination endpoint**.
//!
//! # Endpoint identity
//!
//! In line with [`ConnectionProfile::same_endpoint`] of the credential abstraction (#885), an
//! SFTP endpoint is identified by **(host, port)** (the user name is not part of the identifier).
//! One set of profile / credentials is therefore kept per server (connecting to the same server
//! as a different user overwrites it). In most uses a server is connected to as a single user, so
//! this limitation is accepted. A location whose user name differs from the saved connection's is
//! however not resolved to it (#3337): it is "not connected", so the connect dialog opens. An
//! address without a user name uses the saved one.

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::connection_filesystem::{
    CachedFileSystem, ConnectionFileSystem, ConnectionPool, Registration, select_endpoint_profile,
    user_matches,
};
use crate::infrastructure::sftp_filesystem::blocking::SftpRuntime;
use crate::infrastructure::sftp_filesystem::host_key::{CapturedHostKey, KnownHostsStore};
use crate::infrastructure::sftp_filesystem::provider::SftpProvider;
use crate::infrastructure::sftp_filesystem::repository::{SFTP_SCHEME, SftpConnectionRepository};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;
use tokio::runtime::Builder;

/// The timeout for establishing a connection and for the probe.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// The shared holder of SFTP connections.
pub struct SftpConnections {
    /// A dedicated multi-thread runtime that drives the async of russh (independent of the
    /// app-wide tokio). It is **created lazily** (no worker threads are started for a user who
    /// never uses sftp://).
    runtime: OnceLock<Arc<SftpRuntime>>,
    /// The known_hosts store for host key TOFU (shared by connections and the TOFU probe).
    known_hosts: Arc<KnownHostsStore>,
    /// Persistence of profiles (JSON) / credentials (DPAPI).
    repository: SftpConnectionRepository,
    /// A cache of endpoint (`credential_key`) → the created [`FileSystem`].
    ///
    /// The value is held as the concrete type rather than `Arc<dyn FileSystem>` because a
    /// disconnect (#1329) calls the pool's [`ConnectionFileSystem::disconnect`]. Type erasure is
    /// done when the value is taken out. The [`Registration`] of the value is the registration
    /// content that created that instance (#2877).
    cache: RwLock<HashMap<String, CachedFileSystem<ConnectionFileSystem<SftpProvider>>>>,
    /// Test only: endpoint (`credential_key`) → the [`FileSystem`] to substitute (#2073).
    ///
    /// `cache` holds the concrete type for disconnects (#1329), so a mock cannot be inserted into
    /// it. This is the hook for a test that resolves the SFTP rows of the cross-aggregation list
    /// with `resolve_fs` to assign mock file systems of different instances to different hosts.
    /// `resolve` looks at this first.
    #[cfg(test)]
    test_overrides: RwLock<HashMap<String, Arc<dyn FileSystem>>>,
}

impl Default for SftpConnections {
    fn default() -> Self {
        Self::new()
    }
}

/// Builds the endpoint profile of SFTP from (host, port, user).
/// `path` is None (the browse path on the server is not part of the endpoint identifier).
///
/// The **single source** that decides the connection identity of SFTP. The connection management
/// UI (#1329) decides with [`ConnectionProfile::same_endpoint`] whether an edit replaced the
/// destination, so it uses a profile made here (if the deciding side copied the identity rules,
/// they would inevitably drift).
pub fn endpoint_profile(host: &str, port: u16, user: &str) -> ConnectionProfile {
    ConnectionProfile {
        scheme: SFTP_SCHEME.to_string(),
        host: host.to_string(),
        port: Some(port),
        path: None,
        username: (!user.is_empty()).then(|| user.to_string()),
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

impl SftpConnections {
    /// Builds the holder with a repository at the default path (the runtime is created lazily on
    /// first use).
    pub fn new() -> Self {
        Self {
            runtime: OnceLock::new(),
            known_hosts: Arc::new(KnownHostsStore::new()),
            repository: SftpConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
            #[cfg(test)]
            test_overrides: RwLock::new(HashMap::new()),
        }
    }

    /// For tests: builds with an injected known_hosts / repository at temporary paths (the real
    /// data directory is not polluted).
    #[cfg(test)]
    fn with_parts(known_hosts: Arc<KnownHostsStore>, repository: SftpConnectionRepository) -> Self {
        Self {
            runtime: OnceLock::new(),
            known_hosts,
            repository,
            cache: RwLock::new(HashMap::new()),
            test_overrides: RwLock::new(HashMap::new()),
        }
    }

    /// For tests: returns a holder with the default paths and a lazy runtime as an `Arc` (a dummy
    /// for wiring tests).
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// For tests: substitutes the file system of the endpoint `(host, port)` (no real connection
    /// is made). For the reason, see the doc of [`test_overrides`](Self::test_overrides).
    #[cfg(test)]
    pub(crate) fn inject_for_test(&self, host: &str, port: u16, fs: Arc<dyn FileSystem>) {
        let key = endpoint_profile(host, port, "").credential_key();
        self.test_overrides.write().unwrap().insert(key, fs);
    }

    /// Lazily creates and returns the dedicated runtime (the multi-thread runtime is started only
    /// the first time).
    fn runtime(&self) -> Arc<SftpRuntime> {
        self.runtime
            .get_or_init(|| {
                Arc::new(SftpRuntime::new(
                    Builder::new_multi_thread()
                        .worker_threads(1)
                        .enable_all()
                        .build()
                        .expect("failed to create SFTP runtime"),
                ))
            })
            .clone()
    }

    /// Borrows the known_hosts store used for TOFU verification.
    pub fn known_hosts(&self) -> &Arc<KnownHostsStore> {
        &self.known_hosts
    }

    /// Creates a new provider (the runtime and known_hosts are shared).
    fn new_provider(&self) -> SftpProvider {
        SftpProvider::new(self.runtime(), self.known_hosts.clone())
    }

    /// Builds a lazily connecting file system from a profile and credentials (it does not connect
    /// at this point).
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Credential,
    ) -> Arc<ConnectionFileSystem<SftpProvider>> {
        let pool = ConnectionPool::new(self.new_provider(), profile.clone(), Some(credential));
        Arc::new(ConnectionFileSystem::new(pool))
    }

    /// Fetches only the host key (the TOFU probe). The UI uses it for the acceptance decision.
    pub fn probe_host_key(&self, host: &str, port: u16) -> Result<CapturedHostKey, AppError> {
        self.new_provider()
            .probe_host_key(host, port, CONNECT_TIMEOUT)
    }

    /// Records the host key as trusted (when a TOFU acceptance or a key update is confirmed).
    pub fn trust_host_key(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        self.known_hosts.insert(host, port, fingerprint)
    }

    /// Pre-validates the credentials: actually opens one connection, goes through authentication,
    /// and disconnects immediately on success.
    ///
    /// [`register`](Self::register) creates a lazily connecting [`FileSystem`], so even if the
    /// credentials are wrong it does not fail at that point; it becomes an authentication error
    /// only at the first background listing (by then the wrong credentials may already be saved
    /// with DPAPI and cached). In the connect dialog flow, authentication is confirmed with this
    /// function **before** register, and on failure it is presented to the user immediately,
    /// avoiding the saving and caching.
    ///
    /// The host key is verified with [`HostKeyMode::Strict`](super::session), so
    /// [`trust_host_key`](Self::trust_host_key) must already have been done (the connect dialog
    /// calls this after the TOFU acceptance). Unlike the TOFU probe
    /// ([`probe_host_key`](Self::probe_host_key)), it is safe to call from the UI thread (inside
    /// the tokio runtime context), because the provider side runs `block_on` through a scratch
    /// thread when needed.
    pub fn probe_auth(
        &self,
        host: &str,
        port: u16,
        user: &str,
        credential: &Credential,
    ) -> Result<(), AppError> {
        let profile = endpoint_profile(host, port, user);
        self.new_provider()
            .validate_connection(&profile, credential, CONNECT_TIMEOUT)
    }

    /// Called after the connect dialog completes: persists the profile (and optionally the
    /// credentials), creates and caches a [`FileSystem`], and returns it.
    pub fn register(
        &self,
        host: &str,
        port: u16,
        user: &str,
        credential: Credential,
        save_credentials: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let mut profile = endpoint_profile(host, port, user);
        profile.credential_kind = Some(credential.kind());
        self.repository.upsert_profile(&profile)?;
        if save_credentials {
            self.repository.save_credential(&profile, &credential)?;
        } else {
            // "Do not save" is a **declaration of state**, not "do nothing". If a previously saved
            // `.dat` were left, then even after editing the connection and unchecking the box, it
            // could still reconnect automatically after a restart with the old password / key
            // (a review finding in #1329).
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

    /// Resolves the [`FileSystem`] of the endpoint (host, port) (called from [`SchemeProvider`]).
    ///
    /// `user` is the user name of the address. If it is not empty and differs from the saved
    /// connection's user, the result is [`AppError::ConnectionNotRegistered`] (#3337); an empty
    /// one uses the saved connection.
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
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let key = endpoint_profile(host, port, "").credential_key();
        #[cfg(test)]
        if let Some(fs) = self.test_overrides.read().unwrap().get(&key) {
            return Ok(fs.clone());
        }
        if let Some((fs, registration)) = self.cache.read().unwrap().get(&key) {
            // The repository holds the same single user per (host, port), so a mismatch does not
            // fall through to it.
            if user_matches(user, registration.username.as_deref()) {
                return Ok(fs.clone());
            }
            return Err(AppError::ConnectionNotRegistered(format!(
                "{SFTP_SCHEME}://{host}:{port}"
            )));
        }
        // Look up the saved profile by (host, port, user).
        let profile = select_endpoint_profile(
            self.repository.load_all(),
            &endpoint_profile(host, port, ""),
            user,
        )?;
        let Some(credential) = self.repository.load_credential(&profile) else {
            return Err(AppError::ConnectionNotRegistered(format!(
                "{SFTP_SCHEME}://{host}:{port}"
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

impl ConnectionRegistry for SftpConnections {
    fn list(&self) -> Vec<ConnectionProfile> {
        SftpConnections::list(self)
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

    /// Deletes the secrets and the host key first, and **if any of them fails, aborts with the
    /// profile left in place**.
    ///
    /// If the profile were deleted first (or the failure ignored), only the row would vanish from
    /// the list, the same operation could not be retried from the UI, and the credentials and
    /// host key that were meant to be deleted would remain as orphans.
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        ConnectionRegistry::disconnect(self, profile);
        self.repository.delete_credential(profile)?;
        if let Some(port) = profile.port {
            // The key of known_hosts is also `host:port`, but the identity of SFTP is (sftp, host,
            // port) and only SFTP uses this store, so no other profile shares the same key (FTP /
            // WebDAV share one store between two schemes, so they need a check for collateral
            // deletion).
            self.known_hosts.remove(&profile.host, port)?;
        }
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A holder at temporary paths (the real data directory is not polluted).
    fn temp_holder() -> (tempfile::TempDir, SftpConnections) {
        let dir = tempfile::tempdir().unwrap();
        let known_hosts = Arc::new(KnownHostsStore::with_path(
            dir.path().join("known_hosts.json"),
        ));
        let repository = SftpConnectionRepository::with_profile_path(dir.path().join("sftp.json"));
        (dir, SftpConnections::with_parts(known_hosts, repository))
    }

    #[test]
    fn test_resolve_unknown_endpoint_errors() {
        let (_d, h) = temp_holder();
        assert!(matches!(
            h.resolve("host.example", 22, ""),
            Err(AppError::ConnectionNotRegistered(_))
        ));
    }

    #[test]
    fn test_endpoint_profile_key_ignores_user() {
        // If (host, port) is the same, the cache key (credential_key) is identical even when the
        // user differs.
        let a = endpoint_profile("host", 22, "alice").credential_key();
        let b = endpoint_profile("host", 22, "bob").credential_key();
        assert_eq!(a, b);
        assert_eq!(a, "sftp_host_p22");
        // A different port gives a different key.
        let c = endpoint_profile("host", 2222, "alice").credential_key();
        assert_ne!(a, c);
    }

    /// A host name that does not collide with the DPAPI files of the real data directory
    /// (`.invalid` is a reserved TLD).
    const TEST_HOST: &str = "sftp-registry-test.invalid";

    fn test_credential() -> Credential {
        Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "p".to_string(),
        }
    }

    #[test]
    fn test_registry_disconnect_keeps_the_saved_connection() {
        // #1329: A disconnect only "releases the current session" and does not delete the saved
        // connection.
        let (_d, h) = temp_holder();
        let profile = endpoint_profile(TEST_HOST, 22, "u");

        assert!(
            !ConnectionRegistry::is_mounted(&h, &profile),
            "not connected before registration"
        );

        // save_credentials=false: writes only the profile JSON (at a temporary path) and does not
        // touch DPAPI.
        h.register(TEST_HOST, 22, "u", test_credential(), false)
            .unwrap();
        assert!(ConnectionRegistry::is_mounted(&h, &profile));
        assert_eq!(ConnectionRegistry::list(&h).len(), 1);

        ConnectionRegistry::disconnect(&h, &profile);
        assert!(!ConnectionRegistry::is_mounted(&h, &profile));
        assert_eq!(
            ConnectionRegistry::list(&h).len(),
            1,
            "a disconnect must not delete the saved connection"
        );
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
            // A disconnect and a deletion differ only in "whether the saved settings remain"; the
            // handling of the handed-out file system is the same.
            &ConnectionRegistry::disconnect as &dyn Fn(&SftpConnections, &ConnectionProfile),
            &|h, p| ConnectionRegistry::forget(h, p).unwrap(),
        ] {
            let (_d, h) = temp_holder();
            let profile = endpoint_profile(TEST_HOST, 22, "u");
            let handed_out = h
                .register(TEST_HOST, 22, "u", test_credential(), false)
                .unwrap();

            release(&h, &profile);

            assert!(
                matches!(
                    handed_out.get_item(std::path::Path::new("/home")),
                    Err(AppError::FileSystemRetired(_))
                ),
                "a released connection's file system must not be operable from where it was handed out"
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
            .register(TEST_HOST, 22, "u", test_credential(), false)
            .unwrap();
        let current = h
            .register(TEST_HOST, 22, "u2", test_credential(), false)
            .unwrap();
        assert!(
            matches!(
                handed_out.get_item(std::path::Path::new("/home")),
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
        let resolved = h.resolve(TEST_HOST, 22, "").unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&resolved) as *const (),
                Arc::as_ptr(&current) as *const ()
            ),
            "the current instance in the cache is the file system returned by re-registration"
        );
    }

    /// #2877: A re-registration with the same user name that only corrects the password is also
    /// treated as a changed registration and retires the old instance. If the sameness check
    /// regresses to looking only at the user name, only this test fails.
    #[test]
    fn test_reregistering_with_only_a_new_password_retires_the_filesystem_already_handed_out() {
        let (_d, h) = temp_holder();
        let handed_out = h
            .register(TEST_HOST, 22, "u", test_credential(), false)
            .unwrap();
        let corrected = Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "corrected".to_string(),
        };
        h.register(TEST_HOST, 22, "u", corrected, false).unwrap();
        assert!(matches!(
            handed_out.get_item(std::path::Path::new("/home")),
            Err(AppError::FileSystemRetired(_))
        ));
    }

    /// #2877: A reconnect that changes neither the credentials nor the user name (such as pressing
    /// OK in a connection management edit without changing anything) does not replace the instance
    /// that was handed out — retiring it would make a running job holding it hit
    /// `FileSystemRetired` on the next file and fail half-way. Only the sameness of the instance
    /// is checked (`get_item` is not called because it would try a real connection).
    #[test]
    fn test_reconnecting_with_the_same_registration_keeps_the_filesystem_already_handed_out() {
        let (_d, h) = temp_holder();
        let handed_out = h
            .register(TEST_HOST, 22, "u", test_credential(), false)
            .unwrap();
        let again = h
            .register(TEST_HOST, 22, "u", test_credential(), false)
            .unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&handed_out) as *const (),
                Arc::as_ptr(&again) as *const ()
            ),
            "re-registering the same content returns the instance already handed out"
        );
        let resolved = h.resolve(TEST_HOST, 22, "").unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&resolved) as *const (),
                Arc::as_ptr(&handed_out) as *const ()
            ),
            "the instance in the cache also stays the one already handed out"
        );
    }

    #[test]
    fn test_registry_forget_removes_profile_and_host_key() {
        // #1329: A deletion removes the profile and the TOFU record in addition to disconnecting.
        let (_d, h) = temp_holder();
        let profile = endpoint_profile(TEST_HOST, 22, "u");

        h.register(TEST_HOST, 22, "u", test_credential(), false)
            .unwrap();
        h.trust_host_key(TEST_HOST, 22, "SHA256:abc").unwrap();
        // A different endpoint for detecting collateral deletion (another port on the same host).
        h.trust_host_key(TEST_HOST, 2222, "SHA256:other").unwrap();

        ConnectionRegistry::forget(&h, &profile).unwrap();

        assert!(!ConnectionRegistry::is_mounted(&h, &profile));
        assert!(ConnectionRegistry::list(&h).is_empty());
        assert!(
            h.known_hosts().get(TEST_HOST, 22).is_none(),
            "the host key record is also deleted"
        );
        assert_eq!(
            h.known_hosts().get(TEST_HOST, 2222).as_deref(),
            Some("SHA256:other"),
            "the host key of the other port is not deleted as collateral"
        );
    }

    #[test]
    fn test_registry_forget_unknown_endpoint_succeeds() {
        // Deleting an entry that is not in the list is idempotent (it can happen with a double
        // click or a race with another session).
        let (_d, h) = temp_holder();
        let profile = endpoint_profile(TEST_HOST, 22, "u");
        ConnectionRegistry::forget(&h, &profile).unwrap();
        assert!(ConnectionRegistry::list(&h).is_empty());
    }

    #[test]
    fn test_trust_and_read_host_key() {
        let (_d, h) = temp_holder();
        h.trust_host_key("host", 22, "SHA256:abc").unwrap();
        assert_eq!(
            h.known_hosts().get("host", 22).as_deref(),
            Some("SHA256:abc")
        );
    }

    /// Verifies the holder end to end against a real SFTP dev server (`C:\tmp\sftp-devserver`,
    /// atmoz/sftp). Not part of CI (`#[ignore]`). Run with:
    /// `cargo test --lib sftp_filesystem::connections::tests::live_holder -- --ignored --nocapture`
    #[test]
    #[ignore = "requires local SFTP dev server at 127.0.0.1:2222"]
    fn live_holder_register_resolve_and_list() {
        use crate::domain::credential::Credential;
        use crate::domain::file_system::collect_directory;
        use std::path::Path;

        let (_d, h) = temp_holder();

        // TOFU: probe → the expected fingerprint matches → register the trust.
        let captured = h.probe_host_key("127.0.0.1", 2222).unwrap();
        assert_eq!(
            captured.fingerprint,
            "SHA256:B6eKOpVEwIUVg4f+3+vzw/FIpm5AKcuJs3GBmgJzx1I"
        );
        h.trust_host_key("127.0.0.1", 2222, &captured.fingerprint)
            .unwrap();

        // register: creates and caches the file system without saving credentials (save=false).
        let fs = h
            .register(
                "127.0.0.1",
                2222,
                "tester",
                Credential::UsernamePassword {
                    username: "tester".to_string(),
                    domain: None,
                    password: "testpass".to_string(),
                },
                false,
            )
            .unwrap();

        // /upload can be listed with the file system that register returned.
        let items = collect_directory(fs.as_ref(), Path::new("/upload")).unwrap();
        let names: std::collections::BTreeSet<_> = items.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains("hello.txt"), "got {names:?}");
        assert!(names.contains("日本語.txt"), "UTF-8 name; got {names:?}");

        // resolve returns the cached file system (the same instance).
        let resolved = h.resolve("127.0.0.1", 2222, "").unwrap();
        assert!(
            Arc::ptr_eq(&fs, &resolved),
            "resolve should return the cached FS registered above"
        );
    }

    /// Reproduction of the shutdown route (#2350): the holder drops together with the shared
    /// services inside `#[tokio::main]`, and the last reference to the owned runtime held by the
    /// provider in the connection cache is dropped there. With a plain `Runtime` the shutdown wait
    /// would panic (on a real machine it aborts with 0xC0000409 across the FFI).
    #[tokio::test]
    async fn dropping_holder_with_cached_fs_inside_async_context_does_not_panic() {
        let (_d, h) = temp_holder();
        // The connection is lazy, so it does not go to connect. Creating the provider starts the
        // runtime.
        h.register(TEST_HOST, 22, "u", test_credential(), false)
            .unwrap();
        assert!(
            h.runtime.get().is_some(),
            "register should create the runtime"
        );
        drop(h);
    }

    /// #3337: An address whose user name differs from the saved connection's is not resolved to it
    /// (it would silently sign in with the other user's credentials).
    #[test]
    fn test_resolve_refuses_a_saved_connection_of_another_user() {
        let (_d, h) = temp_holder();
        h.register(TEST_HOST, 22, "alice", test_credential(), false)
            .unwrap();
        assert!(matches!(
            h.resolve(TEST_HOST, 22, "bob"),
            Err(AppError::ConnectionNotRegistered(_))
        ));
        // Also when the cache is gone and the saved profile is looked up.
        h.cache.write().unwrap().clear();
        assert!(matches!(
            h.resolve(TEST_HOST, 22, "bob"),
            Err(AppError::ConnectionNotRegistered(_))
        ));
    }

    /// #3337: An address without a user name uses the saved connection (and so does the same
    /// user name).
    #[test]
    fn test_resolve_without_user_uses_the_saved_connection() {
        let (_d, h) = temp_holder();
        let registered = h
            .register(TEST_HOST, 22, "alice", test_credential(), false)
            .unwrap();
        for user in ["", "alice"] {
            let resolved = h.resolve(TEST_HOST, 22, user).unwrap();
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
