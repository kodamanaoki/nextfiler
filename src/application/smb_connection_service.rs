use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::infrastructure::smb_connection_repository::SmbConnectionRepository;
use crate::infrastructure::smb_filesystem::SmbConnectionManager;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// The scheme name of SMB.
const SMB_SCHEME: &str = "smb";

/// The result of the SMB connection dialog. The dialog in the presentation layer collects the input
/// and builds this type, and passes it to `SmbConnectionService` (the definition is placed here
/// because the application layer does not depend on presentation).
///
/// For SMB, `credential` is always [`Credential::UsernamePassword`] (`None` without credentials. It
/// connects not anonymously but with the default credentials of the logon session).
pub struct SmbConnectResult {
    pub server: String,
    pub share: String,
    pub credential: Option<Credential>,
    pub save_credentials: bool,
}

/// Whether an SMB connection failure is of the authentication kind that "can be fixed by entering
/// the credentials again".
///
/// `SmbAuthError` (logon failure) and access denied (Win32 5) fall under it. 67 (network name not
/// found) is not included — for a new connection it is "a wrong share name", but for "Reconnect" of
/// a saved connection it means the share has disappeared, and entering the credentials again does
/// not fix it.
pub fn is_smb_auth_failure(e: &AppError) -> bool {
    matches!(
        e,
        AppError::SmbAuthError { .. }
            | AppError::SmbConnectionError {
                win32_code: Some(5),
                ..
            }
    )
}

/// Whether a failure is one that, when the automatic connection of a UNC (address bar / destination
/// dialog) fails, is routed not to a notification but to the connection dialog. This also decides
/// whether to reopen the dialog after a failure of the input sent from the connection dialog
/// (`SmbConnectInitial::retry_after`. Including the re-entry after "New Connection" and "Reconnect"
/// in the list, #2503). Whether it is widened or narrowed, both the automatic connection and the
/// reopening change.
///
/// It is [`is_smb_auth_failure`] plus unknown share name (67), `ERROR_NOT_AUTHENTICATED` (1244),
/// and `ERROR_GEN_FAILURE` (31). 1244 is the value the development machine's NAS returned without
/// credentials for a share that does not exist (#2491. Whether it is returned under other
/// conditions is unmeasured). 31 is the value returned, for about a minute after that 1244, to an
/// attempt without credentials to the same server name, without going to the server (31 even with a
/// different share name. An attempt with credentials reached the server, #2497). 31 is a generic
/// failure and can be returned for other causes too, but here only automatic connections to new
/// destinations and input sent from the dialog are covered, so it is routed to the dialog. However,
/// during the period of 31, only entering credentials fixes it, and "Connect" without credentials
/// becomes 31 again. Both are new destinations, so the dialog can fix both the share name and the
/// credentials. It is not added to the branch of "Reconnect" ([`is_smb_auth_failure`]) — for a
/// saved destination, in terms of the observed meaning (disappearance of the share / the remains of
/// the immediately preceding failure), entering the credentials again does not fix it.
pub fn needs_connect_dialog(e: &AppError) -> bool {
    is_smb_auth_failure(e)
        || matches!(
            e,
            AppError::SmbConnectionError {
                win32_code: Some(31 | 67 | 1244),
                ..
            }
        )
}

/// Whether the failure is that the saved credentials themselves were rejected (the automatic
/// connection proceeds to no credentials, and from then on is the reason for not sending the saved
/// ones to that destination).
///
/// It is [`is_smb_auth_failure`] plus failures rejected by the state of the account: account
/// restriction (1327), password expired (1330), account disabled (1331), account expired (1793),
/// and lockout (1909). `map_wnet_error` does not map these to `SmbAuthError` and returns them as
/// `SmbConnectionError`. [`is_smb_auth_failure`] itself is not widened — it is the branch of the
/// "Reconnect" button and (through [`needs_connect_dialog`]) also enters the classification of the
/// automatic connection and the reopening of the connection dialog. Expiry and lockout are not
/// fixed by entering the password again.
fn is_saved_credential_rejected(e: &AppError) -> bool {
    is_smb_auth_failure(e)
        || matches!(
            e,
            AppError::SmbConnectionError {
                win32_code: Some(1327 | 1330 | 1331 | 1793 | 1909),
                ..
            }
        )
}

/// Whether a connection with different credentials to the same server already exists
/// (`ERROR_SESSION_CREDENTIAL_CONFLICT`, 1219). It is not evidence that the saved ones are wrong,
/// so it is kept separate from [`is_saved_credential_rejected`].
fn is_session_credential_conflict(e: &AppError) -> bool {
    matches!(
        e,
        AppError::SmbConnectionError {
            win32_code: Some(1219),
            ..
        }
    )
}

/// The destination ([`endpoint_key`]) whose saved credentials were rejected in an automatic
/// connection. A record within the process only.
///
/// If the rejected saved ones were resent every time a UNC is opened, attempts with a wrong
/// password would pile up and could trigger a domain lockout (a configuration where the saved
/// username is the same as the logon user is common). It is removed when the user enters them again
/// in the connection dialog ([`SmbConnectionService::add`]) or "Reconnect" succeeds.
fn rejected_saved() -> &'static Mutex<HashSet<String>> {
    static REJECTED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    REJECTED.get_or_init(Default::default)
}

/// The key of [`rejected_saved`]. Server names and share names are case-insensitive.
fn endpoint_key(server: &str, share: &str) -> String {
    format!(r"{}\{}", server.to_lowercase(), share.to_lowercase())
}

fn forget_rejected_saved(server: &str, share: &str) {
    if let Ok(mut set) = rejected_saved().lock() {
        set.remove(&endpoint_key(server, share));
    }
}

/// Builds an SMB connection profile (for key derivation) from `server` / `share`.
fn smb_endpoint_profile(server: &str, share: &str) -> ConnectionProfile {
    ConnectionProfile {
        scheme: SMB_SCHEME.to_string(),
        host: server.to_string(),
        port: None,
        path: Some(share.to_string()),
        username: None,
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

/// Whether the profile points to the specified `server` / `share`.
fn matches_endpoint(profile: &ConnectionProfile, server: &str, share: &str) -> bool {
    profile.host == server && profile.path.as_deref() == Some(share)
}

/// The case-insensitive version of [`matches_endpoint`] (SMB server names and share names are
/// case-insensitive).
fn matches_endpoint_ignore_case(profile: &ConnectionProfile, server: &str, share: &str) -> bool {
    profile.host.to_lowercase() == server.to_lowercase()
        && profile
            .path
            .as_deref()
            .is_some_and(|p| p.to_lowercase() == share.to_lowercase())
}

/// Builds the connection profile to persist from a connection result.
fn build_profile(result: &SmbConnectResult) -> ConnectionProfile {
    let (username, domain) = match &result.credential {
        Some(Credential::UsernamePassword {
            username, domain, ..
        }) => (Some(username.clone()), domain.clone()),
        _ => (None, None),
    };
    ConnectionProfile {
        scheme: SMB_SCHEME.to_string(),
        host: result.server.clone(),
        port: None,
        path: Some(result.share.clone()),
        username,
        domain,
        display_name: None,
        credential_kind: result.credential.as_ref().map(|c| c.kind()),
    }
}

// -- Traits for dependency injection ------------------------------------------------

pub(crate) trait SmbStore {
    fn load_all(&self) -> Vec<ConnectionProfile>;
    fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError>;
    fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError>;
    fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential>;
    fn delete_credential(&self, profile: &ConnectionProfile) -> Result<(), AppError>;
}

pub(crate) trait SmbDriver {
    fn connect(
        &self,
        server: &str,
        share: &str,
        credential: Option<&Credential>,
    ) -> Result<(), AppError>;
    fn disconnect(&self, server: &str, share: &str) -> Result<(), AppError>;
}

// -- Production implementation ----------------------------------------------------------

#[derive(Default)]
struct RealSmbStore {
    repo: SmbConnectionRepository,
}

impl SmbStore for RealSmbStore {
    fn load_all(&self) -> Vec<ConnectionProfile> {
        self.repo.load_all()
    }
    fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
        self.repo.save_all(profiles)
    }
    fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        self.repo.save_credential(profile, credential)
    }
    fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
        self.repo.load_credential(profile)
    }
    fn delete_credential(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        self.repo.delete_credential(profile)
    }
}

struct RealSmbDriver;

impl SmbDriver for RealSmbDriver {
    fn connect(
        &self,
        server: &str,
        share: &str,
        credential: Option<&Credential>,
    ) -> Result<(), AppError> {
        SmbConnectionManager::connect(server, share, credential)
    }
    fn disconnect(&self, server: &str, share: &str) -> Result<(), AppError> {
        SmbConnectionManager::disconnect(server, share)
    }
}

// -- Use cases ------------------------------------------------------------

/// A use case for managing connected SMB shares.
pub struct SmbConnectionService;

impl SmbConnectionService {
    /// Persists the settings after a successful connection. Credentials are also saved with DPAPI
    /// only when `save_credentials` is true. When they are not saved ("Save credentials" unchecked,
    /// or no credentials), the old saved credentials of the same destination are deleted.
    pub fn add(result: &SmbConnectResult) -> Result<(), AppError> {
        forget_rejected_saved(&result.server, &result.share);
        Self::add_impl(&RealSmbStore::default(), result)
    }

    /// Records the success of an automatic connection without credentials (`ensure_smb_connected`
    /// when a UNC is opened).
    ///
    /// Unlike [`add`](Self::add), **it does nothing if a profile for the same destination already
    /// exists**. The user only opened a UNC and declared nothing about credentials, so the existing
    /// username and saved credentials must not be overwritten or deleted (if a connect without
    /// credentials passes through a connection or logon credentials left on the OS side, the saved
    /// password disappears and the next "Reconnect" fails, #2480).
    pub fn remember_auto_connected(server: &str, share: &str) -> Result<(), AppError> {
        Self::remember_auto_connected_impl(&RealSmbStore::default(), server, share)
    }

    /// Automatic connection when a UNC is opened (`ensure_smb_connected` of the address bar /
    /// destination dialog, #2478).
    ///
    /// If there are saved (DPAPI) credentials, it connects with them first. On a failure where the
    /// saved ones were rejected ([`is_saved_credential_rejected`]) and on
    /// `ERROR_SESSION_CREDENTIAL_CONFLICT (1219)`, it proceeds to a connection without credentials
    /// — `WNetAddConnection2W` without credentials can succeed through the logged-on credentials or
    /// an existing connection to the same server left on the OS, and trying the saved ones first
    /// must not make a share that used to open unopenable. Other failures (a wrong share name,
    /// unreachable, etc.) are not fixed by changing credentials, so they are returned without
    /// trying a second time (so the wait of the UI thread is not doubled).
    ///
    /// The rejected saved ones are never sent to that destination again in this process
    /// ([`rejected_saved`]).
    ///
    /// On success it records with [`remember_auto_connected`](Self::remember_auto_connected) (it
    /// does nothing if a profile already exists).
    pub fn auto_connect(server: &str, share: &str) -> Result<(), AppError> {
        Self::auto_connect_impl(
            &RealSmbStore::default(),
            &RealSmbDriver,
            rejected_saved(),
            server,
            share,
        )
    }

    /// Whether the destination has saved credentials (the initial value of "Save credentials" in
    /// the re-entry dialog).
    pub fn has_saved_credential(server: &str, share: &str) -> bool {
        Self::has_saved_credential_impl(&RealSmbStore::default(), server, share)
    }

    /// Disconnects and deletes the settings and credentials.
    pub fn remove(server: &str, share: &str) -> Result<(), AppError> {
        Self::remove_impl(&RealSmbStore::default(), &RealSmbDriver, server, share)
    }

    /// Tries to reconnect using the saved credentials. If no credentials are saved, it tries to
    /// connect with username + an empty password (not using a password) if the profile has a
    /// username, and otherwise without passing credentials (with the default credentials of the
    /// logon session).
    pub fn reconnect(server: &str, share: &str) -> Result<(), AppError> {
        let result = Self::reconnect_impl(&RealSmbStore::default(), &RealSmbDriver, server, share);
        if result.is_ok() {
            // If it passed with the saved ones, the record of being rejected in an automatic
            // connection is old (e.g. after re-entering elsewhere).
            forget_rejected_saved(server, share);
        }
        result
    }

    /// Returns the list of saved connection profiles.
    pub fn list() -> Vec<ConnectionProfile> {
        SmbConnectionRepository::new().load_all()
    }

    /// Returns whether the connection to the specified share is established.
    pub fn is_connected(server: &str, share: &str) -> bool {
        SmbConnectionManager::is_connected(server, share)
    }

    // -- Internal implementation (testable) ----------------------------------------------

    pub(crate) fn add_impl(
        store: &dyn SmbStore,
        result: &SmbConnectResult,
    ) -> Result<(), AppError> {
        let new_profile = build_profile(result);

        let mut profiles = store.load_all();
        // Overwrite a duplicate entry for the same destination
        profiles.retain(|p| !p.same_endpoint(&new_profile));
        profiles.push(new_profile.clone());
        store.save_all(&profiles)?;

        if result.save_credentials
            && let Some(cred) = &result.credential
        {
            store.save_credential(&new_profile, cred)?;
        } else {
            // "Do not save" is a declaration of state. If the old credentials were left, the next
            // "Reconnect" would prefer the saved ones and fail again (the same convention as SFTP /
            // FTP, #2480). The credentials key is the destination only (it does not include the
            // username), so new_profile can delete it.
            store.delete_credential(&new_profile)?;
        }

        Ok(())
    }

    pub(crate) fn remember_auto_connected_impl(
        store: &dyn SmbStore,
        server: &str,
        share: &str,
    ) -> Result<(), AppError> {
        // Server names and share names are case-insensitive (`\\srv\docs` and `\\SRV\DOCS` are the
        // same share, and the credentials .dat also points to the same file under Windows file name
        // comparison). Comparing with an exact match would let an input differing in case slip past
        // the guard.
        let mut profiles = store.load_all();
        if profiles
            .iter()
            .any(|p| matches_endpoint_ignore_case(p, server, share))
        {
            return Ok(());
        }
        // Do not go through `add_impl` — that is the route that deletes credentials as a
        // declaration of "do not save", and not a road an automatic connection that declared
        // nothing may take. Only add the profile.
        profiles.push(build_profile(&SmbConnectResult {
            server: server.to_string(),
            share: share.to_string(),
            credential: None,
            save_credentials: false,
        }));
        store.save_all(&profiles)
    }

    pub(crate) fn has_saved_credential_impl(
        store: &dyn SmbStore,
        server: &str,
        share: &str,
    ) -> bool {
        Self::saved_credential_impl(store, server, share).is_some()
    }

    pub(crate) fn remove_impl(
        store: &dyn SmbStore,
        driver: &dyn SmbDriver,
        server: &str,
        share: &str,
    ) -> Result<(), AppError> {
        // Disconnect (delete the settings even if it fails)
        if let Err(e) = driver.disconnect(server, share) {
            log::warn!("SMB disconnect failed for \\\\{}\\{}: {}", server, share, e);
        }

        let mut profiles = store.load_all();
        // Keep the existing profile to derive the credentials key to delete (a minimal profile if
        // none)
        let target = profiles
            .iter()
            .find(|p| matches_endpoint(p, server, share))
            .cloned()
            .unwrap_or_else(|| smb_endpoint_profile(server, share));
        profiles.retain(|p| !matches_endpoint(p, server, share));
        store.save_all(&profiles)?;
        store.delete_credential(&target)?;

        Ok(())
    }

    pub(crate) fn reconnect_impl(
        store: &dyn SmbStore,
        driver: &dyn SmbDriver,
        server: &str,
        share: &str,
    ) -> Result<(), AppError> {
        // Prefer the saved credentials. If none, try to connect with username + an empty password
        // (following the old implementation: connect with the username even if the password is not
        // saved). The latter is a substitute for "Reconnect" only, and the automatic connection
        // (`auto_connect_impl`) does not use it — that one prefers connecting with the logged-on
        // credentials.
        let credential = Self::saved_credential_impl(store, server, share).or_else(|| {
            store
                .load_all()
                .into_iter()
                .find(|p| matches_endpoint_ignore_case(p, server, share))
                .and_then(|p| {
                    p.username.map(|username| Credential::UsernamePassword {
                        username,
                        domain: p.domain,
                        password: String::new(),
                    })
                })
        });

        driver.connect(server, share, credential.as_ref())
    }

    /// The saved (DPAPI) credentials of the destination. The only resolution port shared by
    /// "Reconnect" and the automatic connection of UNC (#2478).
    ///
    /// **Look up the profile, then read.** The .dat file is decided by the key (the destination
    /// only), but a legacy .dat (holding only the password) builds the credentials from the
    /// username / domain of the profile it is given and **writes back** in the new format
    /// (`SmbConnectionRepository::load_credential`). Reading with a minimal profile of only the
    /// destination migrates permanently with the username left empty. The profile is looked up
    /// case-insensitively by server name and share name (the input of the address bar does not
    /// necessarily match the case at save time), and a minimal profile is used for reading only
    /// when none exists.
    pub(crate) fn saved_credential_impl(
        store: &dyn SmbStore,
        server: &str,
        share: &str,
    ) -> Option<Credential> {
        let profile = store
            .load_all()
            .into_iter()
            .find(|p| matches_endpoint_ignore_case(p, server, share))
            .unwrap_or_else(|| smb_endpoint_profile(server, share));
        store.load_credential(&profile)
    }

    pub(crate) fn auto_connect_impl(
        store: &dyn SmbStore,
        driver: &dyn SmbDriver,
        rejected: &Mutex<HashSet<String>>,
        server: &str,
        share: &str,
    ) -> Result<(), AppError> {
        let key = endpoint_key(server, share);
        let skip_saved = rejected.lock().is_ok_and(|set| set.contains(&key));
        let saved = if skip_saved {
            None
        } else {
            Self::saved_credential_impl(store, server, share)
        };
        if let Some(credential) = saved {
            log::info!(
                "SMB auto-connect attempt (saved credentials): \\\\{}\\{}",
                server,
                share
            );
            match driver.connect(server, share, Some(&credential)) {
                Ok(()) => {
                    Self::remember_after_auto_connect(store, server, share);
                    return Ok(());
                }
                Err(e)
                    if is_saved_credential_rejected(&e) || is_session_credential_conflict(&e) =>
                {
                    if is_saved_credential_rejected(&e)
                        && let Ok(mut set) = rejected.lock()
                    {
                        set.insert(key);
                    }
                    log::info!(
                        "SMB auto-connect with saved credentials failed, retrying with default credentials: \\\\{}\\{}: {}",
                        server,
                        share,
                        e
                    );
                }
                Err(e) => return Err(e),
            }
        }

        log::info!(
            "SMB auto-connect attempt (default credentials): \\\\{}\\{}",
            server,
            share
        );
        driver.connect(server, share, None)?;
        Self::remember_after_auto_connect(store, server, share);
        Ok(())
    }

    /// Records the success of an automatic connection. It only records rather than `add`, and does
    /// not touch the existing username and saved credentials (#2480). It is called also when it
    /// passed with the saved ones — if only the .dat remains and there is no profile, the
    /// connection list has no row and there is no entrance to delete the .dat with "Disconnect &
    /// Remove".
    fn remember_after_auto_connect(store: &dyn SmbStore, server: &str, share: &str) {
        if let Err(e) = Self::remember_auto_connected_impl(store, server, share) {
            log::error!("Failed to persist SMB connection: {}", e);
        }
    }
}

// -- Unit tests ------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    // -- Mock implementations ------------------------------------------------------------

    #[derive(Default)]
    struct MockSmbStore {
        profiles: RefCell<Vec<ConnectionProfile>>,
        credentials: RefCell<HashMap<String, Credential>>,
        /// A legacy .dat (password only). Like the production `load_credential`, it builds the
        /// credentials from the username / domain of the profile the reader passed and writes back
        /// in the new format.
        legacy_passwords: RefCell<HashMap<String, String>>,
    }

    /// The credentials key is folded to lowercase. The production .dat is looked up by Windows file
    /// name comparison (case-insensitive), so `smb_SRV_DOCS` and `smb_srv_docs` point to the same
    /// file. This imitates that (#2480).
    fn mock_key(profile: &ConnectionProfile) -> String {
        profile.credential_key().to_lowercase()
    }

    impl SmbStore for MockSmbStore {
        fn load_all(&self) -> Vec<ConnectionProfile> {
            self.profiles.borrow().clone()
        }
        fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
            *self.profiles.borrow_mut() = profiles.to_vec();
            Ok(())
        }
        fn save_credential(
            &self,
            profile: &ConnectionProfile,
            credential: &Credential,
        ) -> Result<(), AppError> {
            self.credentials
                .borrow_mut()
                .insert(mock_key(profile), credential.clone());
            Ok(())
        }
        fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
            if let Some(password) = self
                .legacy_passwords
                .borrow_mut()
                .remove(&mock_key(profile))
            {
                let migrated = Credential::UsernamePassword {
                    username: profile.username.clone().unwrap_or_default(),
                    domain: profile.domain.clone(),
                    password,
                };
                self.credentials
                    .borrow_mut()
                    .insert(mock_key(profile), migrated);
            }
            self.credentials.borrow().get(&mock_key(profile)).cloned()
        }
        fn delete_credential(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
            self.credentials.borrow_mut().remove(&mock_key(profile));
            Ok(())
        }
    }

    struct MockSmbDriver {
        connect_result: Option<String>,
        disconnect_result: Option<String>,
        connect_calls: RefCell<Vec<(String, String)>>,
        last_credential: RefCell<Option<(String, String)>>,
        /// The results returned from the front each time it is called. If empty, follow
        /// `connect_result`.
        script: RefCell<std::collections::VecDeque<Result<(), AppError>>>,
        /// The (username, password) of the credentials passed on each call. `None` for no
        /// credentials.
        credentials: RefCell<Vec<Option<(String, String)>>>,
    }

    impl MockSmbDriver {
        fn succeeds() -> Self {
            Self {
                connect_result: None,
                disconnect_result: None,
                connect_calls: RefCell::new(vec![]),
                last_credential: RefCell::new(None),
                script: RefCell::default(),
                credentials: RefCell::default(),
            }
        }

        fn connect_fails(msg: &str) -> Self {
            Self {
                connect_result: Some(msg.to_string()),
                disconnect_result: None,
                connect_calls: RefCell::new(vec![]),
                last_credential: RefCell::new(None),
                script: RefCell::default(),
                credentials: RefCell::default(),
            }
        }

        fn scripted(results: Vec<Result<(), AppError>>) -> Self {
            let driver = Self::succeeds();
            *driver.script.borrow_mut() = results.into();
            driver
        }

        fn disconnect_fails(msg: &str) -> Self {
            Self {
                connect_result: None,
                disconnect_result: Some(msg.to_string()),
                connect_calls: RefCell::new(vec![]),
                last_credential: RefCell::new(None),
                script: RefCell::default(),
                credentials: RefCell::default(),
            }
        }
    }

    impl SmbDriver for MockSmbDriver {
        fn connect(
            &self,
            server: &str,
            share: &str,
            credential: Option<&Credential>,
        ) -> Result<(), AppError> {
            self.connect_calls
                .borrow_mut()
                .push((server.to_string(), share.to_string()));
            *self.last_credential.borrow_mut() = credential.and_then(|c| match c {
                Credential::UsernamePassword {
                    username, password, ..
                } => Some((username.clone(), password.clone())),
                _ => None,
            });
            self.credentials
                .borrow_mut()
                .push(self.last_credential.borrow().clone());
            if let Some(result) = self.script.borrow_mut().pop_front() {
                return result;
            }
            match &self.connect_result {
                Some(e) => Err(AppError::SmbConnectionError {
                    message: e.to_string().into(),
                    win32_code: None,
                }),
                None => Ok(()),
            }
        }
        fn disconnect(&self, _server: &str, _share: &str) -> Result<(), AppError> {
            match &self.disconnect_result {
                Some(e) => Err(AppError::SmbConnectionError {
                    message: e.to_string().into(),
                    win32_code: None,
                }),
                None => Ok(()),
            }
        }
    }

    fn make_connect_result(server: &str, share: &str) -> SmbConnectResult {
        SmbConnectResult {
            server: server.to_string(),
            share: share.to_string(),
            credential: None,
            save_credentials: false,
        }
    }

    fn make_connect_result_with_creds(
        server: &str,
        share: &str,
        username: &str,
        password: &str,
    ) -> SmbConnectResult {
        SmbConnectResult {
            server: server.to_string(),
            share: share.to_string(),
            credential: Some(Credential::UsernamePassword {
                username: username.to_string(),
                domain: None,
                password: password.to_string(),
            }),
            save_credentials: true,
        }
    }

    fn saved_password(store: &MockSmbStore, server: &str, share: &str) -> Option<String> {
        let profile = smb_endpoint_profile(server, share);
        match store.load_credential(&profile) {
            Some(Credential::UsernamePassword { password, .. }) => Some(password),
            _ => None,
        }
    }

    // -- Test cases ------------------------------------------------------------

    /// add(): the case where adding and persisting a new connection succeeds
    #[test]
    fn add_new_connection_is_persisted() {
        let store = MockSmbStore::default();
        let result = make_connect_result("myserver", "docs");

        SmbConnectionService::add_impl(&store, &result).unwrap();

        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].host, "myserver");
        assert_eq!(profiles[0].path.as_deref(), Some("docs"));
        assert!(profiles[0].username.is_none());
    }

    /// add(): the case where an existing entry is overwritten when registered twice with the same
    /// host name
    #[test]
    fn add_duplicate_server_share_overwrites_existing() {
        let store = MockSmbStore::default();
        let first = make_connect_result_with_creds("srv", "data", "alice", "pass1");
        SmbConnectionService::add_impl(&store, &first).unwrap();

        let second = make_connect_result_with_creds("srv", "data", "bob", "pass2");
        SmbConnectionService::add_impl(&store, &second).unwrap();

        let profiles = store.load_all();
        assert_eq!(
            profiles.len(),
            1,
            "a duplicate entry should be overwritten into one"
        );
        assert_eq!(profiles[0].username.as_deref(), Some("bob"));
        assert_eq!(
            saved_password(&store, "srv", "data").as_deref(),
            Some("pass2")
        );
    }

    /// remove(): the case where, when trying to delete a nonexistent connection, no error occurs
    /// and the settings do not change
    #[test]
    fn remove_nonexistent_connection_is_noop() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::disconnect_fails("no connection");

        // Add one different entry beforehand
        SmbConnectionService::add_impl(&store, &make_connect_result("other", "share")).unwrap();

        // Deleting a nonexistent entry does not cause an error
        SmbConnectionService::remove_impl(&store, &driver, "ghost", "void").unwrap();

        // The existing entry is kept
        assert_eq!(store.load_all().len(), 1);
    }

    /// remove(): the case where credentials are also deleted
    #[test]
    fn remove_deletes_credential() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        assert!(saved_password(&store, "srv", "docs").is_some());

        SmbConnectionService::remove_impl(&store, &driver, "srv", "docs").unwrap();

        assert!(store.load_all().is_empty());
        assert!(saved_password(&store, "srv", "docs").is_none());
    }

    /// reconnect(): reconnection succeeds when the credentials are correct
    #[test]
    fn reconnect_with_saved_credentials_succeeds() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("fileserver", "projects", "user1", "secret"),
        )
        .unwrap();

        SmbConnectionService::reconnect_impl(&store, &driver, "fileserver", "projects").unwrap();

        let calls = driver.connect_calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0], ("fileserver".to_string(), "projects".to_string()));

        // Verify that the saved username / password were actually passed
        let cred = driver.last_credential.borrow();
        let (username, password) = cred.as_ref().expect("credential was not passed");
        assert_eq!(username, "user1");
        assert_eq!(password, "secret");
    }

    /// reconnect(): with a username and an unsaved password, it connects with an empty password
    /// (following the old implementation)
    #[test]
    fn reconnect_username_without_saved_password_uses_empty_password() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        // save_credentials=false (the password is not saved) but it has a username
        let mut result = make_connect_result_with_creds("srv", "share", "alice", "unsaved");
        result.save_credentials = false;
        SmbConnectionService::add_impl(&store, &result).unwrap();

        SmbConnectionService::reconnect_impl(&store, &driver, "srv", "share").unwrap();

        let cred = driver.last_credential.borrow();
        let (username, password) = cred.as_ref().expect("credential was not passed");
        assert_eq!(username, "alice");
        assert_eq!(password, "");
    }

    /// is_smb_auth_failure(): only logon failure and access denied are of the authentication kind.
    /// 67 is a vanished share, so it is not included
    #[test]
    fn is_smb_auth_failure_classifies_logon_and_access_denied() {
        let conn = |code: Option<u32>| AppError::SmbConnectionError {
            message: "m".into(),
            win32_code: code,
        };
        assert!(is_smb_auth_failure(&AppError::SmbAuthError {
            server: "s".into()
        }));
        assert!(is_smb_auth_failure(&conn(Some(5))));
        assert!(!is_smb_auth_failure(&conn(Some(67))));
        assert!(!is_smb_auth_failure(&conn(Some(1244))));
        assert!(!is_smb_auth_failure(&conn(Some(31))));
        assert!(!is_smb_auth_failure(&conn(Some(53))));
        assert!(!is_smb_auth_failure(&conn(None)));
        assert!(!is_smb_auth_failure(&AppError::SmbTimeout {
            server: "s".into()
        }));
    }

    /// needs_connect_dialog(): in addition to the authentication kind, a wrong share name (67 /
    /// 1244, #2491) and the remains of the immediately following failure (31, #2497) are also
    /// routed to the connection dialog
    #[test]
    fn needs_connect_dialog_includes_share_not_found_not_authenticated_and_gen_failure() {
        let conn = |code: Option<u32>| AppError::SmbConnectionError {
            message: "m".into(),
            win32_code: code,
        };
        assert!(needs_connect_dialog(&AppError::SmbAuthError {
            server: "s".into()
        }));
        for code in [5, 31, 67, 1244] {
            assert!(needs_connect_dialog(&conn(Some(code))), "{code}");
        }
        for code in [53, 64, 1219, 1231] {
            assert!(!needs_connect_dialog(&conn(Some(code))), "{code}");
        }
        assert!(!needs_connect_dialog(&conn(None)));
        assert!(!needs_connect_dialog(&AppError::SmbTimeout {
            server: "s".into()
        }));
    }

    /// add(): re-entry without saving deletes the old saved credentials
    #[test]
    fn add_without_save_deletes_stale_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "share", "alice", "old"),
        )
        .unwrap();
        assert_eq!(
            saved_password(&store, "srv", "share").as_deref(),
            Some("old")
        );

        let mut again = make_connect_result_with_creds("srv", "share", "alice", "new");
        again.save_credentials = false;
        SmbConnectionService::add_impl(&store, &again).unwrap();

        assert_eq!(saved_password(&store, "srv", "share"), None);
    }

    /// add(): a successful reconnection without credentials also deletes the old saved credentials
    #[test]
    fn add_without_credential_deletes_stale_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "share", "alice", "old"),
        )
        .unwrap();

        SmbConnectionService::add_impl(&store, &make_connect_result("srv", "share")).unwrap();

        assert_eq!(saved_password(&store, "srv", "share"), None);
    }

    /// remember_auto_connected(): if a profile exists, keep both the username and the saved
    /// credentials
    #[test]
    fn auto_connect_keeps_existing_profile_and_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "share", "alice", "saved"),
        )
        .unwrap();

        SmbConnectionService::remember_auto_connected_impl(&store, "srv", "share").unwrap();

        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].username.as_deref(), Some("alice"));
        assert_eq!(
            saved_password(&store, "srv", "share").as_deref(),
            Some("saved")
        );
    }

    /// remember_auto_connected(): even a UNC differing only in case (`\\SRV\SHARE`) is regarded as
    /// the existing destination, and neither deletes the saved credentials nor adds a row (PR#2484
    /// review P2)
    #[test]
    fn auto_connect_case_variant_keeps_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "share", "alice", "saved"),
        )
        .unwrap();

        SmbConnectionService::remember_auto_connected_impl(&store, "SRV", "SHARE").unwrap();

        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].username.as_deref(), Some("alice"));
        assert_eq!(
            saved_password(&store, "srv", "share").as_deref(),
            Some("saved")
        );
    }

    /// remember_auto_connected(): for an unregistered destination, add a profile without a username
    #[test]
    fn auto_connect_adds_profile_when_absent() {
        let store = MockSmbStore::default();

        SmbConnectionService::remember_auto_connected_impl(&store, "srv", "share").unwrap();

        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1);
        assert!(profiles[0].username.is_none());
    }

    /// has_saved_credential(): true if saved, false after re-entering with "Save credentials"
    /// unchecked
    #[test]
    fn has_saved_credential_reflects_store() {
        let store = MockSmbStore::default();
        assert!(!SmbConnectionService::has_saved_credential_impl(
            &store, "srv", "share"
        ));
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "share", "alice", "pw"),
        )
        .unwrap();
        assert!(SmbConnectionService::has_saved_credential_impl(
            &store, "srv", "share"
        ));
    }

    /// reconnect(): without a username, connect with no credential (the default credentials of the
    /// logon session)
    #[test]
    fn reconnect_without_username_passes_no_credential() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::add_impl(&store, &make_connect_result("srv", "public")).unwrap();

        SmbConnectionService::reconnect_impl(&store, &driver, "srv", "public").unwrap();

        assert!(driver.last_credential.borrow().is_none());
    }

    /// reconnect(): an error is returned when the connection fails
    #[test]
    fn reconnect_propagates_connect_error() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::connect_fails("unreachable");

        SmbConnectionService::add_impl(&store, &make_connect_result("badserver", "data")).unwrap();

        let result = SmbConnectionService::reconnect_impl(&store, &driver, "badserver", "data");

        assert!(
            result.is_err(),
            "an error should be returned when the connection fails"
        );
        // The settings do not change
        assert_eq!(store.load_all().len(), 1);
    }

    fn win32(code: u32) -> AppError {
        AppError::SmbConnectionError {
            message: "m".into(),
            win32_code: Some(code),
        }
    }

    fn pair(username: &str, password: &str) -> Option<(String, String)> {
        Some((username.to_string(), password.to_string()))
    }

    /// auto_connect(): if there are saved credentials, pass them on the first connection (#2478)
    #[test]
    fn auto_connect_uses_saved_credential_first() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![pair("alice", "secret")]);
    }

    /// auto_connect(): if the saved ones are rejected by authentication, retry without credentials
    /// (do not make a share that opens with the logged-on credentials unopenable because of stale
    /// saved ones)
    #[test]
    fn auto_connect_falls_back_to_no_credential_on_auth_failure() {
        for failure in [AppError::SmbAuthError { server: "s".into() }, win32(5)] {
            let store = MockSmbStore::default();
            SmbConnectionService::add_impl(
                &store,
                &make_connect_result_with_creds("srv", "docs", "alice", "stale"),
            )
            .unwrap();
            let driver = MockSmbDriver::scripted(vec![Err(failure), Ok(())]);

            SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
                .unwrap();

            assert_eq!(
                *driver.credentials.borrow(),
                vec![pair("alice", "stale"), None]
            );
            // An automatic connection that declared nothing does not touch the saved username and
            // credentials (#2480)
            assert_eq!(store.load_all()[0].username.as_deref(), Some("alice"));
            assert_eq!(
                saved_password(&store, "srv", "docs").as_deref(),
                Some("stale")
            );
        }
    }

    /// auto_connect(): if a connection with different credentials to the same server already exists
    /// (1219), proceed to no credentials
    #[test]
    fn auto_connect_falls_back_on_1219() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        let driver = MockSmbDriver::scripted(vec![Err(win32(1219)), Ok(())]);

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(
            *driver.credentials.borrow(),
            vec![pair("alice", "secret"), None]
        );
    }

    /// auto_connect(): a failure not fixed by credentials is returned without trying a second time
    /// (the wait of the UI thread is not doubled)
    #[test]
    fn auto_connect_returns_other_errors_without_retry() {
        for code in [31, 53, 67, 1231, 1244] {
            let store = MockSmbStore::default();
            SmbConnectionService::add_impl(
                &store,
                &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
            )
            .unwrap();
            let driver = MockSmbDriver::scripted(vec![Err(win32(code)), Ok(())]);

            let result = SmbConnectionService::auto_connect_impl(
                &store,
                &driver,
                &no_rejected(),
                "srv",
                "docs",
            );

            assert!(
                matches!(result, Err(AppError::SmbConnectionError { win32_code: Some(c), .. }) if c == code),
                "{code}: {result:?}"
            );
            assert_eq!(driver.credentials.borrow().len(), 1, "{code}");
        }
    }

    /// auto_connect(): if none are saved, try only once without credentials as before, and record
    /// the success
    #[test]
    fn auto_connect_without_saved_uses_no_credential_and_remembers() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![None]);
        let profiles = store.load_all();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].host, "srv");
    }

    /// auto_connect(): when only the username is saved and there is no password, try without
    /// credentials without using the "username + empty password" of "Reconnect"
    #[test]
    fn auto_connect_ignores_username_without_saved_password() {
        let store = MockSmbStore::default();
        let mut result = make_connect_result_with_creds("srv", "docs", "alice", "unsaved");
        result.save_credentials = false;
        SmbConnectionService::add_impl(&store, &result).unwrap();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![None]);
    }

    /// auto_connect(): look up the saved ones even if the case of the address bar input differs
    /// from that at save time
    #[test]
    fn auto_connect_matches_endpoint_ignoring_case() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "SRV", "DOCS")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![pair("alice", "secret")]);
        assert_eq!(store.load_all().len(), 1, "do not add a row");
    }

    /// auto_connect(): if it succeeds with the saved ones, the profile and credentials stay as they
    /// are
    #[test]
    fn auto_connect_saved_success_keeps_profile_and_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        let before = store.load_all();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(store.load_all(), before);
        assert_eq!(
            saved_password(&store, "srv", "docs").as_deref(),
            Some("secret")
        );
    }

    fn no_rejected() -> Mutex<HashSet<String>> {
        Mutex::default()
    }

    /// auto_connect(): even a failure rejected by the account state (expiry, lockout, etc.)
    /// proceeds to no credentials
    #[test]
    fn auto_connect_falls_back_on_account_state_failures() {
        for code in [1327, 1330, 1331, 1793, 1909] {
            let store = MockSmbStore::default();
            SmbConnectionService::add_impl(
                &store,
                &make_connect_result_with_creds("srv", "docs", "alice", "expired"),
            )
            .unwrap();
            let driver = MockSmbDriver::scripted(vec![Err(win32(code)), Ok(())]);

            SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
                .unwrap_or_else(|e| panic!("{code}: {e:?}"));

            assert_eq!(
                *driver.credentials.borrow(),
                vec![pair("alice", "expired"), None],
                "{code}"
            );
        }
    }

    /// auto_connect(): the rejected saved ones are never sent again in the same process (attempts
    /// with a wrong password do not pile up and trigger a domain lockout). Input differing in case
    /// is also regarded as the same destination
    #[test]
    fn auto_connect_does_not_resend_rejected_saved_credential() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "stale"),
        )
        .unwrap();
        let rejected = no_rejected();
        let first = MockSmbDriver::scripted(vec![
            Err(AppError::SmbAuthError { server: "s".into() }),
            Ok(()),
        ]);
        SmbConnectionService::auto_connect_impl(&store, &first, &rejected, "srv", "docs").unwrap();

        let second = MockSmbDriver::succeeds();
        SmbConnectionService::auto_connect_impl(&store, &second, &rejected, "SRV", "DOCS").unwrap();

        assert_eq!(*second.credentials.borrow(), vec![None]);
    }

    /// auto_connect(): 1219 is not evidence that the saved ones are wrong, so the saved ones are
    /// tried next time too
    #[test]
    fn auto_connect_1219_does_not_mark_saved_as_rejected() {
        let store = MockSmbStore::default();
        SmbConnectionService::add_impl(
            &store,
            &make_connect_result_with_creds("srv", "docs", "alice", "secret"),
        )
        .unwrap();
        let rejected = no_rejected();
        let first = MockSmbDriver::scripted(vec![Err(win32(1219)), Ok(())]);
        SmbConnectionService::auto_connect_impl(&store, &first, &rejected, "srv", "docs").unwrap();

        let second = MockSmbDriver::succeeds();
        SmbConnectionService::auto_connect_impl(&store, &second, &rejected, "srv", "docs").unwrap();

        assert_eq!(*second.credentials.borrow(), vec![pair("alice", "secret")]);
    }

    /// auto_connect(): a legacy .dat is read with the username of the profile (reading with a
    /// minimal profile of only the destination leaves the username empty when written back in the
    /// new format, and "Reconnect" no longer passes afterwards)
    #[test]
    fn auto_connect_reads_legacy_credential_with_profile_username() {
        let store = MockSmbStore::default();
        let mut result = make_connect_result_with_creds("srv", "docs", "alice", "unused");
        result.save_credentials = false;
        SmbConnectionService::add_impl(&store, &result).unwrap();
        let profile = store.load_all()[0].clone();
        store
            .legacy_passwords
            .borrow_mut()
            .insert(mock_key(&profile), "legacy".into());
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "SRV", "DOCS")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![pair("alice", "legacy")]);
    }

    /// auto_connect(): to a destination with only a .dat left and no profile, if it passes with the
    /// saved ones, add a row to the connection list (without a row there is no entrance to delete
    /// the .dat with "Disconnect & Remove")
    #[test]
    fn auto_connect_saved_success_remembers_missing_profile() {
        let store = MockSmbStore::default();
        store
            .save_credential(
                &smb_endpoint_profile("srv", "docs"),
                &Credential::UsernamePassword {
                    username: "alice".into(),
                    domain: None,
                    password: "secret".into(),
                },
            )
            .unwrap();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::auto_connect_impl(&store, &driver, &no_rejected(), "srv", "docs")
            .unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![pair("alice", "secret")]);
        assert_eq!(store.load_all().len(), 1);
    }

    /// reconnect(): the username substitute (password not saved) also looks up the destination
    /// case-insensitively
    #[test]
    fn reconnect_username_fallback_ignores_case() {
        let store = MockSmbStore::default();
        let mut result = make_connect_result_with_creds("srv", "share", "alice", "unsaved");
        result.save_credentials = false;
        SmbConnectionService::add_impl(&store, &result).unwrap();
        let driver = MockSmbDriver::succeeds();

        SmbConnectionService::reconnect_impl(&store, &driver, "SRV", "SHARE").unwrap();

        assert_eq!(*driver.credentials.borrow(), vec![pair("alice", "")]);
    }
}
