//! The shared holder of Seafile connections (#2537).
//!
//! One instance is shared across the whole app through an [`Arc`], and it consolidates scheme
//! resolution (obtaining a [`FileSystem`]) and the persistence of connection profiles and
//! credentials. It has the same shape as S3's
//! [`S3Connections`](crate::infrastructure::s3_filesystem::S3Connections), and because it is HTTP
//! it has no connection pool.
//!
//! # Endpoint identity
//!
//! Identified by **(scheme, host, port, user)**. The user is the Seafile sign-in name (an email
//! address). It is included in the identity so that the same server can be used by several accounts
//! at the same time.
//!
//! # Only the token is stored
//!
//! The only credential that goes into persistence and the cache is [`Credential::ApiToken`]. The
//! password merely passes through as an argument of [`login`](SeafileConnections::login) and never
//! reaches `register` as a type. **Deleting a connection does not revoke the token on the server
//! either**: the token is one per user and has the same value no matter how many times one logs
//! in (measurement), so revoking it would also log the same user out of their other clients (such
//! as the desktop sync client).
//!
//! # TLS
//!
//! Certificates are left to the normal verification of Windows / rustls. Self-signed HTTPS is out
//! of scope, and for development the plain `seafilehttp://` is used.

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::FileSystem;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::connection_filesystem::{CachedFileSystem, Registration};
use crate::infrastructure::seafile_filesystem::client::{
    AuthTokenOutcome, SeafileClient, SeafileEndpoint,
};
use crate::infrastructure::seafile_filesystem::filesystem::SeafileFileSystem;
use crate::infrastructure::seafile_filesystem::repository::SeafileConnectionRepository;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// Returns the scheme string, `seafile://` / `seafilehttp://`, from `secure`.
pub(crate) fn scheme_str(secure: bool) -> &'static str {
    if secure { "seafile" } else { "seafilehttp" }
}

/// The default port according to `secure` (HTTPS 443 / HTTP 80).
pub fn default_port(secure: bool) -> u16 {
    SeafileEndpoint::default_port(secure)
}

/// Builds a Seafile endpoint profile from (secure, host, port, user).
///
/// The user goes into **both `username` and `path`**. `username` is the raw user name, used for
/// display and for matching in resolve. `path` is there because
/// [`ConnectionProfile::credential_key`] builds the key only from `scheme/host/port/path` — without
/// it, different accounts on the same server would **fight over the same DPAPI file**.
///
/// `path` gets not the raw user name but a **reversible, alphanumeric-only encoding** (`u` + the
/// lowercase hex of the UTF-8). `credential_key` flattens everything other than alphanumerics and
/// `-` into `_`, so putting it in raw would make `john.doe@corp` and `john_doe@corp` (and
/// `john+doe@corp` too) the same key, the registration of one would overwrite the token of the
/// other, and resolve would return another person's FS.
///
/// The **single source** that decides the connection identity of Seafile. The connection-management
/// UI decides with [`ConnectionProfile::same_endpoint`] whether an edit replaced the connection
/// target, so use a profile built from here.
pub fn endpoint_profile(host: &str, port: u16, user: &str, secure: bool) -> ConnectionProfile {
    ConnectionProfile {
        scheme: scheme_str(secure).to_string(),
        host: host.to_string(),
        port: Some(port),
        path: (!user.is_empty()).then(|| format!("u{}", hex::encode(user.as_bytes()))),
        username: (!user.is_empty()).then(|| user.to_string()),
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

/// The result of [`SeafileConnections::login`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginOutcome {
    /// Sign-in succeeded. The API token.
    Token(String),
    /// 2FA is enabled and a one-time code is required.
    OtpRequired,
}

/// Extracts the API token from saved / registered credentials. Anything other than `ApiToken` is
/// treated as not set.
fn api_token(credential: Option<&Credential>, endpoint: &str) -> Result<String, AppError> {
    match credential {
        Some(Credential::ApiToken { token, .. }) => Ok(token.clone()),
        _ => Err(AppError::ConnectionNotRegistered(endpoint.to_string())),
    }
}

/// The shared holder of Seafile connections.
pub struct SeafileConnections {
    /// Persistence of profiles (JSON) / credentials (DPAPI).
    repository: SeafileConnectionRepository,
    /// A cache of endpoint (`credential_key`) → generated [`FileSystem`].
    /// The [`Registration`] in the value is the registration content that built that instance
    /// (#2885).
    cache: RwLock<HashMap<String, CachedFileSystem<dyn FileSystem>>>,
}

impl Default for SeafileConnections {
    fn default() -> Self {
        Self::new()
    }
}

impl SeafileConnections {
    /// Builds the holder with the repository at the default paths.
    pub fn new() -> Self {
        Self {
            repository: SeafileConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// For tests: builds by injecting a repository at temporary paths (does not pollute real data).
    #[cfg(test)]
    pub(super) fn with_repository(repository: SeafileConnectionRepository) -> Self {
        Self {
            repository,
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// For tests: returns a holder at the default paths as an `Arc` (a dummy for wiring tests).
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    fn build_client(
        host: &str,
        port: u16,
        secure: bool,
        token: Option<String>,
    ) -> Result<SeafileClient, AppError> {
        SeafileClient::new(
            SeafileEndpoint {
                host: host.to_string(),
                port,
                secure,
            },
            token,
        )
    }

    /// Builds a [`FileSystem`] from the profile and the token (it does not connect at this point).
    fn build_fs(
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let token = api_token(credential, &profile.endpoint_url())?;
        let secure = profile.scheme.eq_ignore_ascii_case(scheme_str(true));
        let port = profile.port.unwrap_or_else(|| default_port(secure));
        let client = Self::build_client(&profile.host, port, secure, Some(token))?;
        let label = format!("{}:{}", profile.host, port);
        Ok(Arc::new(SeafileFileSystem::new(Arc::new(client), label)))
    }

    /// Obtains an API token with a user name and password (and an optional one-time code).
    ///
    /// When 2FA is enabled and there is no code, it returns [`LoginOutcome::OtpRequired`] (the
    /// caller shows a code field and calls again). A rejection of the credentials or the code is
    /// [`AppError::AuthenticationError`] (with the server's message as the detail).
    pub fn login(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        user: &str,
        password: &str,
        otp: Option<&str>,
    ) -> Result<LoginOutcome, AppError> {
        let client = Self::build_client(host, port, secure, None)?;
        match block_on_async(client.auth_token(user, password, otp))?? {
            AuthTokenOutcome::Token(token) => Ok(LoginOutcome::Token(token)),
            AuthTokenOutcome::OtpRequired => Ok(LoginOutcome::OtpRequired),
            AuthTokenOutcome::Rejected(message) => Err(AppError::AuthenticationError(
                ErrorDetail::with_diagnostic("error-detail-credentials-rejected", message),
            )),
        }
    }

    /// Verifies the token in advance (hits `ping` once).
    ///
    /// [`register`](Self::register) connects lazily, so in the flow of the connection dialog this
    /// function checks before register, and on failure saving and caching are avoided.
    pub fn probe_auth(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        token: &str,
    ) -> Result<(), AppError> {
        let client = Self::build_client(host, port, secure, Some(token.to_string()))?;
        block_on_async(client.ping())??;
        Ok(())
    }

    /// Called after a connection is established: persists the profile (plus the token, optionally),
    /// generates and caches a [`FileSystem`], and returns it.
    ///
    /// `profile` is one built with [`endpoint_profile`]. `credential` must be a
    /// [`Credential::ApiToken`] (the password never reaches here). If `save` is false, **the token
    /// file saved earlier is deleted** ("do not save" is a declaration of state, and if it were
    /// left, even unchecking the box in an edit would let it reconnect automatically with the old
    /// token).
    pub fn register(
        &self,
        profile: &ConnectionProfile,
        credential: Credential,
        save: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        // Build the FS first and check the kind, so that nothing is persisted for anything other
        // than ApiToken.
        let fs = Self::build_fs(profile, Some(&credential))?;
        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        let mut profile = profile.clone();
        profile.credential_kind = Some(credential.kind());
        self.repository.upsert_profile(&profile)?;
        if save {
            self.repository.save_credential(&profile, &credential)?;
        } else {
            self.repository.delete_credential(&profile)?;
        }
        let key = profile.credential_key();
        // Replace and retire the old one only when the registration content has changed (#2885). If
        // it is the same, return the existing one — the token is one per user, so signing in again
        // does not change the registration content. Replacing would make a running job that holds
        // the old instance fail at its next file. The check and the insertion are done inside one
        // lock (so that an FS that `resolve` inserted in between is not silently retired).
        let mut cache = self.cache.write().unwrap();
        if let Some((cached, existing)) = cache.get(&key)
            && *existing == registration
        {
            return Ok(cached.clone());
        }
        let replaced = cache.insert(key, (fs.clone(), registration));
        drop(cache);
        if let Some((old, _)) = replaced {
            // Invalidate the old instance that was replaced (so that it does not keep communicating
            // with the old token).
            old.retire();
        }
        Ok(fs)
    }

    /// Returns the list of saved connection profiles.
    pub fn list(&self) -> Vec<ConnectionProfile> {
        self.repository.load_all()
    }

    /// Resolves the [`FileSystem`] of the endpoint (secure, host, port, user).
    ///
    /// On a cache hit it returns that. If not cached, it generates lazily from the saved
    /// profile / token. [`AppError::ConnectionNotRegistered`] if the profile is not saved or there
    /// is no token (the choice not to save, a decryption failure, or anything other than
    /// `ApiToken`).
    ///
    /// When `user` is empty, if there is **exactly one** connection registered for that endpoint it
    /// is used. When there are several, the first is not silently chosen and it is treated as not
    /// connected.
    pub fn resolve(
        &self,
        host: &str,
        port: u16,
        user: &str,
        secure: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let scheme = scheme_str(secure);
        if !user.is_empty() {
            let key = endpoint_profile(host, port, user, secure).credential_key();
            if let Some((fs, _)) = self.cache.read().unwrap().get(&key) {
                return Ok(fs.clone());
            }
        }

        let profile = select_profile(self.repository.load_all(), scheme, host, port, user)?;

        // Even when user is empty and it narrowed down to one, look at the cache of that profile.
        let key = profile.credential_key();
        if let Some((fs, _)) = self.cache.read().unwrap().get(&key) {
            return Ok(fs.clone());
        }

        let Some(credential) = self.repository.load_credential(&profile) else {
            return Err(AppError::ConnectionNotRegistered(format!(
                "{scheme}://{host}:{port}"
            )));
        };

        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        let fs = Self::build_fs(&profile, Some(&credential))?;
        self.cache
            .write()
            .unwrap()
            .insert(key, (fs.clone(), registration));
        Ok(fs)
    }
}

/// Narrows the saved profiles that match `scheme://host:port` (plus `user` if it is not empty) down
/// to one. Zero is unregistered, several is ambiguous (the first is not silently chosen).
fn select_profile(
    profiles: Vec<ConnectionProfile>,
    scheme: &str,
    host: &str,
    port: u16,
    user: &str,
) -> Result<ConnectionProfile, AppError> {
    let mut matches: Vec<ConnectionProfile> = profiles
        .into_iter()
        .filter(|p| {
            p.scheme == scheme
                && p.host == host
                && p.port == Some(port)
                && (user.is_empty() || p.username.as_deref() == Some(user))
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

impl ConnectionRegistry for SeafileConnections {
    fn list(&self) -> Vec<ConnectionProfile> {
        SeafileConnections::list(self)
    }

    fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
        self.cache
            .read()
            .unwrap()
            .contains_key(&profile.credential_key())
    }

    /// Removes it from the cache and **invalidates the instance that was removed** (#1593).
    ///
    /// The client holds the token, so merely removing it from the cache would let the `Arc`s
    /// already handed out (tabs, running jobs) keep communicating. [`FileSystem::retire`] closes
    /// that too. **The token on the server is not revoked** (see the module doc: other clients
    /// would be signed out).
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

    /// Two things are erased: the profile and the credentials. The credentials are erased first,
    /// and on failure it aborts leaving the profile (to avoid the row disappearing while an
    /// orphaned token remains).
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        ConnectionRegistry::disconnect(self, profile);
        self.repository.delete_credential(profile)?;
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
#[path = "connections_tests.rs"]
mod tests;
