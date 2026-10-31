//! The shared holder of S3 connections (#407).
//!
//! One instance is shared across the whole app as an [`Arc`], and it gathers scheme resolution
//! (obtaining a [`FileSystem`]) and the persistence of connection profiles / credentials. It is of
//! the same type as WebDAV's
//! [`WebDavConnections`](crate::infrastructure::webdav_filesystem::WebDavConnections), and since it
//! is HTTP it has no connection pool (reqwest's internal pool handles that).
//!
//! # Endpoint identity
//!
//! It is identified by **(scheme, host, port, access key ID)**. Unlike WebDAV, the user (= the
//! access key ID) is included in the identity because using the same endpoint **with several
//! accounts at the same time** is normal for S3 (a work and a personal AWS account, several users
//! of MinIO, and so on). `VirtualPath::S3` also holds `user`, so the two correspond.
//!
//! # TLS
//!
//! Certificates are left to the normal verification of Windows / rustls (there is no fingerprint
//! TOFU as in FTPS and WebDAV). This is because the targets are services such as AWS, Wasabi and R2
//! that **have certificates from a public CA**, and a self-signed S3-compatible server can use
//! plain `s3http://` for development. Self-signed HTTPS endpoints are out of scope for this Issue.

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::connection_filesystem::{CachedFileSystem, Registration};
use crate::infrastructure::s3_filesystem::client::{S3Client, S3Endpoint};
use crate::infrastructure::s3_filesystem::filesystem::S3FileSystem;
use crate::infrastructure::s3_filesystem::repository::S3ConnectionRepository;
use crate::infrastructure::s3_filesystem::sigv4::SigningCredentials;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// Returns the `s3://` / `s3http://` scheme string from `secure`.
pub(crate) fn scheme_str(secure: bool) -> &'static str {
    if secure { "s3" } else { "s3http" }
}

/// The default port according to `secure` (HTTPS 443 / HTTP 80).
pub fn default_port(secure: bool) -> u16 {
    S3Endpoint::default_port(secure)
}

/// Builds the S3 endpoint profile from (secure, host, port, access key ID).
///
/// The access key ID goes into **both `username` and `path`**. `username` is for display and
/// reconnection; `path` is because [`ConnectionProfile::credential_key`] builds the key only from
/// `scheme/host/port/path` — without it here, different accounts on the same endpoint would
/// **fight over the same DPAPI file**.
///
/// This is the **single source** that decides the connection identity of S3. The connection
/// management UI (#1329) uses the profile built here, because it judges with
/// [`ConnectionProfile::same_endpoint`] whether an edit replaced the connection target.
pub fn endpoint_profile(
    host: &str,
    port: u16,
    access_key_id: &str,
    secure: bool,
) -> ConnectionProfile {
    ConnectionProfile {
        scheme: scheme_str(secure).to_string(),
        host: host.to_string(),
        port: Some(port),
        path: (!access_key_id.is_empty()).then(|| access_key_id.to_string()),
        username: (!access_key_id.is_empty()).then(|| access_key_id.to_string()),
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

/// Extracts the values for signing from the credentials. S3 accepts only the access-key method.
fn signing_credentials(credential: Option<&Credential>) -> Result<SigningCredentials, AppError> {
    match credential {
        Some(Credential::AccessKey {
            access_key_id,
            secret_access_key,
            region,
        }) => Ok(SigningCredentials {
            access_key_id: access_key_id.clone(),
            secret_access_key: secret_access_key.clone(),
            region: region.clone(),
        }),
        // Anonymous access is not handled. S3 does not accept an unsigned request (except a GET on
        // a public bucket) and cannot even list, so connecting without credentials shows nothing.
        _ => Err(AppError::AuthenticationError(
            "S3 requires an access key ID and a secret access key"
                .to_string()
                .into(),
        )),
    }
}

/// The shared holder of S3 connections.
pub struct S3Connections {
    /// Persistence of the profiles (JSON) / credentials (DPAPI).
    repository: S3ConnectionRepository,
    /// A cache of endpoint (`credential_key`) → generated [`FileSystem`].
    cache: RwLock<HashMap<String, CachedFileSystem<dyn FileSystem>>>,
}

impl Default for S3Connections {
    fn default() -> Self {
        Self::new()
    }
}

impl S3Connections {
    /// Builds the holder with the repository at the default path.
    pub fn new() -> Self {
        Self {
            repository: S3ConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// For tests: builds it by injecting a repository at a temporary path (so real data is not
    /// polluted).
    #[cfg(test)]
    pub(super) fn with_repository(repository: S3ConnectionRepository) -> Self {
        Self {
            repository,
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// For tests: returns a holder at the default path as an `Arc` (a dummy for wiring tests).
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// Assembles the client (it does not connect at this point).
    ///
    /// The **default** addressing style (path-style / virtual-hosted) is derived from the host name
    /// ([`S3Endpoint::default_path_style`]). The user is not made to choose because all the
    /// services named as targets (AWS / Wasabi / R2 / MinIO) work correctly with the default, and
    /// adding one more setting would create room for mix-ups.
    ///
    /// Even when the default is virtual-hosted, **when the bucket name cannot be a DNS name it
    /// falls back to path-style per request** ([`S3Endpoint::use_path_style`]). The problem that a
    /// dotted bucket does not match the HTTPS wildcard certificate is absorbed there.
    fn build_client(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        credential: Option<&Credential>,
    ) -> Result<S3Client, AppError> {
        let endpoint = S3Endpoint {
            host: host.to_string(),
            port,
            secure,
            path_style: S3Endpoint::default_path_style(host),
        };
        S3Client::new(endpoint, signing_credentials(credential)?)
    }

    /// Builds a [`FileSystem`] from the profile and the credentials.
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let secure = profile.scheme.eq_ignore_ascii_case(scheme_str(true));
        let port = profile.port.unwrap_or_else(|| default_port(secure));
        let client = self.build_client(&profile.host, port, secure, credential)?;
        let label = format!("{}:{}", profile.host, port);
        Ok(Arc::new(S3FileSystem::new(Arc::new(client), label)))
    }

    /// Verifies the credentials in advance (it actually calls S3 once).
    ///
    /// [`register`](Self::register) connects lazily, so it does not fail at that point even if the
    /// credentials are wrong. In the connection dialog's flow, this function is used to check
    /// **before** register, and on failure it presents the error immediately so that saving and
    /// caching are avoided (the same role as WebDAV's `probe_auth`).
    ///
    /// # What is sent depends on whether a starting bucket was specified
    ///
    /// **It must not be fixed to `ListBuckets`.** That requires `s3:ListAllMyBuckets`, **a
    /// different action**. An access key granted permission only for a specific bucket (a normal
    /// configuration under least privilege) gets a 403 there and cannot even register the
    /// connection.
    ///
    /// - The starting path contains a bucket → check by **listing just one entry of that bucket**
    ///   (it passes with `s3:ListBucket` alone).
    /// - No bucket specified (starting from the root) → `ListBuckets`. Showing the root listing
    ///   needs this permission anyway, so checking it here is correct.
    pub fn probe_auth(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        bucket: Option<&str>,
        credential: &Credential,
    ) -> Result<(), AppError> {
        let client = self.build_client(host, port, secure, Some(credential))?;
        match bucket {
            Some(bucket) if !bucket.is_empty() => {
                block_on_async(client.list_objects_v2(bucket, "", Some("/"), None))??;
            }
            _ => {
                block_on_async(client.list_buckets())??;
            }
        }
        Ok(())
    }

    /// Called after the connection dialog is established: persists the profile (and optionally the
    /// credentials), generates and caches a [`FileSystem`], and returns it.
    pub fn register(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        credential: Credential,
        save_credentials: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let access_key_id = credential.username().unwrap_or_default().to_string();
        let mut profile = endpoint_profile(host, port, &access_key_id, secure);
        profile.credential_kind = Some(credential.kind());
        self.repository.upsert_profile(&profile)?;
        if save_credentials {
            self.repository.save_credential(&profile, &credential)?;
        } else {
            // "Do not save" is a **declaration of state**. If a previously saved `.dat` were left,
            // then even after unchecking it in an edit, the app could still reconnect automatically
            // after a restart with the old secret key (a review finding of #1329).
            self.repository.delete_credential(&profile)?;
        }
        let key = profile.credential_key();
        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        // Replace and retire the old one only when the registration changed (#2877). If it is the
        // same, return the existing one — so that a reconnect that does not change the credentials
        // does not bring down a running job that holds the old instance.
        if let Some((fs, existing)) = self.cache.read().unwrap().get(&key)
            && *existing == registration
        {
            return Ok(fs.clone());
        }
        let fs = self.build_fs(&profile, Some(&credential))?;
        let replaced = self
            .cache
            .write()
            .unwrap()
            .insert(key, (fs.clone(), registration));
        if let Some((old, _)) = replaced {
            // The old instance replaced by the changed registration is retired (so that it does not
            // keep communicating with the old secret key). The identity of S3 includes the access
            // key ID, so what gets replaced here is a re-registration that changed only the secret
            // key or the region.
            old.retire();
        }
        Ok(fs)
    }

    /// Returns the list of saved connection profiles (for the connection management UI #1329 and
    /// [`ConnectionRegistry`]).
    pub fn list(&self) -> Vec<ConnectionProfile> {
        self.repository.load_all()
    }

    /// Resolves the [`FileSystem`] of the endpoint (secure, host, port, access key ID) (called from
    /// scheme resolution).
    ///
    /// On a cache hit it returns that. If not cached, it generates one lazily from the saved
    /// profile / credentials (so it can reconnect with the saved credentials even after the app
    /// restarts). If the profile is not saved, it returns [`AppError::ConnectionNotRegistered`] and
    /// the caller (navigation) guides the user to the connection dialog.
    ///
    /// When `access_key_id` is empty (the form typed directly into the address bar, such as
    /// `s3://host/bucket`), **if exactly one connection is registered for that endpoint**, that one
    /// is used. If there are several, it cannot decide which one is meant, so it is treated as not
    /// connected (silently picking the first would operate on an unintended account).
    pub fn resolve(
        &self,
        host: &str,
        port: u16,
        access_key_id: &str,
        secure: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let scheme = scheme_str(secure);
        if !access_key_id.is_empty() {
            let key = endpoint_profile(host, port, access_key_id, secure).credential_key();
            if let Some((fs, _)) = self.cache.read().unwrap().get(&key) {
                return Ok(fs.clone());
            }
        }

        let profile = select_profile(
            self.repository.load_all(),
            scheme,
            host,
            port,
            access_key_id,
        )?;
        // A path that omits the access key ID also looks at the cache of the narrowed-down profile
        // first (#2877). If it rebuilt without looking, every resolution would throw away a
        // different instance by overwriting it without retiring it, a tab would keep holding the one
        // retired by a re-registration, and the identity comparison for swapping would not hold.
        if let Some((fs, _)) = self.cache.read().unwrap().get(&profile.credential_key()) {
            return Ok(fs.clone());
        }

        let credential = self.repository.load_credential(&profile);
        // When the credentials cannot be read (the user chose not to save them / DPAPI decryption
        // failed), treat it as "not connected" and guide the user to the connection dialog (the
        // same decision as WebDAV).
        let Some(credential) = credential else {
            return Err(AppError::ConnectionNotRegistered(format!(
                "{scheme}://{host}:{port}"
            )));
        };

        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        let fs = self.build_fs(&profile, Some(&credential))?;
        self.cache
            .write()
            .unwrap()
            .insert(profile.credential_key(), (fs.clone(), registration));
        Ok(fs)
    }
}

/// Narrows the saved profiles that match `scheme://host:port` (plus `access_key_id` if it is not
/// empty) down to one. Zero is unregistered, several is ambiguous (the first is not silently
/// picked).
fn select_profile(
    profiles: Vec<ConnectionProfile>,
    scheme: &str,
    host: &str,
    port: u16,
    access_key_id: &str,
) -> Result<ConnectionProfile, AppError> {
    let mut matches: Vec<ConnectionProfile> = profiles
        .into_iter()
        .filter(|p| {
            p.scheme == scheme
                && p.host == host
                && p.port == Some(port)
                && (access_key_id.is_empty() || p.username.as_deref() == Some(access_key_id))
        })
        .collect();
    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => Err(AppError::ConnectionNotRegistered(format!(
            "{scheme}://{host}:{port}"
        ))),
        n => Err(AppError::ConnectionAmbiguous {
            endpoint: format!("{scheme}://{host}:{port}"),
            count: n,
        }),
    }
}

impl ConnectionRegistry for S3Connections {
    fn list(&self) -> Vec<ConnectionProfile> {
        S3Connections::list(self)
    }

    fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
        self.cache
            .read()
            .unwrap()
            .contains_key(&profile.credential_key())
    }

    /// Removes it from the cache and **retires the removed instance** (#1593).
    ///
    /// S3 has no connection pool because it is HTTP, but in exchange the [`S3Client`] holds the
    /// access key. Merely removing it from the cache would let a tab or a running job that already
    /// received the `Arc` **keep communicating with the credentials that were supposed to be
    /// erased**. [`FileSystem::retire`] retires the client and closes that gap as well.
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

    /// S3 has no certificate TOFU (it leaves verification to a public CA), so what is erased is the
    /// two items: the profile and the credentials.
    ///
    /// The credentials are erased first, and **on failure it aborts while leaving the profile in
    /// place**. If the profile were erased first (or the failure were ignored), only the row would
    /// disappear from the list, the same operation could not be redone from the UI, and the secret
    /// key that was meant to be erased would remain as an orphan.
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        ConnectionRegistry::disconnect(self, profile);
        self.repository.delete_credential(profile)?;
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
#[path = "connections_tests.rs"]
mod tests;
