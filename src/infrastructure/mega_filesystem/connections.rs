//! The shared holder of MEGA connections (#2536).
//!
//! One instance is shared app-wide via [`Arc`], and it gathers scheme resolution (obtaining the
//! [`MegaFileSystem`]) and the persistence of connection profiles / credentials. It has the same
//! shape as Seafile's
//! [`SeafileConnections`](crate::infrastructure::seafile_filesystem::SeafileConnections).
//!
//! # Endpoint identity
//!
//! It is identified by **a fixed host (`mega.nz`) + the sign-in name**. The sign-in name is MEGA's
//! sign-in name (an email address; it is not case-sensitive, so it is normalized to lowercase). It is
//! included in the identity so that several accounts can be used at the same time on the same
//! machine.
//!
//! # Only the session is stored
//!
//! The only credentials that go into persistence or the cache are [`Credential::MegaSession`]. The
//! password merely passes through as an argument of [`login`](MegaConnections::login), and is never
//! handed to `register` as a type.
//!
//! **Unlike Seafile, deleting a connection closes the session on the server side (`sml`).**
//! Seafile's token is one per user and has the same value however many times one signs in, so
//! revoking it would also sign out the other clients. A MEGA session is separate for every sign-in,
//! so closing it affects nothing else. The closing communication is **done on a background thread and
//! its result is not awaited** (because it is called from the connection management dialog = the UI
//! thread; the deletion finishes immediately even offline). The deletion continues even if it fails
//! (best effort).
//!
//! # Resolution does not communicate
//!
//! [`resolve`](MegaConnections::resolve) is called from scheme resolution (the UI thread), so it
//! returns an FS that holds the saved session **without resuming it**
//! ([`MegaFileSystem::with_pending_session`]). Resuming happens on the first operation (a worker
//! thread). The resolution of SFTP / Seafile also only builds the client and does not communicate.
//!
//! # An expired session
//!
//! Even if resuming fails with `Unauthorized`, the saved credentials are **not deleted** (Seafile
//! too does not automatically delete an expired token). This is so that credentials are not lost to
//! a transient failure, and when the user signs in again and calls
//! [`register`](MegaConnections::register) they are overwritten.

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::mega_filesystem::client::{
    LoginOutcome as ClientLoginOutcome, MEGA_API_BASE, MegaClient, MegaSession, RetryPolicy,
};
use crate::infrastructure::mega_filesystem::crypto::{b64_decode, b64_encode};
use crate::infrastructure::mega_filesystem::filesystem::MegaFileSystem;
use crate::infrastructure::mega_filesystem::repository::MegaConnectionRepository;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// The scheme name of the connection profile.
pub(crate) const MEGA_SCHEME: &str = "mega";
/// The host is fixed (there is no server the user can choose).
pub(crate) const MEGA_HOST: &str = "mega.nz";

/// The canonical form of a sign-in name (lowercase, with surrounding whitespace removed). MEGA is
/// not case-sensitive about sign-in names ([`MegaClient::login`] also applies the same normalization
/// before sending to the server).
fn normalize_login(login: &str) -> String {
    login.trim().to_lowercase()
}

/// Builds a MEGA endpoint profile from a sign-in name.
///
/// The sign-in name goes into **both `username` and `path`**. `username` is the normalized name used
/// for display and for matching in resolve. `path` is needed because
/// [`ConnectionProfile::credential_key`] builds the key only from `scheme/host/port/path` — without
/// it here, different accounts would **fight over the same DPAPI file**.
///
/// `path` takes not the raw sign-in name but a **reversible, alphanumeric-only encoding** (`u` + the
/// lowercase hex of the UTF-8). `credential_key` collapses everything other than alphanumerics and
/// `-` into `_`, so putting the raw name in would make `a.b@x` and `a_b@x` (and `a+b@x`) the same
/// key, and the registration of one would overwrite the session of the other and return someone
/// else's FS.
///
/// The **single source** that decides the identity of a MEGA connection. The connection management
/// UI judges whether the endpoint was replaced by an edit with [`ConnectionProfile::same_endpoint`],
/// so use a profile built from here.
pub fn endpoint_profile(login: &str) -> ConnectionProfile {
    let login = normalize_login(login);
    ConnectionProfile {
        scheme: MEGA_SCHEME.to_string(),
        host: MEGA_HOST.to_string(),
        port: None,
        path: (!login.is_empty()).then(|| format!("u{}", hex::encode(login.as_bytes()))),
        username: (!login.is_empty()).then_some(login),
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

/// The result of [`MegaConnections::login`].
#[derive(Debug, Clone, PartialEq)]
pub enum LoginOutcome {
    /// Sign-in succeeded. The credentials for saving ([`Credential::MegaSession`]).
    LoggedIn(Credential),
    /// 2FA is enabled and a one-time code is needed.
    MfaRequired,
}

/// Turns a signed-in session into credentials for saving. The master key goes in only in the form
/// `ECB(session key, master key)` ([`MegaSession::to_blob`]).
fn session_credential(login: &str, session: &MegaSession) -> Credential {
    Credential::MegaSession {
        username: normalize_login(login),
        session: b64_encode(&session.to_blob()),
    }
}

/// The shared holder of MEGA connections.
pub struct MegaConnections {
    /// Persistence of profiles (JSON) / credentials (DPAPI).
    repository: MegaConnectionRepository,
    /// Cache from endpoint (`credential_key`) → the [`MegaFileSystem`] already created.
    cache: RwLock<HashMap<String, Arc<MegaFileSystem>>>,
    /// The API endpoint ([`MEGA_API_BASE`] in production; the mockito URL in tests).
    api_base: String,
    /// The thread that closes the session, started by the latest `forget` (so that tests can wait
    /// for it to finish).
    #[cfg(test)]
    last_close: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for MegaConnections {
    fn default() -> Self {
        Self::new()
    }
}

impl MegaConnections {
    /// Builds the holder with the repository at the default paths.
    pub fn new() -> Self {
        Self {
            repository: MegaConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
            api_base: MEGA_API_BASE.to_string(),
            #[cfg(test)]
            last_close: std::sync::Mutex::new(None),
        }
    }

    /// For tests: returns the holder at the default paths as an `Arc` (as a dummy for wiring tests).
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// For tests: builds it by injecting a repository at temporary paths and the API endpoint (so
    /// that real data and the real server are not touched).
    #[cfg(test)]
    pub(super) fn with_repository(repository: MegaConnectionRepository, api_base: String) -> Self {
        Self {
            repository,
            cache: RwLock::new(HashMap::new()),
            api_base,
            last_close: std::sync::Mutex::new(None),
        }
    }

    fn new_client(&self) -> Result<MegaClient, AppError> {
        MegaClient::new(self.api_base.clone())
    }

    /// Signs in with the sign-in name and password (and an optional one-time code), and obtains the
    /// credentials for saving.
    ///
    /// When 2FA is enabled and there is no code it returns [`LoginOutcome::MfaRequired`] (the caller
    /// shows the code field and calls again). A rejection of the credentials or the code is
    /// [`AppError::AuthenticationError`].
    pub fn login(
        &self,
        email: &str,
        password: &str,
        mfa: Option<&str>,
    ) -> Result<LoginOutcome, AppError> {
        // It is called synchronously from the connection dialog (the UI thread), so send it with a
        // policy that tightens the upper limit of waiting.
        let client = self
            .new_client()?
            .with_retry_policy(RetryPolicy::interactive());
        match block_on_async(client.login(email, password, mfa, None))?? {
            ClientLoginOutcome::LoggedIn(session) => {
                Ok(LoginOutcome::LoggedIn(session_credential(email, &session)))
            }
            ClientLoginOutcome::MfaRequired => Ok(LoginOutcome::MfaRequired),
            ClientLoginOutcome::Rejected => Err(AppError::AuthenticationError(
                "MEGA rejected the email address, the password, or the two-factor code"
                    .to_string()
                    .into(),
            )),
        }
    }

    /// Builds a [`MegaFileSystem`] from the saved session.
    ///
    /// If `validate` is true it **resumes and checks here** (one round trip of `us`; if expired,
    /// [`AppError::Unauthorized`]). If false it holds the session without resuming and lets the first
    /// operation resume it ("Resolution does not communicate" in the module doc). Credentials other
    /// than `MegaSession` are treated as unset.
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
        validate: bool,
    ) -> Result<Arc<MegaFileSystem>, AppError> {
        let Some(Credential::MegaSession { username, session }) = credential else {
            return Err(AppError::ConnectionNotRegistered(profile.endpoint_url()));
        };
        let blob = b64_decode(session)?;
        let login = profile.username.clone().unwrap_or_else(|| username.clone());
        if !validate {
            let client = self.new_client()?;
            return Ok(Arc::new(MegaFileSystem::with_pending_session(
                Arc::new(client),
                login,
                blob,
            )));
        }
        // The check is done with a throwaway client whose upper limit of waiting is tightened, and
        // the session is handed to a client with the **default policy** for the FS (so that the
        // interactive policy does not remain through to the worker's transfers).
        let probe = self
            .new_client()?
            .with_retry_policy(RetryPolicy::interactive());
        let session = block_on_async(probe.resume_session(&blob, None))??;
        let client = self.new_client()?;
        client.set_session(session);
        Ok(Arc::new(MegaFileSystem::new(Arc::new(client), login)))
    }

    /// Called after a connection is established: persists the profile (plus, optionally, the
    /// session), creates and caches the [`MegaFileSystem`], and returns it.
    ///
    /// `profile` is one built with [`endpoint_profile`]. `credential` must be a
    /// [`Credential::MegaSession`] (the password is not passed here). **It resumes the session and
    /// checks it before persisting**, so with an expired or corrupt session nothing is saved or
    /// cached. If `save` is false it **deletes the previously saved session file** ("do not save" is
    /// a declaration of state, and if it were left, the old session could automatically reconnect
    /// even after the check is unchecked in an edit).
    ///
    /// If an FS for the same sign-in name is already in the cache and has not expired, **it is returned
    /// and not replaced** (#2885). Other connection holders avoid replacing only when the
    /// registration content ([`Registration`]) is the same, but MEGA gets a different session on
    /// every sign-in, so comparing down to the credentials would replace it even when the
    /// connection management "Edit" is closed without changing anything, and a running job holding
    /// the old instance would get `FileSystemRetired` on the next file. The sign-in name is in the
    /// key, so the only thing that can change under the same key is the session. **The newly
    /// verified session is inserted** into the instance that is kept ([`MegaFileSystem::adopt_session`])
    /// — even when the old session has not been resumed yet, or is dead without the server side
    /// having noticed it expired, one new sign-in fixes it, and the saved session and the session in
    /// use match. Only an FS known to be expired ([`MegaFileSystem::is_session_expired`]) is replaced
    /// and invalidated. The old session is not closed on the server side (the same as when it was
    /// replaced).
    ///
    /// [`Registration`]: crate::infrastructure::connection_filesystem::Registration
    pub fn register(
        &self,
        profile: &ConnectionProfile,
        credential: Credential,
        save: bool,
    ) -> Result<Arc<MegaFileSystem>, AppError> {
        // Build the FS first and check the kind and validity, and persist nothing if invalid. This
        // is right after the connection dialog (the user is waiting for the sign-in), so here it
        // resumes and checks.
        let fs = self.build_fs(profile, Some(&credential), true)?;
        let mut profile = profile.clone();
        profile.credential_kind = Some(credential.kind());
        self.repository.upsert_profile(&profile)?;
        if save {
            self.repository.save_credential(&profile, &credential)?;
        } else {
            self.repository.delete_credential(&profile)?;
        }
        let key = profile.credential_key();
        // The check and the insertion are done inside one lock (so as not to silently retire an FS
        // that `resolve` inserted in between).
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&key)
            && !cached.is_session_expired()
            && let Some(session) = fs.client().session()
        {
            cached.adopt_session(session);
            return Ok(cached.clone());
        }
        let replaced = cache.insert(key, fs.clone());
        drop(cache);
        if let Some(old) = replaced {
            // Invalidate the old instance that was replaced (already expired).
            old.retire();
        }
        Ok(fs)
    }

    /// Returns the list of saved connection profiles.
    pub fn list(&self) -> Vec<ConnectionProfile> {
        self.repository.load_all()
    }

    fn cached(&self, key: &str) -> Option<Arc<MegaFileSystem>> {
        self.cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    /// Resolves the [`MegaFileSystem`] of a sign-in name.
    ///
    /// On a cache hit it returns that. If not cached, it builds, from the saved profile / session, an
    /// FS that holds the session **without resuming it** (no communication; resuming happens on the
    /// first operation). If the profile is not saved, or there is no session (the choice not to
    /// save, a decryption failure, anything other than `MegaSession`), it is
    /// [`AppError::ConnectionNotRegistered`].
    ///
    /// If the cached FS was **found to be expired on its first operation**
    /// ([`MegaFileSystem::is_session_expired`]), it is removed from the cache, invalidated, and
    /// [`AppError::Unauthorized`] is returned (no communication). The address bar reads this as "not
    /// connected" and guides the user to the connection dialog. The credentials are not deleted (see
    /// the module doc).
    ///
    /// When `login` is empty, if there is **exactly one** registered connection it is used. When
    /// there are several, it does not silently pick the first and treats the case as ambiguous.
    pub fn resolve(&self, login: &str) -> Result<Arc<MegaFileSystem>, AppError> {
        let login = normalize_login(login);
        if !login.is_empty() {
            let key = endpoint_profile(&login).credential_key();
            if let Some(fs) = self.cached(&key) {
                return self.unless_expired(&key, fs);
            }
        }

        let profile = select_profile(self.repository.load_all(), &login)?;

        // Even when an empty `login` was narrowed to one entry, look at the cache for that profile.
        let key = profile.credential_key();
        if let Some(fs) = self.cached(&key) {
            return self.unless_expired(&key, fs);
        }

        let Some(credential) = self.repository.load_credential(&profile) else {
            return Err(AppError::ConnectionNotRegistered(profile.endpoint_url()));
        };

        let fs = self.build_fs(&profile, Some(&credential), false)?;
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        // If another thread registered first while this one was building, take that one (do not hold
        // two).
        if let Some(existing) = cache.get(&key) {
            return Ok(existing.clone());
        }
        cache.insert(key, fs.clone());
        Ok(fs)
    }

    /// If the cached FS is known to be expired, removes and invalidates it and returns
    /// `Unauthorized`.
    fn unless_expired(
        &self,
        key: &str,
        fs: Arc<MegaFileSystem>,
    ) -> Result<Arc<MegaFileSystem>, AppError> {
        if !fs.is_session_expired() {
            return Ok(fs);
        }
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if cache
            .get(key)
            .is_some_and(|cached| Arc::ptr_eq(cached, &fs))
        {
            cache.remove(key);
        }
        fs.retire();
        Err(AppError::Unauthorized)
    }

    /// Closes the session on the server side (`sml`). **Best effort**: a failure is logged and
    /// ignored.
    ///
    /// The communication is **done on a background thread and not awaited** (the caller is the UI
    /// thread). The material for closing (the FS's client if connected, the saved session if not) is
    /// taken out synchronously here — the caller deletes the credentials right after this, so
    /// reading inside the thread would be too late. If nothing is saved or it is broken, there is
    /// nothing to close and it does nothing. The return value is for tests to wait for completion.
    fn close_server_session(
        &self,
        profile: &ConnectionProfile,
        mounted: Option<&MegaFileSystem>,
    ) -> Option<std::thread::JoinHandle<()>> {
        let stored = || match self.repository.load_credential(profile) {
            Some(Credential::MegaSession { session, .. }) => b64_decode(&session).ok(),
            _ => None,
        };
        // If connected and the session has been resumed, close with that client. If not resumed or
        // not connected, resume the saved session and then close it.
        let (client, blob) = match mounted {
            Some(fs) if fs.client().session().is_some() => (fs.client().clone(), None),
            Some(fs) => (fs.client().clone(), Some(stored()?)),
            None => (Arc::new(self.new_client().ok()?), Some(stored()?)),
        };
        let spawned = std::thread::Builder::new()
            .name("mega-close-session".to_string())
            .spawn(move || {
                if let Some(blob) = blob
                    && let Err(e) =
                        block_on_async(client.resume_session(&blob, None)).and_then(|r| r)
                {
                    log::debug!("MEGA: the stored session could not be resumed to close it: {e}");
                    return;
                }
                if let Err(e) = block_on_async(client.logout(None)).and_then(|r| r) {
                    log::warn!("MEGA: failed to close the session on the server (ignored): {e}");
                }
            });
        match spawned {
            Ok(handle) => Some(handle),
            Err(e) => {
                log::warn!("MEGA: could not start closing the session (ignored): {e}");
                None
            }
        }
    }
}

/// Narrows the saved profiles matching `login` (all of them if empty) to one. Zero is not
/// registered, and several is ambiguous (the first is not silently picked).
fn select_profile(
    profiles: Vec<ConnectionProfile>,
    login: &str,
) -> Result<ConnectionProfile, AppError> {
    let mut matches: Vec<ConnectionProfile> = profiles
        .into_iter()
        .filter(|p| {
            p.scheme == MEGA_SCHEME
                && p.host == MEGA_HOST
                && (login.is_empty() || p.username.as_deref() == Some(login))
        })
        .collect();
    let endpoint = format!("{MEGA_SCHEME}://{MEGA_HOST}");
    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => Err(AppError::ConnectionNotRegistered(endpoint)),
        count => Err(AppError::ConnectionAmbiguous { endpoint, count }),
    }
}

impl ConnectionRegistry for MegaConnections {
    fn list(&self) -> Vec<ConnectionProfile> {
        MegaConnections::list(self)
    }

    fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
        self.cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&profile.credential_key())
    }

    /// Removes it from the cache and **invalidates the instance removed** (#1593).
    ///
    /// The client holds the session, so merely removing it from the cache would let the `Arc`s
    /// already handed out (tabs, running jobs) keep communicating. [`FileSystem::retire`] closes that
    /// off as well. The saved session is kept, and the server-side session is not closed either (it
    /// can reconnect on the next navigation).
    ///
    fn disconnect(&self, profile: &ConnectionProfile) {
        let removed = self
            .cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&profile.credential_key());
        if let Some(fs) = removed {
            fs.retire();
        }
    }

    /// Closes the server-side session (best effort), removes it from the cache and invalidates it,
    /// and deletes the credentials → the profile, in that order. If deleting the credentials fails
    /// it aborts leaving the profile in place (to avoid the row disappearing while an orphaned
    /// session remains).
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let removed = self
            .cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&profile.credential_key());
        // Take out the material for closing before deleting (the communication is in the
        // background and not awaited).
        let closing = self.close_server_session(profile, removed.as_deref());
        #[cfg(test)]
        {
            *self.last_close.lock().unwrap_or_else(|e| e.into_inner()) = closing;
        }
        #[cfg(not(test))]
        drop(closing);
        if let Some(fs) = removed {
            fs.retire();
        }
        self.repository.delete_credential(profile)?;
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
#[path = "connections_tests.rs"]
mod tests;
