use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, RefreshError, TokenStorage};
use crate::domain::error::{AppError, ErrorDetail};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock, TryLockError};
use std::time::{Duration, Instant};

pub struct AuthService {
    provider: Arc<dyn AuthTokenProvider>,
    storage: Arc<dyn TokenStorage>,
    /// Authentication settings. To reflect the registration of Bring-your-own credentials (Google
    /// Drive) without a restart, they are made interiorly mutable so they can be swapped while
    /// running.
    config: RwLock<AuthConfig>,
    current_token: Mutex<Option<AuthToken>>,
    /// Told when an on-demand refresh fails and drops the session (#3151); see
    /// [`set_session_lost_listener`](Self::set_session_lost_listener).
    session_lost_listener: OnceLock<SessionLostListener>,
    /// Lets one token refresh run at a time — background, on-demand and forced alike (#3142
    /// review). Each one re-reads the token after taking the gate, so a refresh that waited
    /// behind another finds the new token and does not send the refresh token that the other one
    /// already used. For a single-use refresh token (Box) the second request would get
    /// `invalid_grant` and drop the session, and the token the first one brought back would then
    /// not be stored (`replace_if_current`). The background refresh does not wait: when the gate
    /// is taken it skips (the next tick, or the refresh holding the gate, covers it).
    ///
    /// Held across the network request; every request of the provider has a timeout
    /// (`oauth_token_provider::TOKEN_REQUEST_TIMEOUT`), so a request with no answer ends. Never
    /// taken while the token lock is held (the order is gate, then token).
    refresh_gate: Mutex<()>,
    /// The last refresh that could not reach the token endpoint (#3173). A refresh that waited at
    /// the gate while one failed this way **for the same token** returns the same error instead of
    /// sending its own request — offline, or behind a connection that never answers, the waiters
    /// would otherwise each wait for the request timeout in turn. When the failed refresh **waited
    /// for an answer** ([`unavailable_slow_after`](Self::unavailable_slow_after)), an on-demand
    /// call that comes after it also returns it, for
    /// [`unavailable_retry_after`](Self::unavailable_retry_after) (#3164): one operation calls the
    /// API several times in a row, and each call would otherwise send its own request and wait out
    /// the timeout again (a Google Drive listing took 2 × 60 s behind an endpoint that never
    /// answers). A failure that came back at once (no network, a 5xx) costs nothing to retry, so
    /// the next call still tries again — after sleep the network may be back seconds later
    /// (#3173). The background refresh is never held back.
    unavailable: Mutex<UnavailableRecord>,
    /// How long a slow refresh that could not reach the token endpoint is reused by the on-demand
    /// routes ([`UNAVAILABLE_RETRY_AFTER`]; tests set their own).
    unavailable_retry_after: Duration,
    /// How long a refresh that could not reach the token endpoint must have taken to be reused
    /// for [`unavailable_retry_after`](Self::unavailable_retry_after) ([`SLOW_UNAVAILABLE`];
    /// tests set zero so an instant scripted failure counts).
    unavailable_slow_after: Duration,
    /// Orders this service's changes of **memory and storage together** (#3174 review): each
    /// change takes it, updates the in-memory token under the token lock, releases that lock, and
    /// then writes the storage — so the storage always ends in the state of the last change, and a
    /// sign-in stored meanwhile is never cleared by a refused refresh's check-and-clear.
    ///
    /// The one exception is the sign-out ([`logout`](Self::logout), #3181): it drops the memory
    /// without this, on the UI thread, and its storage clear takes this later on a worker and
    /// checks the memory again first. Holding this therefore does not keep the memory from being
    /// emptied; every holder reads the token again under the token lock before acting on it.
    ///
    /// The token lock itself is **never held across a storage call**. The storage may wait for
    /// another instance's lock (`DpapiTokenStorage`'s named mutex) and for file I/O, and the token
    /// lock is what the UI thread reads (`is_authenticated` while a menu opens): held across a
    /// storage wait, a refresh worker would freeze the windows. The order is refresh gate, then
    /// this, then the token lock; nothing takes this while holding the token lock.
    storage_writes: Mutex<()>,
    /// How many sign-outs this service has seen (#3181 review), bumped under the token lock as
    /// the session is dropped. A sign-in remembers it when it starts and gives up if it changed by
    /// the time its token would land: a sign-out or a credentials change that came while the
    /// sign-in was waiting for the user or for the storage must not be undone by it.
    sign_outs: std::sync::atomic::AtomicU64,
    /// The access tokens of the sessions that began after the last sign-out — sign-ins and the
    /// refreshes of them — noted before each is saved and forgotten at every sign-out (#3181
    /// review). The exit leaves them out of the record of a sign-out it could not wait for
    /// ([`record_unfinished_sign_outs`](Self::record_unfinished_sign_outs)): the token the
    /// storage holds then may be one of them, stored once the stuck clear finished, and
    /// recording it would sign out a later sign-in at the next startup. Every sign-in and refresh
    /// issues a new access token, so the two kinds cannot be confused. Taken after the token lock
    /// when both are held.
    begun_since_sign_out: Mutex<Vec<String>>,
    /// The sign-out clears still running on their workers, and the condition the exit waits on
    /// ([`wait_for_sign_out_clears`](Self::wait_for_sign_out_clears), #3181 review).
    pending_clears: (Mutex<PendingClears>, std::sync::Condvar),
    /// How many times [`unavailable_count`](Self::unavailable_count) was read, so a test can tell
    /// that a caller has read it and is about to wait at the gate.
    #[cfg(test)]
    unavailable_reads: std::sync::atomic::AtomicUsize,
}

/// The sign-out clears still running; see [`AuthService::pending_clears`].
#[derive(Default)]
struct PendingClears {
    /// The id the next clear gets.
    next: u64,
    /// Each running clear's id and the access token of the session it signs out (`None` when no
    /// session was held, e.g. a credentials change while signed out).
    running: Vec<(u64, Option<String>)>,
}

/// One sign-out clear listed in [`AuthService::pending_clears`] for as long as this lives: it is
/// moved into the clear's worker and dropped when the worker ends — panicking or not — or with
/// the closure when the thread never starts.
struct PendingClear {
    svc: Arc<AuthService>,
    id: u64,
}

impl PendingClear {
    fn list(svc: Arc<AuthService>, access_token: Option<String>) -> Self {
        let id = {
            let mut pending = svc.lock_pending_clears();
            let id = pending.next;
            pending.next += 1;
            pending.running.push((id, access_token));
            id
        };
        Self { svc, id }
    }
}

impl Drop for PendingClear {
    fn drop(&mut self) {
        self.svc.unlist_clear(self.id);
    }
}

/// See [`AuthService::unavailable`].
#[derive(Default)]
struct UnavailableRecord {
    /// How many refreshes have failed without reaching the token endpoint.
    count: u64,
    /// The access token of the session the last of them was for, the error it gave, and — when
    /// it waited for an answer ([`AuthService::unavailable_slow_after`]) — when it ended.
    last: Option<(String, ErrorDetail, Option<Instant>)>,
}

/// How long the on-demand refreshes reuse a slow refresh that could not reach the token endpoint
/// instead of sending their own (#3164). As long as the request timeout, so behind an endpoint
/// that never answers an operation waits for it at most about once a minute, and a network that
/// came back is tried within a minute (the background refresh every `TOKEN_REFRESH_INTERVAL`
/// tries regardless).
const UNAVAILABLE_RETRY_AFTER: Duration = Duration::from_secs(60);

/// How long a refresh that could not reach the token endpoint must have taken to count as one
/// that waited for an answer (#3164 review). A refused connection or a 5xx answers within a
/// second or two; a request that ran into the timeout took `TOKEN_REQUEST_TIMEOUT`.
const SLOW_UNAVAILABLE: Duration = Duration::from_secs(5);

/// What [`AuthService::set_session_lost_listener`] takes. It runs on whichever thread hit the
/// failure (a file-operation or listing worker), never with the token lock held, and is given
/// the provider's error (the cause: a network error, `invalid_grant`, ...).
pub type SessionLostListener = Box<dyn Fn(&AppError) + Send + Sync>;

/// What a debug build is told to do with the on-demand token refresh; see
/// [`debug_forced_refresh`].
#[derive(Debug)]
#[cfg_attr(not(debug_assertions), allow(dead_code))]
enum ForcedRefresh {
    /// Treat the token as due and refresh it through the provider (#3164): with
    /// `NEXTFILER_DEBUG_TOKEN_REFRESH_URL` pointing at an endpoint that never answers, the real
    /// request and its timeout run on the operations' path.
    Due,
    /// Treat the token as due and fail the refresh without contacting the provider.
    Fail(RefreshError),
}

/// What a debug build is told to do with the on-demand token refresh, if anything (#3151).
///
/// `NEXTFILER_DEBUG_FAIL_TOKEN_REFRESH_FLAG` names a file; **while that file exists**, the
/// on-demand routes treat the token as due for a refresh. A file rather than the variable itself,
/// so it can be switched on after several windows are open. The file's content picks what happens
/// ([`parse_forced_refresh`]). The stored token is left alone (a forced failure only drops the
/// in-memory one), and the background refresh and the session restore at startup are not affected.
fn debug_forced_refresh() -> Option<ForcedRefresh> {
    #[cfg(debug_assertions)]
    if let Some(flag) = std::env::var_os("NEXTFILER_DEBUG_FAIL_TOKEN_REFRESH_FLAG") {
        let flag = std::path::Path::new(&flag);
        if flag.exists() {
            return Some(parse_forced_refresh(
                &std::fs::read_to_string(flag).unwrap_or_default(),
            ));
        }
    }
    None
}

/// The meaning of the flag file's content: `due` refreshes through the provider (#3164),
/// `unavailable` fails as if the token endpoint could not be reached (#3173), anything else fails
/// as a refusal.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
fn parse_forced_refresh(content: &str) -> ForcedRefresh {
    let kind = content.trim();
    if kind.eq_ignore_ascii_case("due") {
        return ForcedRefresh::Due;
    }
    let e = AppError::AuthenticationError(ErrorDetail::key("error-detail-token-refresh-failed"));
    ForcedRefresh::Fail(if kind.eq_ignore_ascii_case("unavailable") {
        RefreshError::Unavailable(e)
    } else {
        RefreshError::Rejected(e)
    })
}

/// Whether a debug build is told to treat the token as due for an on-demand refresh; see
/// [`debug_forced_refresh`].
fn debug_refresh_forced() -> bool {
    debug_forced_refresh().is_some()
}

impl AuthService {
    pub fn new(
        provider: Arc<dyn AuthTokenProvider>,
        storage: Arc<dyn TokenStorage>,
        config: AuthConfig,
    ) -> Self {
        Self {
            provider,
            storage,
            config: RwLock::new(config),
            current_token: Mutex::new(None),
            session_lost_listener: OnceLock::new(),
            refresh_gate: Mutex::new(()),
            unavailable: Mutex::new(UnavailableRecord::default()),
            unavailable_retry_after: UNAVAILABLE_RETRY_AFTER,
            unavailable_slow_after: SLOW_UNAVAILABLE,
            storage_writes: Mutex::new(()),
            sign_outs: std::sync::atomic::AtomicU64::new(0),
            begun_since_sign_out: Mutex::new(Vec::new()),
            pending_clears: (
                Mutex::new(PendingClears::default()),
                std::sync::Condvar::new(),
            ),
            #[cfg(test)]
            unavailable_reads: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Registers what to tell when an **on-demand** refresh ([`get_access_token`] or
    /// [`force_refresh`]) fails and drops the session (#3151), or when a file system reports a
    /// server refusal of a token that cannot be renewed ([`reject_unrenewable`], #3187). Only the
    /// first registration counts.
    ///
    /// The background refresh is left out on purpose: its caller already reports its own failure
    /// (`AppMessage::TokenRefreshFailed`), and telling this listener too would announce the same
    /// loss twice. The on-demand routes are called deep inside the file systems, which cannot
    /// reach the UI, so without this the windows would keep showing the service as connected.
    ///
    /// [`get_access_token`]: Self::get_access_token
    /// [`force_refresh`]: Self::force_refresh
    /// [`reject_unrenewable`]: Self::reject_unrenewable
    pub fn set_session_lost_listener(&self, listener: SessionLostListener) {
        if self.session_lost_listener.set(listener).is_err() {
            log::warn!("A session-lost listener is already registered; the new one is ignored");
        }
    }

    /// Tells the listener that an on-demand refresh, or a server refusal of a token that cannot be
    /// renewed ([`reject_unrenewable`](Self::reject_unrenewable), #3187), dropped the session. Called **after** the
    /// token lock is released: the listener may read this service (`is_authenticated`).
    fn notify_session_lost(&self, cause: &AppError) {
        if let Some(listener) = self.session_lost_listener.get() {
            listener(cause);
        }
    }

    /// Puts `replacement` in place of the current token **only if the current token is still the
    /// one whose access token is `refreshed`**, and says whether it did (#3151).
    ///
    /// For the refreshes that run without the lock: by the time one comes back, the token may
    /// have moved on — another refresh or a new sign-in stored a newer one, or a failed on-demand
    /// refresh dropped it and announced the loss to the windows. Overwriting a newer token would
    /// undo that sign-in; bringing a dropped one back would leave the windows torn down over a
    /// live session. The access token tells the sessions apart: every refresh and sign-in issues
    /// a new one, while some providers keep the refresh token. A stored replacement is saved too,
    /// under [`storage_writes`](Self::storage_writes), so the storage never resurrects a session
    /// the memory has moved past.
    fn replace_if_current(
        &self,
        refreshed: &str,
        replacement: Option<AuthToken>,
    ) -> Result<bool, AppError> {
        let _writes = self.lock_storage_writes();
        {
            let mut guard = self.lock_token()?;
            if guard.as_ref().is_none_or(|t| t.access_token != refreshed) {
                return Ok(false);
            }
            if let Some(token) = &replacement {
                self.note_begun_since_sign_out(&token.access_token);
            }
            *guard = replacement.clone();
        }
        if let Some(token) = &replacement {
            let _ = self.storage.save(token);
        }
        Ok(true)
    }

    /// Notes, before it is saved, a token of a session that began after the last sign-out — a
    /// sign-in, or a refresh of a session held then ([`begun_since_sign_out`]). Called under the
    /// token lock, so a sign-out either comes first (and the caller saw it) or forgets this.
    ///
    /// [`begun_since_sign_out`]: Self::begun_since_sign_out
    fn note_begun_since_sign_out(&self, access_token: &str) {
        self.begun_since_sign_out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(access_token.to_string());
    }

    /// Takes [`storage_writes`](Self::storage_writes); poisoned or not, it guards no data.
    fn lock_storage_writes(&self) -> MutexGuard<'_, ()> {
        self.storage_writes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn lock_token(&self) -> Result<MutexGuard<'_, Option<AuthToken>>, AppError> {
        self.current_token.lock().map_err(|_| {
            AppError::InternalError(ErrorDetail::with_diagnostic(
                "error-detail-unexpected-state",
                "Mutex poisoned",
            ))
        })
    }

    /// Returns a snapshot of the current authentication settings (for provider calls).
    fn config_snapshot(&self) -> AuthConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Swaps the authentication settings (reflects re-registration of credentials while running).
    pub fn update_config(&self, config: AuthConfig) {
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = config;
    }

    /// Returns the current credentials `(client_id, client_secret)`.
    ///
    /// Used for the judgment that detects a credentials change in the settings dialog and, on
    /// change, discards the old token / session (because the saved token is tied to the old OAuth
    /// client).
    pub fn current_credentials(&self) -> (String, Option<String>) {
        let config = self.config.read().unwrap_or_else(|e| e.into_inner());
        (config.client_id.clone(), config.client_secret.clone())
    }

    /// Whether the credentials required for interactive sign-in are in place.
    pub fn credentials_ready(&self) -> bool {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_ready()
    }

    /// Interactive sign-in
    ///
    /// Gives up with [`AppError::AuthenticationCancelled`] when a sign-out of this service — or a
    /// change of its OAuth credentials, which signs out — came after it started (#3181 review):
    /// the user may change the credentials in another window while this one waits for the browser
    /// or for the storage, and a token of the old client landing afterwards would undo that.
    pub fn start_login(&self, parent: Option<isize>) -> Result<AuthToken, AppError> {
        use std::sync::atomic::Ordering;
        let started = self.sign_outs.load(Ordering::SeqCst);
        let config = self.config_snapshot();
        if !config.is_ready() {
            let service = match config.service_type {
                crate::domain::auth::ServiceType::GoogleDrive => "Google Drive",
                // The message dispatch (`AppError::message_key`) compares with brand_name, so build
                // it from the same value.
                crate::domain::auth::ServiceType::Dropbox => {
                    crate::domain::auth::ServiceType::Dropbox.brand_name()
                }
                crate::domain::auth::ServiceType::Box => "Box",
                crate::domain::auth::ServiceType::PCloud => "pCloud",
                crate::domain::auth::ServiceType::OneDriveBusiness
                | crate::domain::auth::ServiceType::OneDrivePersonal => "OneDrive",
                crate::domain::auth::ServiceType::SharePoint => "SharePoint",
            };
            return Err(AppError::CredentialsNotConfigured(service.to_string()));
        }
        let token = self.provider.login(&config, parent)?;
        let cloned = token.clone();
        // Ordered with every other change of this service (`storage_writes`): a refused refresh's
        // check-and-clear cannot run between this save and the memory update and lose this
        // sign-in on disk (#3174). A save failure is reported before the memory changes.
        let _writes = self.lock_storage_writes();
        let service = config.service_type;
        let superseded = || {
            log::info!("{service:?} sign-in was overtaken by a sign-out; its token is discarded");
            Err(AppError::AuthenticationCancelled)
        };
        {
            // Checked and noted together under the token lock, which the sign-out takes to count
            // itself and to forget the tokens noted before it.
            let _guard = self.lock_token()?;
            if self.sign_outs.load(Ordering::SeqCst) != started {
                return superseded();
            }
            self.note_begun_since_sign_out(&token.access_token);
        }
        self.storage.save(&token)?;
        {
            // Checked again under the token lock, which the sign-out takes to count itself: one
            // that came during the save has its clear queued on `storage_writes`, and that clear
            // finds the memory still empty and removes what was just saved.
            let mut guard = self.lock_token()?;
            if self.sign_outs.load(Ordering::SeqCst) != started {
                drop(guard);
                return superseded();
            }
            *guard = Some(token);
        }
        Ok(cloned)
    }

    /// Sign out: drops the session at once and clears the storage on a worker, whose handle is
    /// returned (#3181).
    ///
    /// Called on the UI thread (the sign-out commands, a change of OAuth credentials), so it does
    /// not wait for the storage: the clear waits for a refresh worker's save (`storage_writes`)
    /// and for another instance's file write (`DpapiTokenStorage`'s lock), and the latter has no
    /// end while that process is suspended holding the lock. The in-memory token is dropped under
    /// the token lock alone, which no one holds across a storage call, so every window reads the
    /// service as signed out as soon as this returns.
    ///
    /// The exit waits for the clear with a deadline
    /// ([`wait_for_sign_out_clears`](Self::wait_for_sign_out_clears)): normally it takes a few
    /// milliseconds, and only while another instance holds the lock does it have no end — then
    /// the exit goes ahead and records the signed-out session, so the next startup does not
    /// restore it ([`TokenStorage::mark_signed_out`]).
    ///
    /// When no thread can be started, the clear runs here and `None` is returned: a window that
    /// may wait beats a sign-out the next startup undoes.
    pub fn logout(self: &Arc<Self>) -> Result<Option<std::thread::JoinHandle<()>>, AppError> {
        let dropped = {
            let mut guard = self.lock_token()?;
            self.sign_outs
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.begun_since_sign_out
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            guard.take()
        };
        // Listed before the thread starts, so the exit cannot miss a clear that has not begun;
        // unlisted by the clear inside the storage's lock, else when the closure is dropped — at
        // its end, or here if it never starts.
        let pending = PendingClear::list(Arc::clone(self), dropped.map(|t| t.access_token));
        match std::thread::Builder::new()
            .name("token-storage-clear".to_string())
            .spawn(move || pending.svc.clear_signed_out_storage(Some(pending.id)))
        {
            Ok(worker) => Ok(Some(worker)),
            Err(e) => {
                log::error!("Could not start the token storage clear ({e}); clearing it here");
                self.clear_signed_out_storage(None);
                Ok(None)
            }
        }
    }

    /// The storage part of [`logout`](Self::logout), on its worker.
    ///
    /// Ordered with every other change of this service (`storage_writes`), and cleared **only
    /// while the memory is still signed out**. A sign-in that follows the sign-out saves and
    /// stores its token under the same lock, so by the time this holds it either the sign-in has
    /// not run (and its save lands after the clear) or it has run and the memory shows it — then
    /// the storage already holds the new sign-in, and clearing it would lose that on disk. A
    /// refresh cannot bring the memory back: it replaces only the token it refreshed
    /// ([`replace_if_current`](Self::replace_if_current)), which is gone.
    ///
    /// `listed` is the clear's id in [`pending_clears`](Self::pending_clears): the clear unlists
    /// itself inside the storage's lock, right after deleting the file
    /// ([`TokenStorage::clear_and_then`], #3181 review), so a token another instance stores
    /// after it never finds it still listed at the exit.
    fn clear_signed_out_storage(&self, listed: Option<u64>) {
        let service = self.config_snapshot().service_type;
        let _writes = self.lock_storage_writes();
        let signed_in_again = self
            .current_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if signed_in_again {
            log::info!(
                "{service:?} was signed in again before its sign-out cleared the storage; the new \
                 sign-in is kept"
            );
            return;
        }
        let unlist = || {
            if let Some(id) = listed {
                self.unlist_clear(id);
            }
        };
        if let Err(e) = self.storage.clear_and_then(&unlist) {
            log::error!("{service:?} sign-out could not clear the stored token: {e}");
        }
    }

    /// Takes the clear `id` off [`pending_clears`](Self::pending_clears) and wakes the exit's
    /// wait. Its [`PendingClear`] does the same when dropped; the second time finds nothing.
    fn unlist_clear(&self, id: u64) {
        self.lock_pending_clears()
            .running
            .retain(|(running, _)| *running != id);
        self.pending_clears.1.notify_all();
    }

    /// Waits until every sign-out clear started by [`logout`](Self::logout) has finished, or
    /// until `deadline`, and says whether they all finished (#3181 review). For the exit, after
    /// the last window has closed: a clear cut short by the end of the process would leave the
    /// session the user signed out of for the next startup to restore.
    ///
    /// The sessions of the clears still waiting at the deadline are recorded as signed out
    /// ([`TokenStorage::mark_signed_out`], which does not wait for the storage), so the restore at
    /// the next startup leaves them out and clears them ([`try_restore_session`]).
    ///
    /// [`try_restore_session`]: Self::try_restore_session
    pub fn wait_for_sign_out_clears(&self, deadline: Instant) -> bool {
        let mut pending = self.lock_pending_clears();
        while !pending.running.is_empty() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                let unfinished = pending.running.clone();
                drop(pending);
                self.record_unfinished_sign_outs(unfinished);
                return false;
            };
            pending = self
                .pending_clears
                .1
                .wait_timeout(pending, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    /// Records the sessions whose sign-out clears the exit could not wait for: the tokens the
    /// sign-outs dropped from memory (`dropped`), and **the token the storage holds now**.
    ///
    /// The stored one is what the stuck clears would have removed, and it need not be among the
    /// dropped ones (#3181 review): a refresh updates the memory before its save, so a sign-out
    /// while that save waits for the storage drops the new token while the file still holds the
    /// old one; and after a `Declined` refresh the memory is empty while the file keeps the
    /// sign-in, which a credentials change then signs out of. Reading it does not wait for the
    /// storage's lock ([`TokenStorage::load`] only tries it for the legacy-format migration).
    /// Several dropped tokens are all kept: with several sign-outs behind one held lock, which
    /// one a save that never ran would have left there is unknown.
    ///
    /// `unfinished` are the clears listed at the deadline. Nothing is recorded if every one of
    /// them has finished by the time the storage is read (#3181 review): the file then holds what
    /// came after the clears — possibly another instance's new sign-in — not the signed-out
    /// session. A clear unlists itself inside the storage's lock, which every save takes too
    /// ([`TokenStorage::clear_and_then`]), so while it is still listed no other instance has
    /// written the file since its last write, and the file still holds what that clear will
    /// remove; a session of this process stored meanwhile is left out by
    /// [`begun_since_sign_out`](Self::begun_since_sign_out).
    fn record_unfinished_sign_outs(&self, unfinished: Vec<(u64, Option<String>)>) {
        let service = self.config_snapshot().service_type;
        let mut access_tokens: Vec<String> = unfinished
            .iter()
            .filter_map(|(_, access_token)| access_token.clone())
            .collect();
        let stored = self.storage.load();
        let still_listed = {
            let pending = self.lock_pending_clears();
            unfinished
                .iter()
                .any(|(id, _)| pending.running.iter().any(|(running, _)| running == id))
        };
        if !still_listed {
            log::info!(
                "{service:?} sign-out clears finished as the exit gave up on them; nothing is \
                 recorded"
            );
            return;
        }
        match stored {
            // Read after the file, so a session that saved what was just read is already noted
            // (each notes its token before saving it).
            Ok(Some(stored))
                if self
                    .begun_since_sign_out
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(&stored.access_token) =>
            {
                log::info!(
                    "{service:?} storage holds a session begun after the sign-out; it is not \
                     recorded"
                )
            }
            Ok(Some(stored)) if !access_tokens.contains(&stored.access_token) => {
                access_tokens.push(stored.access_token)
            }
            Ok(_) => {}
            Err(e) => log::warn!("{service:?} stored token could not be read at the exit: {e}"),
        }
        if access_tokens.is_empty() {
            return;
        }
        match self.storage.mark_signed_out(&access_tokens) {
            Ok(()) => log::warn!(
                "{service:?} sign-out had not cleared the stored token by the exit; it is \
                 recorded, and the next startup clears it instead of restoring it"
            ),
            Err(e) => log::error!(
                "{service:?} sign-out had not cleared the stored token by the exit, and it could \
                 not be recorded ({e}); the next startup restores that session"
            ),
        }
    }

    /// Takes [`pending_clears`](Self::pending_clears); poisoned or not, every change of it is a
    /// whole step.
    fn lock_pending_clears(&self) -> MutexGuard<'_, PendingClears> {
        self.pending_clears
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Drops the session a refresh of `refreshed` ended with `failure` (`Rejected` or `Declined`),
    /// and returns the cause to announce if it did; nothing happens if the token has moved on
    /// meanwhile (#3151).
    ///
    /// A `Rejected` refresh (`invalid_grant`: the refresh token itself is dead) also **clears the
    /// storage** (#3174): since the restore at startup no longer refreshes (it loads the stored
    /// token as it is), the running refreshes are the only place that learns of it; kept on disk,
    /// every startup would show the service as signed in until its first use failed again. A
    /// `Declined` one keeps the storage: the refresh token may still be valid (#3173) — a
    /// refusal of the client (`invalid_client`, a client secret not yet updated) included.
    ///
    /// Only **the refused refresh token** is cleared
    /// ([`TokenStorage::clear_if`]): the storage is shared by every instance
    /// (`%APPDATA%\nextfiler`), and another one may have refreshed meanwhile and stored a token
    /// that works — with a single-use refresh token (Box) that is exactly what makes this one's
    /// refresh token refused. The DPAPI storage runs that check-and-clear and every save under
    /// one lock across processes; in this process both also run under
    /// [`storage_writes`](Self::storage_writes), so a sign-in stored meanwhile is never cleared.
    ///
    /// `refused_refresh_token` is `None` when no refresh token was sent — a failure forced by
    /// `NEXTFILER_DEBUG_FAIL_TOKEN_REFRESH_FLAG`: only the memory is dropped, since the storage is
    /// the real sign-in.
    fn drop_refused(
        &self,
        refreshed: &str,
        refused_refresh_token: Option<&str>,
        failure: RefreshError,
    ) -> Result<Option<AppError>, AppError> {
        let dead = failure.is_rejected();
        let cause = failure.into_app_error();
        let _writes = self.lock_storage_writes();
        {
            let mut guard = self.lock_token()?;
            if guard.as_ref().is_none_or(|t| t.access_token != refreshed) {
                return Ok(None);
            }
            *guard = None;
        }
        match refused_refresh_token {
            // Declined: the session ends, the stored sign-in stays.
            _ if !dead => {}
            None => log::warn!("Refused refresh forced by the debug flag: the storage is kept"),
            Some(refused) => match self
                .storage
                .clear_if(&|t| t.refresh_token.as_deref() == Some(refused))
            {
                Ok(true) => log::warn!(
                    "{:?} token refresh was refused; the stored token was cleared",
                    self.config_snapshot().service_type
                ),
                Ok(false) => log::warn!(
                    "{:?} token refresh was refused, but the storage holds another token; it is \
                     kept",
                    self.config_snapshot().service_type
                ),
                Err(e) => log::warn!(
                    "{:?} token refresh was refused; clearing the stored token failed: {e}",
                    self.config_snapshot().service_type
                ),
            },
        }
        Ok(Some(cause))
    }

    /// Tells the service that the server refused `access_token` — pCloud's `result: 2094` /
    /// `1000` / `2095` (revoked), a 401 the forced refresh cannot cure — and drops the session **if that token is
    /// still the current one and has no refresh token** (#3187). Says whether it dropped it.
    ///
    /// Nothing can renew such a token, so it is dead: kept, every operation failed while the
    /// status icon and the menu showed the service as connected until the local expiry (one year
    /// for pCloud, `PCLOUD_TOKEN_LIFETIME`). A token with a refresh token is left alone: the
    /// refresh decides whether that session is over.
    ///
    /// As a refused refresh does ([`drop_refused`](Self::drop_refused)), it also **clears the
    /// storage** — only while the storage still holds this token ([`TokenStorage::clear_if`]):
    /// kept there, the restore at startup would bring the dead token back as connected, and
    /// another instance may have stored a new sign-in meanwhile. Memory and storage change under
    /// [`storage_writes`](Self::storage_writes) like every other change of them, and the loss is
    /// announced once, after both locks are released: an operation that hits the refusal after
    /// another one dropped the token finds it gone and announces nothing.
    ///
    /// Unlike [`serve_without_refresh_token`](Self::serve_without_refresh_token), which writes no
    /// storage and so stays off `storage_writes`, this one waits for it and for the storage's own
    /// lock: clearing the dead token cannot be done without them. The wait is on the file
    /// operation that was refused — already failing — and lasts only while another instance holds
    /// the storage, as the clear of a refused refresh ([`drop_refused`](Self::drop_refused)) does.
    pub fn reject_unrenewable(&self, access_token: &str) -> bool {
        let writes = self.lock_storage_writes();
        {
            let Ok(mut guard) = self.lock_token() else {
                return false;
            };
            match &*guard {
                Some(t) if t.access_token == access_token && t.refresh_token.is_none() => {
                    *guard = None
                }
                _ => return false,
            }
        }
        let service = self.config_snapshot().service_type;
        match self.storage.clear_if(&|t| t.access_token == access_token) {
            Ok(true) => log::warn!(
                "{service:?} refused a token that cannot be renewed; the stored token was cleared"
            ),
            Ok(false) => log::warn!(
                "{service:?} refused a token that cannot be renewed, but the storage holds another \
                 token; it is kept"
            ),
            Err(e) => log::warn!(
                "{service:?} refused a token that cannot be renewed; clearing the stored token \
                 failed: {e}"
            ),
        }
        drop(writes);
        self.notify_session_lost(&AppError::Unauthorized);
        true
    }

    /// Whether a session is held: a token that has not expired, or one that has but can still be
    /// refreshed (#3173).
    ///
    /// An expired token with a refresh token stays in memory when the restore at startup loaded it
    /// without refreshing (#3174), when its refresh could not reach the token endpoint, or when it
    /// expired before any refresh ran (the PC slept through the refresh window); a refusal drops
    /// it. It is still the user's session: the windows keep showing the service as signed in, an
    /// operation fails with `error-detail-token-refresh-unavailable` while the network is down, and
    /// the next refresh that gets through renews it. A token with no refresh token cannot come back
    /// and counts only until it expires.
    pub fn is_authenticated(&self) -> Result<bool, AppError> {
        let guard = self.lock_token()?;
        Ok(guard
            .as_ref()
            .is_some_and(|t| t.refresh_token.is_some() || !t.is_expired()))
    }

    /// The refresh of the on-demand routes ([`get_access_token`](Self::get_access_token) and
    /// [`force_refresh`](Self::force_refresh)), with the refresh token **if it was sent** (for
    /// [`drop_refused`](Self::drop_refused)). Debug builds can make it fail without contacting
    /// the provider (see [`debug_forced_refresh`]); then nothing was sent. Decided here, once,
    /// rather than by reading the flag file again later: it may be created or removed meanwhile.
    fn refresh_on_demand<'a>(
        &self,
        refresh_token: &'a str,
    ) -> (Result<AuthToken, RefreshError>, Option<&'a str>) {
        if let Some(ForcedRefresh::Fail(failure)) = debug_forced_refresh() {
            log::warn!(
                "Token refresh forced to fail by NEXTFILER_DEBUG_FAIL_TOKEN_REFRESH_FLAG ({})",
                failure
            );
            return (Err(failure), None);
        }
        let result = self
            .provider
            .refresh(&self.config_snapshot(), refresh_token);
        (result, Some(refresh_token))
    }

    /// How many refreshes have failed without reaching the token endpoint so far; read **before**
    /// waiting at the gate and passed to [`unavailable_since`](Self::unavailable_since) after it.
    fn unavailable_count(&self) -> u64 {
        let count = self
            .unavailable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .count;
        // Counted only once the value is read: a test that waits for this sees the read done.
        #[cfg(test)]
        self.unavailable_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        count
    }

    /// The error of a refresh that failed without reaching the token endpoint, if one did **for
    /// the token this caller is about to refresh** and either after `seen` was read (while this
    /// caller waited at the gate, #3173) or, if it waited for an answer, less than
    /// [`unavailable_retry_after`](Self::unavailable_retry_after) ago (#3164). A failure for
    /// another session — one a sign-in or a successful refresh has replaced since — says nothing
    /// about this one.
    fn unavailable_since(&self, seen: u64, access_token: &str) -> Option<AppError> {
        let record = self.unavailable.lock().unwrap_or_else(|e| e.into_inner());
        match &record.last {
            Some((failed_for, detail, slow_end))
                if failed_for == access_token
                    && (record.count != seen
                        || slow_end
                            .is_some_and(|end| end.elapsed() < self.unavailable_retry_after)) =>
            {
                Some(AppError::AuthenticationError(detail.clone()))
            }
            _ => None,
        }
    }

    /// Records a refresh of the token whose access token is `access_token` that could not reach
    /// the token endpoint, and returns the error to give the operation (#3173). The session is
    /// kept: the refresh token may still be valid, so nothing is dropped or announced — a network
    /// blip must not sign the user out. `started` is when the refresh was sent: one that waited
    /// for an answer is reused by the on-demand calls for a while (#3164).
    fn record_unavailable(
        &self,
        route: &str,
        access_token: &str,
        cause: &AppError,
        started: Instant,
    ) -> AppError {
        log::warn!(
            "{:?} {} token refresh could not reach the token endpoint; the session is kept: {}",
            self.config_snapshot().service_type,
            route,
            cause
        );
        let detail = ErrorDetail::Localized {
            key: "error-detail-token-refresh-unavailable",
            args: vec![("message", cause.as_detail())],
        };
        let mut record = self.unavailable.lock().unwrap_or_else(|e| e.into_inner());
        record.count = record.count.wrapping_add(1);
        let slow_end = (started.elapsed() >= self.unavailable_slow_after).then(Instant::now);
        record.last = Some((access_token.to_string(), detail.clone(), slow_end));
        AppError::AuthenticationError(detail)
    }

    /// Takes [`refresh_gate`](Self::refresh_gate), waiting for a refresh that holds it. A gate
    /// poisoned by a panicking refresh is taken anyway: it guards no data.
    fn lock_refresh_gate(&self) -> MutexGuard<'_, ()> {
        self.refresh_gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stores the token an on-demand refresh brought back and returns its access token — only if
    /// the session it refreshed is still the current one (#3142 review). A sign-out or a new
    /// sign-in can land while the request is on the network (neither takes the refresh gate);
    /// then the refreshed token belongs to a session the user has left, and handing it to the
    /// file operation would let it act on that account after its tabs were set aside (a Box folder
    /// created in the signed-out account). The operation stops with an authentication error
    /// instead.
    fn adopt_refreshed_token(
        &self,
        refreshed_access_token: &str,
        new_token: AuthToken,
    ) -> Result<String, AppError> {
        let at = new_token.access_token.clone();
        if self.replace_if_current(refreshed_access_token, Some(new_token))? {
            Ok(at)
        } else {
            Err(AppError::AuthenticationError(ErrorDetail::key(
                "error-detail-not-signed-in",
            )))
        }
    }

    /// What [`get_access_token`](Self::get_access_token) does with a token that has **no refresh
    /// token** (pCloud, or a Microsoft token issued without `offline_access`) (#3162). `guard` is
    /// the token lock, holding that token; it is released before the loss is announced.
    ///
    /// Nothing can renew it, so being due for a refresh means nothing: it is handed out until it
    /// actually expires, as the background refresh keeps it (#3142) and as `is_authenticated`
    /// counts it. Refusing it for the last 10 minutes failed every operation with "not signed in"
    /// while the status icon still read "connected". Once it has expired it is dropped from memory
    /// (the restore at startup clears the dead stored one) and the loss is announced once, as a
    /// refused refresh announces it (#3151).
    ///
    /// The expiry is checked and the token dropped **under the one token lock** that read it, so
    /// a route that drops it concurrently (the background refresh) finds it gone and reports
    /// nothing, and vice versa. Not through `replace_if_current`: it takes `storage_writes`, which
    /// a sign-in of the same service holds while its save waits for another instance's storage
    /// lock, and this drop writes no storage — the file operation would wait there, with no
    /// error and no announcement, for as long as that instance held the lock (#3162 review).
    fn serve_without_refresh_token(
        &self,
        mut guard: MutexGuard<'_, Option<AuthToken>>,
    ) -> Result<String, AppError> {
        match &*guard {
            Some(token) if !token.is_expired() => return Ok(token.access_token.clone()),
            Some(_) => *guard = None,
            None => {
                return Err(AppError::AuthenticationError(ErrorDetail::key(
                    "error-detail-not-signed-in",
                )));
            }
        }
        drop(guard);
        let lapsed =
            AppError::AuthenticationError(ErrorDetail::key("error-detail-no-refresh-token"));
        self.notify_session_lost(&lapsed);
        Err(lapsed)
    }

    /// Gets a valid access token (automatically refreshing as needed)
    pub fn get_access_token(&self) -> Result<String, AppError> {
        {
            let guard = self.lock_token()?;
            match &*guard {
                // No refresh to wait for at the gate (#3162).
                Some(token) if token.refresh_token.is_none() => {
                    return self.serve_without_refresh_token(guard);
                }
                Some(token) if !token.needs_refresh() && !debug_refresh_forced() => {
                    return Ok(token.access_token.clone());
                }
                _ => {}
            }
        }
        // Due for a refresh: one at a time, and decided again on the token found after the gate
        // (a refresh that ran while this one waited has already renewed it, or a new sign-in
        // replaced it — possibly with a token that has no refresh token).
        let seen_unavailable = self.unavailable_count();
        let _gate = self.lock_refresh_gate();
        let (refresh_token, refreshed_access_token) = {
            let guard = self.lock_token()?;
            match &*guard {
                Some(token) => match &token.refresh_token {
                    None => return self.serve_without_refresh_token(guard),
                    Some(_) if !token.needs_refresh() && !debug_refresh_forced() => {
                        return Ok(token.access_token.clone());
                    }
                    Some(rt) => (rt.clone(), token.access_token.clone()),
                },
                None => {
                    return Err(AppError::AuthenticationError(ErrorDetail::key(
                        "error-detail-not-signed-in",
                    )));
                }
            }
        };
        // A refresh that ran while this one waited, or a moment ago, could not reach the token
        // endpoint: this one would not either, so it does not send another request (#3173, #3164).
        let started = Instant::now();
        let unavailable = match self.unavailable_since(seen_unavailable, &refreshed_access_token) {
            Some(e) => e,
            None => match self.refresh_on_demand(&refresh_token) {
                // A sign-in or a sign-out can land while the request is on the network (they do
                // not take the gate); only the token this refresh was for is replaced.
                (Ok(new_token), _) => {
                    return self.adopt_refreshed_token(&refreshed_access_token, new_token);
                }
                (Err(RefreshError::Unavailable(e)), _) => {
                    self.record_unavailable("on-demand", &refreshed_access_token, &e, started)
                }
                (Err(failure), sent) => {
                    if let Some(e) = self.drop_refused(&refreshed_access_token, sent, failure)? {
                        self.notify_session_lost(&e);
                    }
                    return Err(AppError::AuthenticationError(ErrorDetail::key(
                        "error-detail-token-refresh-failed",
                    )));
                }
            },
        };
        // The token endpoint could not be reached and the session is kept. The refresh is due
        // 10 minutes before the expiry, so the access token usually still works: the operation
        // goes on with it, and a later call tries the refresh again. Decided on the token held
        // **now**: the request may have taken up to the timeout, so the token may have expired
        // meanwhile, or a sign-out or a new sign-in replaced it — then, as in
        // `adopt_refreshed_token`, the old account's token is not handed to the operation.
        let guard = self.lock_token()?;
        match &*guard {
            Some(token) if token.access_token == refreshed_access_token => {
                if token.is_expired() {
                    Err(unavailable)
                } else {
                    Ok(refreshed_access_token)
                }
            }
            _ => Err(AppError::AuthenticationError(ErrorDetail::key(
                "error-detail-not-signed-in",
            ))),
        }
    }

    /// Forces a refresh when the token has become invalid, such as on a 401 response from the
    /// server. Attempts a refresh immediately regardless of the result of `needs_refresh()`.
    ///
    /// `sent` is the access token the refused request carried — the caller hands that very token
    /// to the request, rather than reading one again here. It decides what
    /// a token **without a refresh token** is: still the one refused, it is dead and dropped
    /// ([`reject_unrenewable`](Self::reject_unrenewable), #3187); replaced by a new sign-in
    /// meanwhile, the new one is handed back for the retry and nothing is dropped.
    pub fn force_refresh(&self, sent: &str) -> Result<String, AppError> {
        // One at a time (see `refresh_gate`); the token is read after the gate, so a refresh that
        // ran meanwhile is not repeated with the refresh token it already used.
        let seen_unavailable = self.unavailable_count();
        let _gate = self.lock_refresh_gate();
        let (rt, refreshed_access_token) = {
            let guard = self.lock_token()?;
            match &*guard {
                Some(token) => (token.refresh_token.clone(), token.access_token.clone()),
                None => {
                    return Err(AppError::AuthenticationError(ErrorDetail::key(
                        "error-detail-not-signed-in",
                    )));
                }
            }
        };
        if let Some(refresh_token) = rt {
            // The token lock is not held across the refresh, so the token may have moved on
            // meanwhile (#3151): a new sign-in stored one, or a sign-out dropped it. Whatever this
            // refresh brings back only replaces the token it was for.
            // A refresh that ran while this one waited, or a moment ago, could not reach the token
            // endpoint (#3173, #3164).
            if let Some(e) = self.unavailable_since(seen_unavailable, &refreshed_access_token) {
                return Err(e);
            }
            let started = Instant::now();
            match self.refresh_on_demand(&refresh_token) {
                (Ok(new_token), _) => {
                    self.adopt_refreshed_token(&refreshed_access_token, new_token)
                }
                // The server refused the access token, but the refresh token may still be valid:
                // the session is kept, and the next 401 tries the refresh again (#3173) — after
                // `UNAVAILABLE_RETRY_AFTER` if this one waited for an answer (#3164).
                (Err(RefreshError::Unavailable(e)), _) => {
                    Err(self.record_unavailable("forced", &refreshed_access_token, &e, started))
                }
                (Err(failure), sent) => {
                    // Announce the loss only when this refresh dropped the token: announcing it
                    // over a token stored meanwhile would tear down the windows' file system of a
                    // live session.
                    if let Some(e) = self.drop_refused(&refreshed_access_token, sent, failure)? {
                        self.notify_session_lost(&e);
                    }
                    Err(AppError::AuthenticationError(ErrorDetail::key(
                        "error-detail-token-refresh-failed",
                    )))
                }
            }
        } else {
            // A new sign-in replaced the refused token while the request was on the network:
            // that session is live, and the retry goes on with it (#3187 review).
            if refreshed_access_token != sent {
                return Ok(refreshed_access_token);
            }
            // The server refused a token nothing can renew (#3187): the session is over.
            self.reject_unrenewable(sent);
            Err(AppError::AuthenticationError(ErrorDetail::key(
                "error-detail-no-refresh-token",
            )))
        }
    }

    /// Attempts a token refresh in the background
    /// Returns Ok(true) if a refresh ran and succeeded, and Ok(false) if it was not needed — no
    /// session is held, the token is not near its expiry, another refresh is running, or the
    /// refresh failed after the token it was for had already been replaced (nothing was lost).
    ///
    /// No session is not an error (#3142): the refresh timer runs on every window from its
    /// creation and ticks for every service whether or not it is signed in, so a signed-out
    /// service is the normal case of a tick, not a lost session to report.
    ///
    /// For the same reason a failure is reported **once**: the `Err` of a refused refresh drops the
    /// token it was for, so the next tick finds no session (a declined one too: the endpoint
    /// answered, and retrying will not cure it). A refresh that could not reach the
    /// token endpoint (no network, a timeout, a 5xx) is not reported at all: the session is kept
    /// and the next tick tries again, so a network blip does not sign the user out (#3173). A token without a refresh token
    /// cannot be refreshed and is kept until it actually expires; then it is dropped and
    /// `error-detail-no-refresh-token` is returned. Before #3142 the failure handling stopped the
    /// timer instead, which also left the service without a refresh after the next sign-in.
    pub fn try_background_refresh(&self) -> Result<bool, AppError> {
        // One at a time (see `refresh_gate`), without waiting: while another refresh runs —
        // on-demand, forced, or a background one of the window that was primary — this tick
        // changes nothing.
        let _gate = match self.refresh_gate.try_lock() {
            Ok(gate) => gate,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(false),
        };

        // Phase of checking the current token state (minimizing the token lock)
        let (rt, refreshed_access_token, expired) = {
            let guard = self.lock_token()?;
            match &*guard {
                Some(token) => {
                    if !token.needs_refresh() {
                        return Ok(false); // No refresh needed
                    }
                    (
                        token.refresh_token.clone(),
                        token.access_token.clone(),
                        token.is_expired(),
                    )
                }
                None => return Ok(false), // Not signed in: nothing to refresh
            }
        };

        // Phase of running the refresh (the token lock is not held)
        if let Some(refresh_token) = rt {
            let started = Instant::now();
            match self
                .provider
                .refresh(&self.config_snapshot(), &refresh_token)
            {
                Ok(new_token) => {
                    // Only over the token it refreshed: a sign-in or a sign-out may have landed
                    // meanwhile (#3151).
                    self.replace_if_current(&refreshed_access_token, Some(new_token))?;
                    Ok(true)
                }
                Err(RefreshError::Unavailable(e)) => {
                    self.record_unavailable("background", &refreshed_access_token, &e, started);
                    Ok(false)
                }
                Err(failure) => {
                    // Discard the session on failure — but only the one this refresh was for. If
                    // a new sign-in stored another token meanwhile, the stale failure is not
                    // reported at all: the caller would tear the windows down over that live
                    // session (#3151 review).
                    let Some(e) =
                        self.drop_refused(&refreshed_access_token, Some(&refresh_token), failure)?
                    else {
                        return Ok(false);
                    };
                    Err(AppError::AuthenticationError(ErrorDetail::Localized {
                        key: "error-detail-background-refresh-failed",
                        args: vec![("message", e.as_detail())],
                    }))
                }
            }
        } else {
            // Nothing can refresh it: keep it while it still works, and once it has expired drop
            // it (only the token checked above) and report the loss this once (#3142).
            if !expired || !self.replace_if_current(&refreshed_access_token, None)? {
                return Ok(false);
            }
            Err(AppError::AuthenticationError(ErrorDetail::key(
                "error-detail-no-refresh-token",
            )))
        }
    }

    /// Session restoration at startup. **Never contacts the token endpoint** (#3174).
    ///
    /// A stored token that has not expired, or that has expired but carries a refresh token, is
    /// put in memory as it is and the session counts as held ([`is_authenticated`]). An expired
    /// one is renewed later, by the first operation that needs it ([`get_access_token`]) or by
    /// the refresh timer ([`try_background_refresh`]) — both of which keep the session over a
    /// network failure and retry (#3173), and drop it (clearing the storage) on a definitive
    /// refusal. Refreshing here instead ran on the main thread before the first window, one
    /// service after another, so a network that never answered held every startup for up to
    /// `TOKEN_REQUEST_TIMEOUT` per expired service; and a refresh that could not reach the
    /// endpoint left the service signed out for the whole run, with nothing to retry it.
    ///
    /// Only an expired token with no refresh token (e.g. no `offline_access` scope) is dead
    /// here: it is cleared, and signing in again is required.
    ///
    /// [`is_authenticated`]: Self::is_authenticated
    /// [`get_access_token`]: Self::get_access_token
    /// [`try_background_refresh`]: Self::try_background_refresh
    pub fn try_restore_session(&self) -> Result<bool, AppError> {
        let Some(token) = self.storage.load()? else {
            self.storage.forget_sign_out();
            return Ok(false);
        };
        // A session signed out just before an exit that could not wait for its clear (#3181
        // review): not restored, and cleared — without waiting, like the dead token below. The
        // record stays until the clear succeeds; a token stored since (another instance's
        // refresh or sign-in) is not named by it, and the record is dropped.
        if self.storage.is_signed_out(&token) {
            let signed_out = token.access_token.clone();
            match self
                .storage
                .clear_if_unlocked(&|t| t.access_token == signed_out)
            {
                Ok(true) => {
                    self.storage.forget_sign_out();
                    log::info!(
                        "Session restore: the token was signed out at the last exit; cleared"
                    )
                }
                Ok(false) => log::warn!(
                    "Session restore: the token was signed out at the last exit; the storage is \
                     busy or has changed, so it is not restored and left for a later startup"
                ),
                Err(e) => log::warn!(
                    "Session restore: the token was signed out at the last exit; clearing it \
                     failed: {e}"
                ),
            }
            return Ok(false);
        }
        self.storage.forget_sign_out();
        let dead = |t: &AuthToken| t.is_expired() && t.refresh_token.is_none();
        if dead(&token) {
            // Without waiting for another instance that holds the storage: this runs before the
            // first window, and a dead token left there is cleared at a later startup (#3174
            // review). Cleared only while it is still that dead token.
            match self.storage.clear_if_unlocked(&dead) {
                Ok(true) => {
                    log::warn!("Session restore: expired with no refresh_token. Storage cleared.")
                }
                Ok(false) => log::warn!(
                    "Session restore: expired with no refresh_token; the storage is busy or has \
                     changed, so it is left for a later startup"
                ),
                Err(e) => log::warn!("Session restore: clearing the dead token failed: {e}"),
            }
            return Ok(false);
        }
        if token.is_expired() {
            log::info!("Session restore: expired token held; the next refresh renews it");
        }
        *self.lock_token()? = Some(token);
        Ok(true)
    }

    pub fn get_user_display(&self) -> Result<Option<String>, AppError> {
        let guard = self.lock_token()?;
        Ok(guard
            .as_ref()
            .and_then(|t| t.user_display_name.clone().or_else(|| t.user_email.clone())))
    }

    /// Returns the organization name for displaying the Business node.
    /// Priority: companyName -> the domain part of userPrincipalName -> "Business"
    pub fn get_organization_display(&self) -> Result<String, AppError> {
        let guard = self.lock_token()?;
        if let Some(token) = guard.as_ref() {
            if let Some(name) = &token.organization_name {
                return Ok(name.clone());
            }
            if let Some(email) = &token.user_email
                && let Some((_, domain)) = email.split_once('@')
                && !domain.is_empty()
            {
                let label = domain
                    .strip_suffix(".onmicrosoft.com")
                    .unwrap_or(domain)
                    .to_string();
                return Ok(label);
            }
        }
        Ok("Business".to_string())
    }
}

#[cfg(test)]
impl AuthService {
    /// [`force_refresh`](Self::force_refresh) for the token held now: the request that was
    /// refused carried it.
    pub(crate) fn force_refresh_current(&self) -> Result<String, AppError> {
        let current = self
            .lock_token()?
            .as_ref()
            .map(|t| t.access_token.clone())
            .unwrap_or_default();
        self.force_refresh(&current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::auth::{
        AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage,
    };
    use crate::domain::error::AppError;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    // ──────────────────────────────────────────────────
    // Test mocks
    // ──────────────────────────────────────────────────

    /// A mock provider that always returns a fixed token when signed in
    struct MockProvider {
        token: AuthToken,
    }

    impl MockProvider {
        fn new(access_token: &str) -> Self {
            Self {
                token: AuthToken {
                    access_token: access_token.to_string(),
                    refresh_token: Some("refresh".to_string()),
                    expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
                    user_display_name: None,
                    user_email: None,
                    organization_name: None,
                },
            }
        }
    }

    impl AuthTokenProvider for MockProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(self.token.clone())
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, RefreshError> {
            Ok(self.token.clone())
        }
    }

    /// An in-memory mock storage (does not use files)
    #[derive(Default)]
    struct MockStorage {
        stored: Mutex<Option<AuthToken>>,
    }

    impl TokenStorage for MockStorage {
        fn save(&self, token: &AuthToken) -> Result<(), AppError> {
            *self.stored.lock().expect("MockStorage lock poisoned") = Some(token.clone());
            Ok(())
        }

        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self
                .stored
                .lock()
                .expect("MockStorage lock poisoned")
                .clone())
        }

        fn clear(&self) -> Result<(), AppError> {
            *self.stored.lock().expect("MockStorage lock poisoned") = None;
            Ok(())
        }
    }

    fn make_service(access_token: &str, service_type: ServiceType) -> AuthService {
        let config = AuthConfig {
            client_id: "test-client".to_string(),
            client_secret: None,
            tenant_id: "test-tenant".to_string(),
            scopes: vec![],
            service_type,
        };
        AuthService::new(
            Arc::new(MockProvider::new(access_token)),
            Arc::new(MockStorage::default()),
            config,
        )
    }

    // ──────────────────────────────────────────────────
    // Unit tests
    // ──────────────────────────────────────────────────

    #[test]
    fn test_initial_state_is_unauthenticated() {
        let svc = make_service("token-sp", ServiceType::SharePoint);
        assert!(!svc.is_authenticated().unwrap());
    }

    #[test]
    fn test_start_login_authenticates() {
        let svc = make_service("token-sp", ServiceType::SharePoint);
        let token = svc.start_login(None).unwrap();
        assert_eq!(token.access_token, "token-sp");
        assert!(svc.is_authenticated().unwrap());
    }

    /// Dropbox with no app key written stops at `CredentialsNotConfigured` before being passed to
    /// the provider, and is dispatched to the Dropbox-specific message (#2821). The entrances of
    /// the tree and the Omnibar stop here (the menu returns earlier at the advance gatekeeper of
    /// `handle_dropbox_login`. Same shape as GD / Box).
    #[test]
    fn test_start_login_unconfigured_dropbox_returns_credentials_not_configured() {
        let svc = AuthService::new(
            Arc::new(MockProvider::new("token-db")),
            Arc::new(MockStorage::default()),
            AuthConfig::from_dropbox_config(&None),
        );
        assert!(!svc.credentials_ready());
        match svc.start_login(None) {
            Err(err @ AppError::CredentialsNotConfigured(_)) => assert_eq!(
                err.message_key(),
                "error-credentials-not-configured-dropbox",
                "if the service name on the creating side drifts from the dispatch criterion, it falls to the common message (guiding to client_secret)"
            ),
            other => panic!("unconfigured Dropbox should be CredentialsNotConfigured: {other:?}"),
        }
        assert!(!svc.is_authenticated().unwrap());
    }

    #[test]
    fn test_logout_clears_authentication() {
        let svc = Arc::new(make_service("token-sp", ServiceType::SharePoint));
        svc.start_login(None).unwrap();
        assert!(svc.is_authenticated().unwrap());
        svc.logout().unwrap().unwrap().join().unwrap();
        assert!(!svc.is_authenticated().unwrap());
    }

    /// **After sign-out, the service is unreachable even from a cloud FS that was already created**
    /// (#1593).
    ///
    /// Cloud FSs do not implement [`FileSystem::retire`](crate::domain::FileSystem::retire). This
    /// is the reason it is not implemented: what holds the credentials is not the FS but the shared
    /// `AuthService`, so once `logout()` erases the token, tabs and running jobs still holding the
    /// old `Arc` also stop **at the moment they take out the token**. This single point is what
    /// differs from the connection FSs (where the credentials are inside the client / pool), so the
    /// reason is pinned by the test.
    ///
    /// What is checked here is not `is_authenticated()` but taking out the token. Displaying the
    /// authentication state and obtaining the value actually put on a request are separate
    /// functions, and if the latter passes, communication is possible.
    #[test]
    fn cloud_logged_out_filesystem_cannot_reach_the_service() {
        let auth = Arc::new(make_service("token-sp", ServiceType::SharePoint));
        auth.start_login(None).unwrap();
        // What the FS holds is this `Arc`. The handle itself stays alive even after sign-out.
        let held_by_a_tab = auth.clone();
        assert!(held_by_a_tab.get_access_token().is_ok());

        auth.logout().unwrap().unwrap().join().unwrap();

        assert!(
            matches!(
                held_by_a_tab.get_access_token(),
                Err(AppError::AuthenticationError(_))
            ),
            "after sign-out, the token must not be obtainable from the old handle"
        );
    }

    // ──────────────────────────────────────────────────
    // Multiple coexisting instances test (Issue #50)
    // ──────────────────────────────────────────────────

    #[test]
    fn test_two_instances_are_independent_after_login() {
        let sp_svc = make_service("token-sharepoint", ServiceType::SharePoint);
        let od_svc = make_service("token-onedrive", ServiceType::OneDriveBusiness);

        // Sign in to SharePoint only
        sp_svc.start_login(None).unwrap();

        assert!(
            sp_svc.is_authenticated().unwrap(),
            "SharePoint should be authenticated"
        );
        assert!(
            !od_svc.is_authenticated().unwrap(),
            "OneDrive should remain unauthenticated"
        );
    }

    #[test]
    fn test_logout_of_one_does_not_affect_other() {
        let sp_svc = Arc::new(make_service("token-sharepoint", ServiceType::SharePoint));
        let od_svc = make_service("token-onedrive", ServiceType::OneDriveBusiness);

        sp_svc.start_login(None).unwrap();
        od_svc.start_login(None).unwrap();

        // Sign out of SharePoint only
        sp_svc.logout().unwrap().unwrap().join().unwrap();

        assert!(
            !sp_svc.is_authenticated().unwrap(),
            "SharePoint should be signed out"
        );
        assert!(
            od_svc.is_authenticated().unwrap(),
            "OneDrive should remain authenticated"
        );
    }

    #[test]
    fn test_each_instance_returns_own_access_token() {
        let sp_svc = make_service("token-sharepoint", ServiceType::SharePoint);
        let od_svc = make_service("token-onedrive", ServiceType::OneDriveBusiness);

        sp_svc.start_login(None).unwrap();
        od_svc.start_login(None).unwrap();

        let sp_token = sp_svc.get_access_token().unwrap();
        let od_token = od_svc.get_access_token().unwrap();

        assert_eq!(sp_token, "token-sharepoint");
        assert_eq!(od_token, "token-onedrive");
        assert_ne!(
            sp_token, od_token,
            "the token of each instance should be independent"
        );
    }

    #[test]
    fn test_three_instances_sharepoint_onedrive_business_personal_are_independent() {
        let sp_svc = make_service("token-sp", ServiceType::SharePoint);
        let odb_svc = Arc::new(make_service("token-odb", ServiceType::OneDriveBusiness));
        let odp_svc = make_service("token-odp", ServiceType::OneDrivePersonal);

        sp_svc.start_login(None).unwrap();
        odb_svc.start_login(None).unwrap();
        odp_svc.start_login(None).unwrap();

        assert_eq!(sp_svc.get_access_token().unwrap(), "token-sp");
        assert_eq!(odb_svc.get_access_token().unwrap(), "token-odb");
        assert_eq!(odp_svc.get_access_token().unwrap(), "token-odp");

        // Signing out of OneDrive Business does not affect the others
        odb_svc.logout().unwrap().unwrap().join().unwrap();
        assert!(sp_svc.is_authenticated().unwrap());
        assert!(!odb_svc.is_authenticated().unwrap());
        assert!(odp_svc.is_authenticated().unwrap());
    }

    // ──────────────────────────────────────────────────
    // OneDrive Business / Personal independence test (Issue #73)
    // ──────────────────────────────────────────────────

    #[test]
    fn test_onedrive_business_token_independent() {
        // Signing in to Business does not affect Personal
        let business_svc = make_service("odb-token", ServiceType::OneDriveBusiness);
        let personal_svc = make_service("odp-token", ServiceType::OneDrivePersonal);

        business_svc.start_login(None).unwrap();

        assert!(
            business_svc.is_authenticated().unwrap(),
            "Business should be authenticated"
        );
        assert!(
            !personal_svc.is_authenticated().unwrap(),
            "Personal should remain unauthenticated"
        );
        assert_eq!(business_svc.get_access_token().unwrap(), "odb-token");
        assert!(
            personal_svc.get_access_token().is_err(),
            "Personal is unauthenticated, so an error should be returned"
        );
    }

    #[test]
    fn test_onedrive_personal_token_independent() {
        // Signing in to Personal does not affect Business
        let business_svc = make_service("odb-token", ServiceType::OneDriveBusiness);
        let personal_svc = make_service("odp-token", ServiceType::OneDrivePersonal);

        personal_svc.start_login(None).unwrap();

        assert!(
            !business_svc.is_authenticated().unwrap(),
            "Business should remain unauthenticated"
        );
        assert!(
            personal_svc.is_authenticated().unwrap(),
            "Personal should be authenticated"
        );
        assert_eq!(personal_svc.get_access_token().unwrap(), "odp-token");
        assert!(
            business_svc.get_access_token().is_err(),
            "Business is unauthenticated, so an error should be returned"
        );
    }

    #[test]
    fn test_sharepoint_token_not_interfere_onedrive() {
        // Signing in to SharePoint does not affect the OneDrive family
        let sp_svc = make_service("sp-token", ServiceType::SharePoint);
        let odb_svc = make_service("odb-token", ServiceType::OneDriveBusiness);
        let odp_svc = make_service("odp-token", ServiceType::OneDrivePersonal);

        sp_svc.start_login(None).unwrap();

        assert!(
            sp_svc.is_authenticated().unwrap(),
            "SharePoint should be authenticated"
        );
        assert!(
            !odb_svc.is_authenticated().unwrap(),
            "OneDrive Business should remain unauthenticated"
        );
        assert!(
            !odp_svc.is_authenticated().unwrap(),
            "OneDrive Personal should remain unauthenticated"
        );
    }

    // ──────────────────────────────────────────────────
    // Token refresh test (Issue #73)
    // ──────────────────────────────────────────────────

    /// A provider that returns a token needing a refresh at sign-in (its expiry is near),
    /// and returns a new token at refresh
    struct MockRefreshProvider {
        login_token: AuthToken,
        refreshed_token: AuthToken,
    }

    impl MockRefreshProvider {
        /// When near_expiry is true, the expiry is set to 5 minutes later (refresh margin 10
        /// minutes > 5 minutes)
        fn new(login_at: &str, refresh_at: &str, near_expiry: bool) -> Self {
            let login_expiry = if near_expiry {
                Some(SystemTime::now() + Duration::from_secs(300)) // 5 minutes later (within the margin)
            } else {
                Some(SystemTime::now() + Duration::from_secs(3600)) // 1 hour later
            };
            Self {
                login_token: AuthToken {
                    access_token: login_at.to_string(),
                    refresh_token: Some("rt-value".to_string()),
                    expires_at: login_expiry,
                    user_display_name: None,
                    user_email: None,
                    organization_name: None,
                },
                refreshed_token: AuthToken {
                    access_token: refresh_at.to_string(),
                    refresh_token: Some("rt-value-new".to_string()),
                    expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
                    user_display_name: None,
                    user_email: None,
                    organization_name: None,
                },
            }
        }
    }

    impl AuthTokenProvider for MockRefreshProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(self.login_token.clone())
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, RefreshError> {
            Ok(self.refreshed_token.clone())
        }
    }

    fn make_service_with_refresh(
        login_token: &str,
        refresh_token: &str,
        service_type: ServiceType,
    ) -> AuthService {
        let config = AuthConfig {
            client_id: "test-client".to_string(),
            client_secret: None,
            tenant_id: "test-tenant".to_string(),
            scopes: vec![],
            service_type,
        };
        AuthService::new(
            Arc::new(MockRefreshProvider::new(login_token, refresh_token, true)),
            Arc::new(MockStorage::default()),
            config,
        )
    }

    #[test]
    fn test_token_refresh_business() {
        // When the Business token is near expiry, get_access_token() performs the refresh
        let svc = make_service_with_refresh(
            "initial-odb",
            "refreshed-odb",
            ServiceType::OneDriveBusiness,
        );
        svc.start_login(None).unwrap();

        // The token after sign-in is within the refresh margin (expires in 5 minutes)
        // get_access_token() attempts a refresh and returns the new token
        let token = svc.get_access_token().unwrap();
        assert_eq!(
            token, "refreshed-odb",
            "after refreshing the Business token, the new token should be returned"
        );
    }

    #[test]
    fn test_token_refresh_personal() {
        // When the Personal token is near expiry, get_access_token() performs the refresh
        let svc = make_service_with_refresh(
            "initial-odp",
            "refreshed-odp",
            ServiceType::OneDrivePersonal,
        );
        svc.start_login(None).unwrap();

        let token = svc.get_access_token().unwrap();
        assert_eq!(
            token, "refreshed-odp",
            "after refreshing the Personal token, the new token should be returned"
        );
    }

    #[test]
    fn test_is_authenticated_after_refresh() {
        // After try_background_refresh(), is_authenticated() returns true
        let svc = make_service_with_refresh("initial", "refreshed", ServiceType::OneDriveBusiness);
        svc.start_login(None).unwrap();

        // It is authenticated before the refresh too (but the token is within the refresh margin)
        assert!(
            svc.is_authenticated().unwrap(),
            "it should be authenticated after sign-in"
        );

        // Run the background refresh
        let refreshed = svc.try_background_refresh().unwrap();
        assert!(refreshed, "a refresh should be performed");

        // It remains authenticated after the refresh
        assert!(
            svc.is_authenticated().unwrap(),
            "is_authenticated() should return true even after the refresh"
        );
        assert_eq!(
            svc.get_access_token().unwrap(),
            "refreshed",
            "a new token should be returned after the refresh"
        );
    }

    // ──────────────────────────────────────────────────
    // get_access_token() / try_background_refresh() detailed tests (Issue #283)
    // ──────────────────────────────────────────────────

    /// A provider that tracks the number of refresh() calls
    struct MockCountingProvider {
        login_token: AuthToken,
        refreshed_token: AuthToken,
        refresh_count: Arc<Mutex<usize>>,
        refresh_delay_ms: u64,
    }

    impl MockCountingProvider {
        fn new_with_count(
            login_at: &str,
            refresh_at: &str,
            login_expires_in_secs: u64,
            refresh_delay_ms: u64,
        ) -> (Self, Arc<Mutex<usize>>) {
            let count = Arc::new(Mutex::new(0usize));
            let provider = Self {
                login_token: AuthToken {
                    access_token: login_at.to_string(),
                    refresh_token: Some("rt".to_string()),
                    expires_at: Some(
                        SystemTime::now() + Duration::from_secs(login_expires_in_secs),
                    ),
                    user_display_name: None,
                    user_email: None,
                    organization_name: None,
                },
                refreshed_token: AuthToken {
                    access_token: refresh_at.to_string(),
                    refresh_token: Some("rt-new".to_string()),
                    expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
                    user_display_name: None,
                    user_email: None,
                    organization_name: None,
                },
                refresh_count: count.clone(),
                refresh_delay_ms,
            };
            (provider, count)
        }
    }

    impl AuthTokenProvider for MockCountingProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(self.login_token.clone())
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, RefreshError> {
            if self.refresh_delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(self.refresh_delay_ms));
            }
            *self.refresh_count.lock().unwrap() += 1;
            Ok(self.refreshed_token.clone())
        }
    }

    /// A provider that returns a token whose refresh_token is None (expires in 5 minutes)
    pub(super) struct MockNoRefreshTokenProvider {
        /// Whether the token it signs in with has already expired (else it expires in 5 minutes).
        pub(super) expired: bool,
    }

    impl AuthTokenProvider for MockNoRefreshTokenProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(AuthToken {
                access_token: "token".to_string(),
                refresh_token: None,
                // needs_refresh()=true either way
                expires_at: Some(if self.expired {
                    SystemTime::now() - Duration::from_secs(1)
                } else {
                    SystemTime::now() + Duration::from_secs(300)
                }),
                user_display_name: None,
                user_email: None,
                organization_name: None,
            })
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, RefreshError> {
            unreachable!("refresh_token is None, so this must not be called")
        }
    }

    /// A storage whose first save() succeeds and whose second and later calls fail
    struct MockStorageFailsAfterFirst {
        save_count: Mutex<usize>,
        stored: Mutex<Option<AuthToken>>,
    }

    impl MockStorageFailsAfterFirst {
        fn new() -> Self {
            Self {
                save_count: Mutex::new(0),
                stored: Mutex::new(None),
            }
        }
    }

    impl TokenStorage for MockStorageFailsAfterFirst {
        fn save(&self, token: &AuthToken) -> Result<(), AppError> {
            let mut count = self.save_count.lock().unwrap();
            *count += 1;
            if *count == 1 {
                *self.stored.lock().unwrap() = Some(token.clone());
                Ok(())
            } else {
                Err(AppError::InternalError("storage failure".into()))
            }
        }

        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self.stored.lock().unwrap().clone())
        }

        fn clear(&self) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = None;
            Ok(())
        }
    }

    fn make_counting_service(
        login_at: &str,
        refresh_at: &str,
        expires_in_secs: u64,
        delay_ms: u64,
    ) -> (AuthService, Arc<Mutex<usize>>) {
        let (provider, count) =
            MockCountingProvider::new_with_count(login_at, refresh_at, expires_in_secs, delay_ms);
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = AuthService::new(Arc::new(provider), Arc::new(MockStorage::default()), config);
        (svc, count)
    }

    #[test]
    fn test_get_access_token_valid_token_no_refresh_triggered() {
        // Expires in 1 hour -> needs_refresh()=false -> refresh() is not called
        let (svc, refresh_count) = make_counting_service("login-token", "refreshed-token", 3600, 0);
        svc.start_login(None).unwrap();

        let token = svc.get_access_token().unwrap();

        assert_eq!(token, "login-token");
        assert_eq!(
            *refresh_count.lock().unwrap(),
            0,
            "refresh() must not be called when there is a valid token"
        );
    }

    /// A session signed in with a token that has no refresh token (it expires in 5 minutes), its
    /// storage, and the count of its session-lost announcements (#3187).
    fn unrenewable_session() -> (AuthService, Arc<MockStorage>, Arc<Mutex<usize>>) {
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::PCloud,
        };
        let storage = Arc::new(MockStorage::default());
        let svc = AuthService::new(
            Arc::new(MockNoRefreshTokenProvider { expired: false }),
            Arc::clone(&storage) as Arc<dyn TokenStorage>,
            config,
        );
        svc.start_login(None).unwrap();
        let count = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&count);
        svc.set_session_lost_listener(Box::new(move |_| *counted.lock().unwrap() += 1));
        (svc, storage, count)
    }

    fn stored_access_token(storage: &MockStorage) -> Option<String> {
        storage.load().unwrap().map(|t| t.access_token)
    }

    /// **A forced refresh of a token without a refresh token drops it and announces the loss
    /// once** (#3187). It only returned `no-refresh-token` before: the server had refused the
    /// token (a 401), nothing could renew it, and the service still read "connected" while every
    /// operation failed. The storage is cleared too, or the next startup restores the dead token.
    #[test]
    fn force_refresh_without_refresh_token_drops_it_and_announces_once() {
        let (svc, storage, losses) = unrenewable_session();

        match svc.force_refresh_current() {
            Err(AppError::AuthenticationError(detail)) => {
                assert_eq!(detail, ErrorDetail::key("error-detail-no-refresh-token"))
            }
            other => panic!("expected the no-refresh-token error, got {other:?}"),
        }
        assert_eq!(*losses.lock().unwrap(), 1);
        assert!(!svc.is_authenticated().unwrap());
        assert_eq!(stored_access_token(&storage), None);

        assert!(svc.force_refresh_current().is_err());
        assert_eq!(
            *losses.lock().unwrap(),
            1,
            "announced again with no session"
        );
    }

    /// **A 401 for a token a new sign-in has replaced drops nothing** (#3187 review): the
    /// forced refresh is told the token the refused request carried, and the session signed in
    /// meanwhile — itself without a refresh token — is handed back for the retry. Deciding on
    /// the token held now dropped that live sign-in from memory and storage.
    #[test]
    fn force_refresh_keeps_a_sign_in_that_replaced_the_refused_token() {
        let (svc, storage, losses) = unrenewable_session();

        assert_eq!(
            svc.force_refresh("token-the-refused-request-carried")
                .unwrap(),
            "token"
        );

        assert_eq!(*losses.lock().unwrap(), 0);
        assert!(svc.is_authenticated().unwrap());
        assert_eq!(stored_access_token(&storage).as_deref(), Some("token"));
    }

    /// **A refused token without a refresh token is dropped and announced once, however many
    /// operations hit the refusal** (#3187): the second finds it gone.
    #[test]
    fn reject_unrenewable_drops_and_announces_once() {
        let (svc, storage, losses) = unrenewable_session();

        assert!(svc.reject_unrenewable("token"));
        assert!(!svc.reject_unrenewable("token"));

        assert_eq!(*losses.lock().unwrap(), 1);
        assert!(!svc.is_authenticated().unwrap());
        assert_eq!(stored_access_token(&storage), None);
    }

    /// **A refusal of a token the session has moved past drops nothing** (#3187): a new sign-in
    /// landed while the refused request was on the network, and dropping it would sign the user
    /// out of a working session.
    #[test]
    fn reject_unrenewable_keeps_a_token_signed_in_meanwhile() {
        let (svc, storage, losses) = unrenewable_session();

        assert!(!svc.reject_unrenewable("token-of-the-previous-sign-in"));

        assert_eq!(*losses.lock().unwrap(), 0);
        assert!(svc.is_authenticated().unwrap());
        assert_eq!(stored_access_token(&storage).as_deref(), Some("token"));
    }

    /// **The storage is cleared only while it holds the refused token** (#3187): it is shared by
    /// every instance, and another one may have stored a new sign-in meanwhile.
    #[test]
    fn reject_unrenewable_keeps_a_token_another_instance_stored() {
        let (svc, storage, losses) = unrenewable_session();
        let mut other = storage.load().unwrap().unwrap();
        other.access_token = "stored-by-another-instance".to_string();
        storage.save(&other).unwrap();

        assert!(svc.reject_unrenewable("token"));

        assert_eq!(*losses.lock().unwrap(), 1);
        assert!(!svc.is_authenticated().unwrap());
        assert_eq!(
            stored_access_token(&storage).as_deref(),
            Some("stored-by-another-instance")
        );
    }

    /// **A token with a refresh token is not dropped by a refusal** (#3187): its refresh decides
    /// whether the session is over.
    #[test]
    fn reject_unrenewable_keeps_a_token_with_refresh_token() {
        let svc = make_service("at", ServiceType::Dropbox);
        svc.start_login(None).unwrap();
        let losses = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&losses);
        svc.set_session_lost_listener(Box::new(move |_| *counted.lock().unwrap() += 1));

        assert!(!svc.reject_unrenewable("at"));

        assert_eq!(*losses.lock().unwrap(), 0);
        assert!(svc.is_authenticated().unwrap());
    }

    /// Signs in with [`MockNoRefreshTokenProvider`] and counts the session-lost announcements.
    fn signed_in_without_refresh_token(expired: bool) -> (AuthService, Arc<Mutex<usize>>) {
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = AuthService::new(
            Arc::new(MockNoRefreshTokenProvider { expired }),
            Arc::new(MockStorage::default()),
            config,
        );
        svc.start_login(None).unwrap();
        let count = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&count);
        svc.set_session_lost_listener(Box::new(move |_| *counted.lock().unwrap() += 1));
        (svc, count)
    }

    /// **A token without a refresh token is handed out until it expires** (#3162). Refused once
    /// it was within the 10-minute refresh margin, every operation failed with "not signed in"
    /// for those 10 minutes while the token still worked and the status icon read "connected".
    #[test]
    fn get_access_token_without_refresh_token_returns_it_until_expiry() {
        let (svc, losses) = signed_in_without_refresh_token(false);

        assert_eq!(svc.get_access_token().unwrap(), "token");
        assert_eq!(*losses.lock().unwrap(), 0);
        assert!(svc.is_authenticated().unwrap());
    }

    /// **Once a token without a refresh token has expired, the on-demand route drops it and
    /// announces the loss once** (#3162). Kept instead, the windows kept showing the service as
    /// connected until the background refresh noticed; announced on every call, each operation
    /// would tear the windows' file systems down again.
    #[test]
    fn get_access_token_without_refresh_token_drops_and_announces_once_at_expiry() {
        let (svc, losses) = signed_in_without_refresh_token(true);

        match svc.get_access_token() {
            Err(AppError::AuthenticationError(detail)) => {
                assert_eq!(detail, ErrorDetail::key("error-detail-no-refresh-token"))
            }
            other => panic!("expected the lapsed-token error, got {other:?}"),
        }
        assert_eq!(*losses.lock().unwrap(), 1);
        assert!(!svc.is_authenticated().unwrap());

        assert!(matches!(
            svc.get_access_token(),
            Err(AppError::AuthenticationError(_))
        ));
        assert_eq!(
            *losses.lock().unwrap(),
            1,
            "announced again on a plain not-signed-in"
        );
    }

    /// **A lapsed token is reported by whichever route drops it first, and only by it** (#3162).
    /// The background refresh reports its drop through `TokenRefreshFailed`, the on-demand route
    /// through the listener; both reporting it would tear the windows down twice.
    #[test]
    fn lapsed_token_is_reported_by_one_route_only() {
        // Background first: the operation that follows announces nothing.
        let (svc, losses) = signed_in_without_refresh_token(true);
        assert!(svc.try_background_refresh().is_err());
        assert!(svc.get_access_token().is_err());
        assert_eq!(*losses.lock().unwrap(), 0);

        // On demand first: announced once, and the next background tick reports nothing.
        let (svc, losses) = signed_in_without_refresh_token(true);
        assert!(svc.get_access_token().is_err());
        assert_eq!(*losses.lock().unwrap(), 1);
        assert!(matches!(svc.try_background_refresh(), Ok(false)));
    }

    #[test]
    fn test_get_access_token_concurrent_calls_no_double_refresh() {
        // Expires in 5 minutes (needs_refresh()=true), refresh() has a 50ms delay
        // get_access_token() refreshes while holding the Mutex, so subsequent threads are blocked
        // and, after completion, get a valid token -> refresh() runs only once
        let (provider, refresh_count) =
            MockCountingProvider::new_with_count("login-token", "refreshed-token", 300, 50);
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = Arc::new(AuthService::new(
            Arc::new(provider),
            Arc::new(MockStorage::default()),
            config,
        ));
        svc.start_login(None).unwrap();

        let handles: Vec<_> = (0..5)
            .map(|_| {
                let svc = Arc::clone(&svc);
                std::thread::spawn(move || svc.get_access_token())
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        for result in &results {
            assert_eq!(
                result.as_ref().unwrap(),
                "refreshed-token",
                "all threads should receive the new token"
            );
        }
        assert_eq!(
            *refresh_count.lock().unwrap(),
            1,
            "the refresh should run only once (no double refresh)"
        );
    }

    #[test]
    fn test_get_access_token_storage_failure_still_updates_memory() {
        // Even if saving to the storage fails, the in-memory token is updated
        // The 1st save of start_login() succeeds, and the save inside get_access_token() fails
        let (provider, _) =
            MockCountingProvider::new_with_count("login-token", "refreshed-token", 300, 0);
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = AuthService::new(
            Arc::new(provider),
            Arc::new(MockStorageFailsAfterFirst::new()),
            config,
        );
        svc.start_login(None).unwrap();

        // storage.save() fails but get_access_token() returns the new token
        let token = svc.get_access_token().unwrap();
        assert_eq!(
            token, "refreshed-token",
            "the new token should be returned even if saving to the storage fails"
        );

        // The in-memory token is updated, so the next call also returns the new token
        let token2 = svc.get_access_token().unwrap();
        assert_eq!(
            token2, "refreshed-token",
            "the in-memory token should be updated"
        );
    }

    /// **A token without a refresh token is reported once, when it expires** (#3142). The refresh
    /// timer is no longer stopped by the failure handling, so an `Err` that kept the token would
    /// be posted again on every tick (an error log and a session-lost announcement every 5
    /// minutes); and an `Err` before the expiry would drop a session that still works.
    #[test]
    fn test_try_background_refresh_no_refresh_token_reports_once_at_expiry() {
        let make = |expired| {
            let config = AuthConfig {
                client_id: "c".to_string(),
                client_secret: None,
                tenant_id: "t".to_string(),
                scopes: vec![],
                service_type: ServiceType::SharePoint,
            };
            let svc = AuthService::new(
                Arc::new(MockNoRefreshTokenProvider { expired }),
                Arc::new(MockStorage::default()),
                config,
            );
            svc.start_login(None).unwrap();
            svc
        };

        // Within the refresh margin but not expired: kept, nothing reported.
        let svc = make(false);
        assert!(matches!(svc.try_background_refresh(), Ok(false)));
        assert!(
            svc.is_authenticated().unwrap(),
            "a working session was dropped"
        );

        // Expired: dropped and reported, and the next tick finds nothing to report.
        let svc = make(true);
        assert!(
            matches!(
                svc.try_background_refresh(),
                Err(AppError::AuthenticationError(_))
            ),
            "AuthenticationError should be returned when the token expired without a refresh token"
        );
        assert!(matches!(svc.try_background_refresh(), Ok(false)));
    }

    /// **A background refresh without a session does nothing** (#3142). The refresh timer ticks
    /// for every service on every window from its creation, signed in or not; an error here would
    /// run the failure handling (an error log, the cleared file system, the announcement to the
    /// other windows) for every signed-out service on every tick.
    #[test]
    fn background_refresh_without_a_session_does_nothing() {
        let svc = Arc::new(make_service("unused", ServiceType::SharePoint));
        assert!(!svc.is_authenticated().unwrap());

        assert!(matches!(svc.try_background_refresh(), Ok(false)));

        // The same after a sign-out.
        svc.start_login(None).unwrap();
        svc.logout().unwrap().unwrap().join().unwrap();
        assert!(matches!(svc.try_background_refresh(), Ok(false)));
    }

    #[test]
    fn test_storage_of_two_instances_is_separate() {
        let sp_storage = Arc::new(MockStorage::default());
        let od_storage = Arc::new(MockStorage::default());

        let sp_config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let od_config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDriveBusiness,
        };

        let sp_svc = AuthService::new(
            Arc::new(MockProvider::new("sp-token")),
            sp_storage.clone(),
            sp_config,
        );
        let od_svc = AuthService::new(
            Arc::new(MockProvider::new("od-token")),
            od_storage.clone(),
            od_config,
        );

        sp_svc.start_login(None).unwrap();

        // Saved only in the SharePoint storage
        assert!(
            sp_storage.load().unwrap().is_some(),
            "it should be saved in the SP storage"
        );
        assert!(
            od_storage.load().unwrap().is_none(),
            "the OD storage should remain empty"
        );

        od_svc.start_login(None).unwrap();

        // Saved independently in both storages
        assert_eq!(sp_storage.load().unwrap().unwrap().access_token, "sp-token");
        assert_eq!(od_storage.load().unwrap().unwrap().access_token, "od-token");
    }

    // ─── #3151: an on-demand refresh failure announces the lost session ───

    /// Logs in with a token due for a refresh; its refresh fails when `fails` is set.
    struct MockFailingRefreshProvider {
        fails: bool,
    }

    impl AuthTokenProvider for MockFailingRefreshProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(AuthToken {
                access_token: "login-at".to_string(),
                refresh_token: Some("rt".to_string()),
                // Within the 10-minute margin: `get_access_token` refreshes.
                expires_at: Some(SystemTime::now() + Duration::from_secs(300)),
                user_display_name: None,
                user_email: None,
                organization_name: None,
            })
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, RefreshError> {
            if self.fails {
                return Err(RefreshError::Rejected(AppError::AuthenticationError(
                    ErrorDetail::key("error-detail-token-refresh-failed"),
                )));
            }
            Ok(AuthToken {
                access_token: "refreshed-at".to_string(),
                refresh_token: Some("rt2".to_string()),
                expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
                user_display_name: None,
                user_email: None,
                organization_name: None,
            })
        }
    }

    /// A signed-in service whose refresh fails (or not), with no listener yet.
    fn signed_in_service(fails: bool) -> Arc<AuthService> {
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = Arc::new(AuthService::new(
            Arc::new(MockFailingRefreshProvider { fails }),
            Arc::new(MockStorage::default()),
            config,
        ));
        svc.start_login(None).unwrap();
        svc
    }

    /// [`signed_in_service`] with a listener that counts the announcements.
    fn signed_in_service_counting_losses(fails: bool) -> (Arc<AuthService>, Arc<Mutex<usize>>) {
        let svc = signed_in_service(fails);
        let count = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&count);
        svc.set_session_lost_listener(Box::new(move |_| *counted.lock().unwrap() += 1));
        (svc, count)
    }

    /// **A failed `get_access_token` refresh announces the lost session once** (#3151). Without
    /// it nothing tells the UI and every window keeps the service's icon lit. The next call finds
    /// no token and is a plain "not signed in", which must not announce it again.
    #[test]
    fn get_access_token_refresh_failure_notifies_session_lost() {
        let (svc, count) = signed_in_service_counting_losses(true);

        assert!(svc.get_access_token().is_err());
        assert_eq!(*count.lock().unwrap(), 1);

        assert!(svc.get_access_token().is_err());
        assert_eq!(
            *count.lock().unwrap(),
            1,
            "announced again on a plain not-signed-in"
        );
    }

    /// **A failed `force_refresh` (the 401 retry) announces the lost session once** (#3151).
    #[test]
    fn force_refresh_failure_notifies_session_lost() {
        let (svc, count) = signed_in_service_counting_losses(true);

        assert!(svc.force_refresh_current().is_err());
        assert_eq!(*count.lock().unwrap(), 1);

        assert!(svc.force_refresh_current().is_err());
        assert_eq!(
            *count.lock().unwrap(),
            1,
            "announced again on a plain not-signed-in"
        );
    }

    /// **The listener runs after the token lock is released and sees the dropped token**
    /// (#3151). Called with the lock held, a listener that reads the service (the status icons
    /// do) would deadlock; called before the token is dropped, it would read "connected". The
    /// call runs on a thread with a deadline, so a deadlock fails instead of hanging the run.
    #[test]
    fn session_lost_listener_runs_after_the_token_lock_is_released() {
        for route in ["get_access_token", "force_refresh"] {
            let svc = signed_in_service(true);
            let seen = Arc::new(Mutex::new(Vec::new()));
            let weak = Arc::downgrade(&svc);
            let record = Arc::clone(&seen);
            svc.set_session_lost_listener(Box::new(move |_| {
                let svc = weak.upgrade().unwrap();
                record.lock().unwrap().push(svc.is_authenticated().unwrap());
            }));

            let (tx, rx) = std::sync::mpsc::channel();
            let worker = Arc::clone(&svc);
            std::thread::spawn(move || {
                let result = match route {
                    "get_access_token" => worker.get_access_token(),
                    _ => worker.force_refresh_current(),
                };
                let _ = tx.send(result.is_err());
            });
            let failed = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .unwrap_or_else(|_| panic!("{route}: deadlocked calling the listener"));

            assert!(failed, "{route}");
            assert_eq!(*seen.lock().unwrap(), vec![false], "{route}");
        }
    }

    /// Signs in with a new access token on every login; its refresh first signs the service in
    /// again (standing in for a concurrent refresh or a new sign-in that lands while this one is
    /// on the network) and then fails.
    struct MockSignInDuringRefreshProvider {
        service: OnceLock<std::sync::Weak<AuthService>>,
        logins: Mutex<usize>,
    }

    impl AuthTokenProvider for MockSignInDuringRefreshProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            let mut logins = self.logins.lock().unwrap();
            *logins += 1;
            // The first session is due for a refresh (so the background route refreshes it); the
            // ones signed in meanwhile are not.
            let lifetime = if *logins == 1 { 300 } else { 3600 };
            Ok(AuthToken {
                access_token: format!("at-{logins}"),
                refresh_token: Some("rt".to_string()),
                expires_at: Some(SystemTime::now() + Duration::from_secs(lifetime)),
                user_display_name: None,
                user_email: None,
                organization_name: None,
            })
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, RefreshError> {
            let svc = self.service.get().and_then(|weak| weak.upgrade()).unwrap();
            svc.start_login(None).unwrap();
            Err(RefreshError::Rejected(AppError::AuthenticationError(
                ErrorDetail::key("error-detail-token-refresh-failed"),
            )))
        }
    }

    /// **A refresh that fails after a new token was stored leaves that token alone and reports
    /// nothing** (#3151 self-review and review). Dropping it would sign out a live session, and
    /// reporting the failure — the listener for `force_refresh`, an `Err` for the background
    /// route, whose caller posts `TokenRefreshFailed` — would clear the windows' file system
    /// while the icons still read "connected". The new token keeps the old
    /// refresh token on purpose: some providers do not rotate it, so it cannot tell the sessions
    /// apart.
    #[test]
    fn a_failed_refresh_keeps_a_token_stored_meanwhile() {
        type Route = fn(&AuthService) -> Result<(), AppError>;
        let routes: [(&str, Route); 2] = [
            ("force_refresh", |svc| {
                svc.force_refresh_current().map(|_| ())
            }),
            ("try_background_refresh", |svc| {
                svc.try_background_refresh().map(|_| ())
            }),
        ];
        for (route, run) in routes {
            let provider = Arc::new(MockSignInDuringRefreshProvider {
                service: OnceLock::new(),
                logins: Mutex::new(0),
            });
            let config = AuthConfig {
                client_id: "c".to_string(),
                client_secret: None,
                tenant_id: "t".to_string(),
                scopes: vec![],
                service_type: ServiceType::SharePoint,
            };
            let svc = Arc::new(AuthService::new(
                Arc::clone(&provider) as Arc<dyn AuthTokenProvider>,
                Arc::new(MockStorage::default()),
                config,
            ));
            provider.service.set(Arc::downgrade(&svc)).unwrap();
            svc.start_login(None).unwrap();
            let count = Arc::new(Mutex::new(0usize));
            let counted = Arc::clone(&count);
            svc.set_session_lost_listener(Box::new(move |_| *counted.lock().unwrap() += 1));

            let result = run(&svc);

            assert_eq!(
                *provider.logins.lock().unwrap(),
                2,
                "{route}: no refresh ran"
            );
            assert!(
                svc.is_authenticated().unwrap(),
                "{route}: the new session was dropped"
            );
            assert_eq!(svc.get_access_token().unwrap(), "at-2", "{route}");
            assert_eq!(*count.lock().unwrap(), 0, "{route}: announced a loss");
            if route == "try_background_refresh" {
                assert!(result.is_ok(), "{route}: reported a stale failure");
            }
        }
    }

    /// **A background refresh started while another is on the network skips** (#3142). The
    /// primary window can close during its refresh and the promoted window tick meanwhile; a
    /// second request with the same single-use refresh token would fail and, coming back first,
    /// drop the session. The provider here fails every refresh after the first, so a second
    /// refresh that were sent would return an error instead of `Ok(false)`.
    #[test]
    fn a_background_refresh_skips_while_another_is_running() {
        let provider = Arc::new(MockLateSuccessProvider {
            service: OnceLock::new(),
            refreshes: Mutex::new(0),
            meanwhile: |svc| {
                assert!(
                    matches!(svc.try_background_refresh(), Ok(false)),
                    "a second background refresh was sent during the first"
                );
            },
        });
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = Arc::new(AuthService::new(
            Arc::clone(&provider) as Arc<dyn AuthTokenProvider>,
            Arc::new(MockStorage::default()),
            config,
        ));
        provider.service.set(Arc::downgrade(&svc)).unwrap();
        svc.start_login(None).unwrap();

        assert!(matches!(svc.try_background_refresh(), Ok(true)));
        assert_eq!(*provider.refreshes.lock().unwrap(), 1);
        assert_eq!(svc.get_access_token().unwrap(), "late-at");
        // The gate is released once the refresh returns.
        assert!(svc.refresh_gate.try_lock().is_ok());
    }

    /// **A background tick skips while an on-demand refresh is on the network** (#3142 review).
    /// A file operation refreshing a restored Box session and the tick would otherwise send the
    /// same single-use refresh token; the provider here fails every refresh after the first, so a
    /// second refresh that were sent would return an error instead of `Ok(false)`.
    #[test]
    fn a_background_refresh_skips_while_an_on_demand_one_is_running() {
        let provider = Arc::new(MockLateSuccessProvider {
            service: OnceLock::new(),
            refreshes: Mutex::new(0),
            meanwhile: |svc| {
                assert!(
                    matches!(svc.try_background_refresh(), Ok(false)),
                    "a background refresh was sent during an on-demand one"
                );
            },
        });
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = Arc::new(AuthService::new(
            Arc::clone(&provider) as Arc<dyn AuthTokenProvider>,
            Arc::new(MockStorage::default()),
            config,
        ));
        provider.service.set(Arc::downgrade(&svc)).unwrap();
        svc.start_login(None).unwrap();

        assert_eq!(svc.get_access_token().unwrap(), "late-at");
        assert_eq!(*provider.refreshes.lock().unwrap(), 1);
    }

    /// Records the refresh tokens it is sent and hands out a new pair each time. Its first
    /// refresh tells `entered` and then waits for `release`, so a test can start another refresh
    /// while that one is on the network.
    struct MockBlockingRefreshProvider {
        sent: Mutex<Vec<String>>,
        entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl AuthTokenProvider for MockBlockingRefreshProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(AuthToken {
                access_token: "at-0".to_string(),
                refresh_token: Some("rt-0".to_string()),
                // Due for a refresh.
                expires_at: Some(SystemTime::now() + Duration::from_secs(300)),
                user_display_name: None,
                user_email: None,
                organization_name: None,
            })
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            refresh_token: &str,
        ) -> Result<AuthToken, RefreshError> {
            let n = {
                let mut sent = self.sent.lock().unwrap();
                sent.push(refresh_token.to_string());
                sent.len()
            };
            if let Some(entered) = self.entered.lock().unwrap().take() {
                entered.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
            }
            Ok(AuthToken {
                access_token: format!("at-{n}"),
                refresh_token: Some(format!("rt-{n}")),
                expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
                user_display_name: None,
                user_email: None,
                organization_name: None,
            })
        }
    }

    /// **An on-demand or forced refresh that starts while another refresh is on the network waits
    /// for it and does not resend its refresh token** (#3142 review). With a single-use refresh
    /// token (Box) the resent one gets `invalid_grant`, drops the session, and the token the first
    /// refresh brings back is then not stored. Here the background refresh is held on the
    /// network while the second route starts.
    #[test]
    fn a_refresh_started_during_another_waits_and_never_resends_its_token() {
        type Route = fn(&AuthService) -> Result<String, AppError>;
        let routes: [(&str, Route); 2] = [
            ("get_access_token", |svc| svc.get_access_token()),
            ("force_refresh", |svc| svc.force_refresh_current()),
        ];
        for (route, run) in routes {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let provider = Arc::new(MockBlockingRefreshProvider {
                sent: Mutex::new(Vec::new()),
                entered: Mutex::new(Some(entered_tx)),
                release: Mutex::new(release_rx),
            });
            let config = AuthConfig {
                client_id: "c".to_string(),
                client_secret: None,
                tenant_id: "t".to_string(),
                scopes: vec![],
                service_type: ServiceType::SharePoint,
            };
            let svc = Arc::new(AuthService::new(
                Arc::clone(&provider) as Arc<dyn AuthTokenProvider>,
                Arc::new(MockStorage::default()),
                config,
            ));
            svc.start_login(None).unwrap();

            let background = {
                let svc = Arc::clone(&svc);
                std::thread::spawn(move || svc.try_background_refresh())
            };
            entered_rx.recv().unwrap(); // the background refresh is on the network
            let second = {
                let svc = Arc::clone(&svc);
                std::thread::spawn(move || run(&svc))
            };
            // Give the second route the time to reach the provider if nothing held it back. A
            // slow machine only makes this test weaker, never wrong.
            std::thread::sleep(Duration::from_millis(200));
            release_tx.send(()).unwrap();

            assert!(matches!(background.join().unwrap(), Ok(true)), "{route}");
            let second = second.join().unwrap();
            assert!(second.is_ok(), "{route}: {second:?}");
            let sent = provider.sent.lock().unwrap().clone();
            let mut unique = sent.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(
                unique.len(),
                sent.len(),
                "{route}: a refresh token was resent: {sent:?}"
            );
            assert!(
                svc.is_authenticated().unwrap(),
                "{route}: the session was dropped"
            );
        }
    }

    /// Its first refresh runs `meanwhile` on the service (another refresh landing while this one
    /// is on the network) and then succeeds; every later refresh fails.
    struct MockLateSuccessProvider {
        service: OnceLock<std::sync::Weak<AuthService>>,
        refreshes: Mutex<usize>,
        meanwhile: fn(&Arc<AuthService>),
    }

    impl AuthTokenProvider for MockLateSuccessProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(AuthToken {
                access_token: "login-at".to_string(),
                refresh_token: Some("rt".to_string()),
                // Due for a refresh, so the background route and `get_access_token` refresh.
                expires_at: Some(SystemTime::now() + Duration::from_secs(300)),
                user_display_name: None,
                user_email: None,
                organization_name: None,
            })
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, RefreshError> {
            let first = {
                let mut refreshes = self.refreshes.lock().unwrap();
                *refreshes += 1;
                *refreshes == 1
            };
            if !first {
                return Err(RefreshError::Rejected(AppError::AuthenticationError(
                    ErrorDetail::key("error-detail-token-refresh-failed"),
                )));
            }
            let svc = self.service.get().and_then(|weak| weak.upgrade()).unwrap();
            (self.meanwhile)(&svc);
            Ok(AuthToken {
                access_token: "late-at".to_string(),
                refresh_token: Some("rt2".to_string()),
                expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
                user_display_name: None,
                user_email: None,
                organization_name: None,
            })
        }
    }

    /// **A refresh that succeeds after the session was dropped does not bring it back, nor hand
    /// its token to the operation** (#3151 review, #3142 review). Since the refresh gate (#3142
    /// review) no other refresh can drop it meanwhile, but a sign-out can: the user gave the
    /// account up, and the windows have already set its tabs aside. Storing the late token would
    /// sign it back in behind their backs, and returning it from an on-demand route would let the
    /// waiting file operation act on the signed-out account. Every refresh that runs without the
    /// token lock is checked.
    #[test]
    fn a_late_refresh_success_does_not_revive_a_dropped_session() {
        type Route = fn(&AuthService) -> bool;
        // (route, run it, whether it reports success: the background one has nothing to hand
        // over, the on-demand ones must not hand over the late token)
        let routes: [(&str, Route, bool); 3] = [
            (
                "get_access_token",
                |svc| svc.get_access_token().is_ok(),
                false,
            ),
            (
                "force_refresh",
                |svc| svc.force_refresh_current().is_ok(),
                false,
            ),
            (
                "try_background_refresh",
                |svc| svc.try_background_refresh().is_ok(),
                true,
            ),
        ];
        for (route, run, succeeds) in routes {
            let provider = Arc::new(MockLateSuccessProvider {
                service: OnceLock::new(),
                refreshes: Mutex::new(0),
                meanwhile: |svc| {
                    // A sign-out while the refresh is on the network.
                    svc.logout().unwrap().unwrap().join().unwrap();
                },
            });
            let config = AuthConfig {
                client_id: "c".to_string(),
                client_secret: None,
                tenant_id: "t".to_string(),
                scopes: vec![],
                service_type: ServiceType::SharePoint,
            };
            let storage = Arc::new(MockStorage::default());
            let svc = Arc::new(AuthService::new(
                Arc::clone(&provider) as Arc<dyn AuthTokenProvider>,
                Arc::clone(&storage) as Arc<dyn TokenStorage>,
                config,
            ));
            provider.service.set(Arc::downgrade(&svc)).unwrap();
            svc.start_login(None).unwrap();
            let count = Arc::new(Mutex::new(0usize));
            let counted = Arc::clone(&count);
            svc.set_session_lost_listener(Box::new(move |_| *counted.lock().unwrap() += 1));

            assert_eq!(
                run(&svc),
                succeeds,
                "{route}: the late token was handed over after the sign-out"
            );

            assert!(!svc.is_authenticated().unwrap(), "{route}: revived");
            assert_eq!(
                *count.lock().unwrap(),
                0,
                "{route}: a sign-out is not a loss"
            );
            assert!(
                storage.load().unwrap().is_none(),
                "{route}: the late token was saved over the signed-out session"
            );
        }
    }

    /// **Neither a successful refresh nor a failed background refresh announces anything**
    /// (#3151). The background route reports its own failure (`TokenRefreshFailed`), so telling
    /// the listener too would handle the same loss twice.
    #[test]
    fn refresh_success_and_background_failure_do_not_notify() {
        let (svc, count) = signed_in_service_counting_losses(false);
        assert_eq!(svc.get_access_token().unwrap(), "refreshed-at");
        assert!(svc.force_refresh_current().is_ok());
        assert_eq!(*count.lock().unwrap(), 0, "announced a successful refresh");

        let (svc, count) = signed_in_service_counting_losses(true);
        assert!(svc.try_background_refresh().is_err());
        assert!(!svc.is_authenticated().unwrap());
        assert_eq!(*count.lock().unwrap(), 0, "announced a background failure");
    }
}

#[cfg(test)]
mod restore_tests {
    //! Session restore loads the stored token without contacting the token endpoint, and the
    //! running refreshes renew it later (#3174): a network that is down at startup neither holds
    //! the startup nor leaves the service signed out for the run.
    //!
    //! Kept apart from `tests`: these need a storage that counts `clear` calls and a provider
    //! that counts its refreshes, which none of the mocks there does.

    use super::*;
    use crate::domain::auth::ServiceType;
    use std::collections::VecDeque;
    use std::time::{Duration, SystemTime};

    /// What one refresh of [`ScriptedProvider`] does.
    #[derive(Clone, Copy)]
    enum Outcome {
        Unavailable,
        Rejected,
        Declined,
        Renewed,
    }

    /// Answers each refresh with the next scripted outcome and counts the refreshes.
    struct ScriptedProvider {
        outcomes: Mutex<VecDeque<Outcome>>,
        calls: Mutex<usize>,
    }

    impl AuthTokenProvider for ScriptedProvider {
        fn login(&self, _: &AuthConfig, _: Option<isize>) -> Result<AuthToken, AppError> {
            unreachable!("session restore does not sign in")
        }

        fn refresh(&self, _: &AuthConfig, _: &str) -> Result<AuthToken, RefreshError> {
            *self.calls.lock().unwrap() += 1;
            let outcome = self
                .outcomes
                .lock()
                .unwrap()
                .pop_front()
                .expect("more refreshes than scripted");
            match outcome {
                // The failure observed on 2026-11-21 (#3167): the request could not be sent.
                Outcome::Unavailable => {
                    Err(RefreshError::Unavailable(AppError::AuthenticationError(
                        "error sending request for url (https://oauth2.googleapis.com/token)"
                            .into(),
                    )))
                }
                Outcome::Rejected => Err(RefreshError::Rejected(AppError::AuthenticationError(
                    ErrorDetail::with_diagnostic(
                        "error-detail-sign-in-failed",
                        "\"invalid_grant\": Token has been expired or revoked.",
                    ),
                ))),
                Outcome::Declined => Err(RefreshError::Declined(AppError::AuthenticationError(
                    ErrorDetail::with_diagnostic(
                        "error-detail-sign-in-failed",
                        "\"interaction_required\"",
                    ),
                ))),
                Outcome::Renewed => Ok(token("renewed-at", Some("rt2"), 3600)),
            }
        }
    }

    /// An in-memory storage that counts its `clear` calls and keeps the sign-out record.
    #[derive(Default)]
    struct RecordingStorage {
        stored: Mutex<Option<AuthToken>>,
        clears: Mutex<usize>,
        signed_out: Mutex<Vec<String>>,
    }

    impl TokenStorage for RecordingStorage {
        fn save(&self, token: &AuthToken) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = Some(token.clone());
            Ok(())
        }

        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self.stored.lock().unwrap().clone())
        }

        fn clear(&self) -> Result<(), AppError> {
            *self.clears.lock().unwrap() += 1;
            *self.stored.lock().unwrap() = None;
            Ok(())
        }

        fn mark_signed_out(&self, access_tokens: &[String]) -> Result<(), AppError> {
            *self.signed_out.lock().unwrap() = access_tokens.to_vec();
            Ok(())
        }

        fn is_signed_out(&self, token: &AuthToken) -> bool {
            self.signed_out
                .lock()
                .unwrap()
                .contains(&token.access_token)
        }

        fn forget_sign_out(&self) {
            self.signed_out.lock().unwrap().clear();
        }
    }

    fn token(access_token: &str, refresh_token: Option<&str>, expires_in_secs: i64) -> AuthToken {
        let now = SystemTime::now();
        let magnitude = Duration::from_secs(expires_in_secs.unsigned_abs());
        AuthToken {
            access_token: access_token.to_string(),
            refresh_token: refresh_token.map(str::to_string),
            expires_at: Some(if expires_in_secs >= 0 {
                now + magnitude
            } else {
                now - magnitude
            }),
            user_display_name: None,
            user_email: None,
            organization_name: None,
        }
    }

    struct Fixture {
        svc: AuthService,
        provider: Arc<ScriptedProvider>,
        storage: Arc<RecordingStorage>,
        losses: Arc<Mutex<usize>>,
    }

    impl Fixture {
        fn refreshes(&self) -> usize {
            *self.provider.calls.lock().unwrap()
        }

        fn clears(&self) -> usize {
            *self.storage.clears.lock().unwrap()
        }

        fn stored_access_token(&self) -> Option<String> {
            self.storage.load().unwrap().map(|t| t.access_token)
        }
    }

    /// A service whose storage holds `stored` and whose refreshes answer `outcomes`, with a
    /// listener counting the announced losses. Nothing is restored yet.
    fn fixture(stored: AuthToken, outcomes: &[Outcome]) -> Fixture {
        let provider = Arc::new(ScriptedProvider {
            outcomes: Mutex::new(outcomes.iter().copied().collect()),
            calls: Mutex::new(0),
        });
        let storage = Arc::new(RecordingStorage::default());
        storage.save(&stored).unwrap();
        let svc = AuthService::new(
            provider.clone(),
            storage.clone(),
            AuthConfig {
                client_id: "test-client".to_string(),
                client_secret: None,
                tenant_id: String::new(),
                scopes: vec![],
                service_type: ServiceType::GoogleDrive,
            },
        );
        let losses = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&losses);
        svc.set_session_lost_listener(Box::new(move |_| *counted.lock().unwrap() += 1));
        Fixture {
            svc,
            provider,
            storage,
            losses,
        }
    }

    fn expired_with_refresh_token() -> AuthToken {
        token("stale-at", Some("rt"), -60)
    }

    type Route = fn(&AuthService) -> bool;

    /// The three refresh routes, each run once against a refresh that is refused, with how many
    /// losses it announces to the listener: the on-demand ones announce, the background one
    /// reports through its `Err` (`TokenRefreshFailed`) instead.
    fn refusing_routes() -> [(&'static str, Route, usize); 3] {
        [
            ("get_access_token", |svc| svc.get_access_token().is_err(), 1),
            (
                "force_refresh",
                |svc| svc.force_refresh_current().is_err(),
                1,
            ),
            ("background", |svc| svc.try_background_refresh().is_err(), 0),
        ]
    }

    /// The restore holds an expired session without a token request: one sent here ran on the
    /// main thread before the first window and waited up to the request timeout per service on a
    /// network that never answered; and returning `false` left the service signed out.
    #[test]
    fn restore_holds_expired_session_without_contacting_provider() {
        let f = fixture(expired_with_refresh_token(), &[]);

        assert!(f.svc.try_restore_session().unwrap(), "not restored");
        assert_eq!(f.refreshes(), 0, "the restore sent a token request");
        assert!(f.svc.is_authenticated().unwrap(), "shown signed out");
        assert_eq!(f.clears(), 0, "cleared the storage");
        assert_eq!(f.stored_access_token().as_deref(), Some("stale-at"));
    }

    #[test]
    fn restore_holds_valid_session_without_contacting_provider() {
        let f = fixture(token("valid-at", Some("rt"), 3600), &[]);

        assert!(f.svc.try_restore_session().unwrap());
        assert_eq!(f.refreshes(), 0);
        assert_eq!(f.svc.get_access_token().unwrap(), "valid-at");
    }

    /// The case of the issue: the network is down at startup and comes back later in the same
    /// run. The first operation fails without losing the session; the next one renews it — no
    /// restart and no new sign-in. The failure came back at once, so it is not reused (#3164).
    #[test]
    fn restored_session_recovers_after_unavailable_refresh() {
        let f = fixture(
            expired_with_refresh_token(),
            &[Outcome::Unavailable, Outcome::Renewed],
        );
        assert!(f.svc.try_restore_session().unwrap());

        assert!(f.svc.get_access_token().is_err());
        assert!(
            f.svc.is_authenticated().unwrap(),
            "a network blip signed out"
        );
        assert_eq!(f.stored_access_token().as_deref(), Some("stale-at"));
        assert_eq!(
            *f.losses.lock().unwrap(),
            0,
            "announced a network blip as lost"
        );

        assert_eq!(f.svc.get_access_token().unwrap(), "renewed-at");
        assert_eq!(f.stored_access_token().as_deref(), Some("renewed-at"));
        assert_eq!(f.refreshes(), 2);
    }

    /// The same recovery when the refresh timer is the first to try.
    #[test]
    fn restored_session_recovers_on_a_later_background_tick() {
        let f = fixture(
            expired_with_refresh_token(),
            &[Outcome::Unavailable, Outcome::Renewed],
        );
        assert!(f.svc.try_restore_session().unwrap());

        assert!(!f.svc.try_background_refresh().unwrap());
        assert!(
            f.svc.is_authenticated().unwrap(),
            "a network blip signed out"
        );
        assert_eq!(f.clears(), 0, "cleared the storage");
        assert_eq!(f.stored_access_token().as_deref(), Some("stale-at"));

        assert!(
            f.svc.try_background_refresh().unwrap(),
            "the next tick did not renew"
        );
        assert_eq!(f.svc.get_access_token().unwrap(), "renewed-at");
        assert_eq!(f.stored_access_token().as_deref(), Some("renewed-at"));
    }

    /// A refresh token the server refused is dead: the first refresh of the restored session
    /// drops it from memory **and storage** on every route. Kept on disk, every startup would
    /// show the service signed in until its first use failed again.
    #[test]
    fn restored_session_rejected_on_first_refresh_clears_storage() {
        for (route, run, announced) in refusing_routes() {
            let f = fixture(expired_with_refresh_token(), &[Outcome::Rejected]);
            assert!(f.svc.try_restore_session().unwrap());

            assert!(run(&f.svc), "{route}: did not fail");
            assert!(
                !f.svc.is_authenticated().unwrap(),
                "{route}: still signed in"
            );
            assert_eq!(f.clears(), 1, "{route}: storage clears");
            assert!(f.stored_access_token().is_none(), "{route}: kept on disk");
            assert_eq!(
                *f.losses.lock().unwrap(),
                announced,
                "{route}: announcements"
            );
        }
    }

    /// Another instance shares the storage (`%APPDATA%\nextfiler`) and may have refreshed first,
    /// storing a token that works — with a single-use refresh token (Box), that refresh is what
    /// gets this one's refused. Only the refused refresh token is cleared: clearing whatever the
    /// storage holds would sign every instance out at the next startup.
    #[test]
    fn rejected_refresh_keeps_a_token_another_instance_stored() {
        for (route, run, announced) in refusing_routes() {
            let f = fixture(expired_with_refresh_token(), &[Outcome::Rejected]);
            assert!(f.svc.try_restore_session().unwrap());
            f.storage
                .save(&token("other-instance-at", Some("rt-other"), 3600))
                .unwrap();

            assert!(run(&f.svc), "{route}: did not fail");
            assert!(
                !f.svc.is_authenticated().unwrap(),
                "{route}: still signed in"
            );
            assert_eq!(f.clears(), 0, "{route}: cleared the other instance's token");
            assert_eq!(
                f.stored_access_token().as_deref(),
                Some("other-instance-at"),
                "{route}"
            );
            assert_eq!(
                *f.losses.lock().unwrap(),
                announced,
                "{route}: announcements"
            );
        }
    }

    /// A declined refresh (an OAuth error that is not a definitive refusal) ends the session but
    /// keeps the stored token on every route: the refresh token may still be valid (#3173).
    #[test]
    fn restored_session_declined_on_first_refresh_keeps_storage() {
        for (route, run, announced) in refusing_routes() {
            let f = fixture(expired_with_refresh_token(), &[Outcome::Declined]);
            assert!(f.svc.try_restore_session().unwrap());

            assert!(run(&f.svc), "{route}: did not fail");
            assert!(
                !f.svc.is_authenticated().unwrap(),
                "{route}: still signed in"
            );
            assert_eq!(f.clears(), 0, "{route}: cleared the storage");
            assert_eq!(f.stored_access_token().as_deref(), Some("stale-at"));
            assert_eq!(
                *f.losses.lock().unwrap(),
                announced,
                "{route}: announcements"
            );
        }
    }

    /// A refused refresh that lost a race to a new sign-in leaves that sign-in alone, on disk too.
    #[test]
    fn rejected_refresh_of_a_replaced_token_keeps_the_new_sign_in() {
        let f = fixture(expired_with_refresh_token(), &[]);
        assert!(f.svc.try_restore_session().unwrap());
        let fresh = token("fresh-at", Some("rt3"), 3600);
        f.storage.save(&fresh).unwrap();
        *f.svc.lock_token().unwrap() = Some(fresh);

        let refusal = RefreshError::Rejected(AppError::AuthenticationError("invalid_grant".into()));
        assert!(
            f.svc
                .drop_refused("stale-at", Some("rt"), refusal)
                .unwrap()
                .is_none()
        );
        assert_eq!(f.clears(), 0);
        assert_eq!(f.stored_access_token().as_deref(), Some("fresh-at"));
        assert!(f.svc.is_authenticated().unwrap());
    }

    /// A storage whose `save` blocks until released: stands in for another instance holding the
    /// storage lock, or file I/O that stalls.
    struct StalledSaveStorage {
        stored: Mutex<Option<AuthToken>>,
        entered: std::sync::mpsc::SyncSender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        signed_out: Mutex<Vec<String>>,
    }

    impl TokenStorage for StalledSaveStorage {
        fn save(&self, token: &AuthToken) -> Result<(), AppError> {
            self.entered.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            *self.stored.lock().unwrap() = Some(token.clone());
            Ok(())
        }

        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self.stored.lock().unwrap().clone())
        }

        fn clear(&self) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = None;
            Ok(())
        }

        fn mark_signed_out(&self, access_tokens: &[String]) -> Result<(), AppError> {
            *self.signed_out.lock().unwrap() = access_tokens.to_vec();
            Ok(())
        }

        fn is_signed_out(&self, token: &AuthToken) -> bool {
            self.signed_out
                .lock()
                .unwrap()
                .contains(&token.access_token)
        }

        fn forget_sign_out(&self) {
            self.signed_out.lock().unwrap().clear();
        }
    }

    /// While a refresh's save waits on the storage, what the UI thread reads (`is_authenticated`
    /// when a menu opens) does not wait with it (#3174 review): the token lock is never held
    /// across a storage call.
    #[test]
    fn storage_wait_of_a_refresh_does_not_block_reading_the_session() {
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let storage = Arc::new(StalledSaveStorage {
            stored: Mutex::new(Some(expired_with_refresh_token())),
            entered: entered_tx,
            release: Mutex::new(release_rx),
            signed_out: Mutex::new(Vec::new()),
        });
        let svc = Arc::new(AuthService::new(
            Arc::new(ScriptedProvider {
                outcomes: Mutex::new([Outcome::Renewed].into_iter().collect()),
                calls: Mutex::new(0),
            }),
            storage,
            AuthConfig {
                client_id: "test-client".to_string(),
                client_secret: None,
                tenant_id: String::new(),
                scopes: vec![],
                service_type: ServiceType::GoogleDrive,
            },
        ));
        assert!(svc.try_restore_session().unwrap());

        let refresher = {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || svc.try_background_refresh())
        };
        entered_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the refresh never reached the save");

        let (read_tx, read_rx) = std::sync::mpsc::channel();
        let reader = {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || read_tx.send(svc.is_authenticated().unwrap()).unwrap())
        };
        let read = read_rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT);
        release_tx.send(()).unwrap();
        assert_eq!(read, Ok(true), "reading the session waited for the storage");
        reader.join().unwrap();
        assert!(refresher.join().unwrap().unwrap());
    }

    /// **Dropping a lapsed token without a refresh token does not wait for the storage** (#3162
    /// review). A sign-in of the same service holds `storage_writes` while its save waits for
    /// another instance's storage lock; the drop writes no storage, so the file operation must
    /// still fail at once and announce the loss instead of waiting with it.
    #[test]
    fn lapsed_token_without_refresh_token_is_dropped_without_waiting_for_a_sign_in_save() {
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let svc = Arc::new(AuthService::new(
            Arc::new(super::tests::MockNoRefreshTokenProvider { expired: true }),
            Arc::new(StalledSaveStorage {
                stored: Mutex::new(None),
                entered: entered_tx,
                release: Mutex::new(release_rx),
                signed_out: Mutex::new(Vec::new()),
            }),
            AuthConfig {
                client_id: "test-client".to_string(),
                client_secret: None,
                tenant_id: String::new(),
                scopes: vec![],
                service_type: ServiceType::PCloud,
            },
        ));
        let losses = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&losses);
        svc.set_session_lost_listener(Box::new(move |_| *counted.lock().unwrap() += 1));
        // The first sign-in's save goes through: the lapsed token is in memory.
        release_tx.send(()).unwrap();
        svc.start_login(None).unwrap();
        entered_rx.recv().unwrap();

        // A second sign-in stalls in its save, holding `storage_writes`.
        let signing_in = {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || svc.start_login(None))
        };
        entered_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the sign-in never reached the save");

        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let operation = {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || result_tx.send(svc.get_access_token()).unwrap())
        };
        let result = result_rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT);
        release_tx.send(()).unwrap();
        operation.join().unwrap();
        signing_in.join().unwrap().unwrap();
        match result {
            Ok(Err(AppError::AuthenticationError(detail))) => {
                assert_eq!(detail, ErrorDetail::key("error-detail-no-refresh-token"))
            }
            other => panic!("the operation waited for the sign-in's save: {other:?}"),
        }
        assert_eq!(*losses.lock().unwrap(), 1);
    }

    /// With no refresh token an expired token cannot come back: it is cleared, as before.
    #[test]
    fn restore_clears_expired_token_without_refresh_token() {
        let f = fixture(token("stale-at", None, -60), &[]);

        assert!(!f.svc.try_restore_session().unwrap());
        assert_eq!(f.refreshes(), 0);
        assert!(!f.svc.is_authenticated().unwrap());
        assert_eq!(f.clears(), 1);
        assert!(f.stored_access_token().is_none());
    }

    /// A storage whose `clear` blocks until released: stands in for another instance holding the
    /// storage lock while a sign-out clears it (#3181).
    struct StalledClearStorage {
        stored: Mutex<Option<AuthToken>>,
        entered: std::sync::mpsc::SyncSender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        signed_out: Mutex<Vec<String>>,
    }

    impl TokenStorage for StalledClearStorage {
        fn save(&self, token: &AuthToken) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = Some(token.clone());
            Ok(())
        }

        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self.stored.lock().unwrap().clone())
        }

        fn clear(&self) -> Result<(), AppError> {
            self.entered.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            *self.stored.lock().unwrap() = None;
            Ok(())
        }

        fn mark_signed_out(&self, access_tokens: &[String]) -> Result<(), AppError> {
            *self.signed_out.lock().unwrap() = access_tokens.to_vec();
            Ok(())
        }
    }

    fn signed_in_service(storage: Arc<dyn TokenStorage>) -> Arc<AuthService> {
        let svc = dropbox_service(storage);
        svc.start_login(None).unwrap();
        svc
    }

    /// A Dropbox service over `storage`, not signed in.
    fn dropbox_service(storage: Arc<dyn TokenStorage>) -> Arc<AuthService> {
        Arc::new(AuthService::new(
            Arc::new(super::tests::MockNoRefreshTokenProvider { expired: false }),
            storage,
            AuthConfig {
                client_id: "test-client".to_string(),
                client_secret: None,
                tenant_id: String::new(),
                scopes: vec![],
                service_type: ServiceType::Dropbox,
            },
        ))
    }

    /// **A sign-out returns while another holder has the storage** (#3181): it runs on the UI
    /// thread, and the storage's lock has no end while the instance holding it is suspended. The
    /// session is gone at once; the storage is cleared once the lock is released.
    #[test]
    fn sign_out_returns_while_the_storage_is_held() {
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let storage = Arc::new(StalledClearStorage {
            stored: Mutex::new(None),
            entered: entered_tx,
            release: Mutex::new(release_rx),
            signed_out: Mutex::new(Vec::new()),
        });
        let svc = signed_in_service(Arc::clone(&storage) as Arc<dyn TokenStorage>);

        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let signing_out = {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || result_tx.send(svc.logout()).unwrap())
        };
        // The clear is waiting on the storage before the sign-out is asked to have returned.
        entered_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the sign-out never reached the storage");
        let returned = result_rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT);
        let signed_in = svc.is_authenticated().unwrap();
        release_tx.send(()).unwrap();
        signing_out.join().unwrap();
        let clear = returned
            .expect("the sign-out waited for the storage")
            .unwrap()
            .unwrap();
        assert!(!signed_in, "the session outlived the sign-out");

        clear.join().unwrap();
        assert!(storage.stored.lock().unwrap().is_none());
    }

    /// **A sign-in that lands before the sign-out's clear is kept on disk** (#3181): the clear
    /// runs later on its worker, and clearing then would lose the new sign-in's stored token —
    /// the next startup would show the service as signed out.
    #[test]
    fn sign_in_before_a_pending_sign_out_clear_keeps_its_storage() {
        let storage = Arc::new(RecordingStorage::default());
        let svc = signed_in_service(Arc::clone(&storage) as Arc<dyn TokenStorage>);

        // Another change of this service holds `storage_writes`: the clear waits for it.
        let writes = svc.lock_storage_writes();
        // On a thread of its own, so a sign-out that waits for `storage_writes` fails here instead
        // of holding the test forever.
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || result_tx.send(svc.logout()).unwrap());
        }
        let clear = result_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the sign-out waited for storage_writes")
            .unwrap()
            .unwrap();
        assert!(!svc.is_authenticated().unwrap());
        // What `start_login` does under `storage_writes`: save, then take the session.
        let new_sign_in = token("new-at", Some("new-rt"), 3600);
        storage.save(&new_sign_in).unwrap();
        *svc.lock_token().unwrap() = Some(new_sign_in);
        drop(writes);

        clear.join().unwrap();
        assert_eq!(
            storage.load().unwrap().map(|t| t.access_token).as_deref(),
            Some("new-at"),
            "the sign-out's clear lost the sign-in that followed it"
        );
        assert_eq!(*storage.clears.lock().unwrap(), 0);
        assert!(svc.is_authenticated().unwrap());
    }

    /// **A sign-in still saving when a sign-out comes does not land** (#3181 review): a change
    /// of OAuth credentials in another window signs out while the sign-in's save waits for the
    /// storage. The sign-in then gives up, and the clear removes what it saved — else a token of
    /// the old client would stay signed in, on disk and in memory.
    #[test]
    fn sign_in_overtaken_by_a_sign_out_during_its_save_is_discarded() {
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let storage = Arc::new(StalledSaveStorage {
            stored: Mutex::new(None),
            entered: entered_tx,
            release: Mutex::new(release_rx),
            signed_out: Mutex::new(Vec::new()),
        });
        let svc = Arc::new(AuthService::new(
            Arc::new(super::tests::MockNoRefreshTokenProvider { expired: false }),
            Arc::clone(&storage) as Arc<dyn TokenStorage>,
            AuthConfig {
                client_id: "test-client".to_string(),
                client_secret: None,
                tenant_id: String::new(),
                scopes: vec![],
                service_type: ServiceType::Dropbox,
            },
        ));
        let signing_in = {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || svc.start_login(None))
        };
        entered_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the sign-in never reached the save");

        let clear = svc.logout().unwrap().unwrap();
        release_tx.send(()).unwrap();

        assert!(matches!(
            signing_in.join().unwrap(),
            Err(AppError::AuthenticationCancelled)
        ));
        clear.join().unwrap();
        assert!(!svc.is_authenticated().unwrap());
        assert!(
            storage.stored.lock().unwrap().is_none(),
            "the overtaken sign-in stayed on disk"
        );
    }

    /// **The exit waits for a pending sign-out clear, up to its deadline** (#3181 review): cut
    /// short by the end of the process, the clear would leave the session for the next startup
    /// to restore.
    #[test]
    fn exit_waits_for_a_pending_sign_out_clear() {
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let storage = Arc::new(StalledClearStorage {
            stored: Mutex::new(None),
            entered: entered_tx,
            release: Mutex::new(release_rx),
            signed_out: Mutex::new(Vec::new()),
        });
        let svc = signed_in_service(Arc::clone(&storage) as Arc<dyn TokenStorage>);
        assert!(svc.wait_for_sign_out_clears(Instant::now()));

        let clear = svc.logout().unwrap().unwrap();
        entered_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the sign-out never reached the storage");
        assert!(
            !svc.wait_for_sign_out_clears(Instant::now() + Duration::from_millis(50)),
            "the wait ended while the clear was held"
        );
        // Given up on: the signed-out session is recorded for the next startup.
        assert_eq!(*storage.signed_out.lock().unwrap(), ["token".to_string()]);

        release_tx.send(()).unwrap();
        assert!(
            svc.wait_for_sign_out_clears(Instant::now() + crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        );
        assert!(storage.stored.lock().unwrap().is_none());
        clear.join().unwrap();
    }

    /// **The exit records the token the file still holds, not only the one in memory** (#3181
    /// review): a refresh updates the memory before its save, so a sign-out while that save
    /// waits drops the renewed token while the file keeps the old one. Recording only the
    /// dropped one, the next startup would restore the old token of the signed-out session.
    #[test]
    fn exit_records_the_stored_token_a_stalled_refresh_had_not_replaced() {
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let storage = Arc::new(StalledSaveStorage {
            stored: Mutex::new(Some(expired_with_refresh_token())),
            entered: entered_tx,
            release: Mutex::new(release_rx),
            signed_out: Mutex::new(Vec::new()),
        });
        let config = AuthConfig {
            client_id: "test-client".to_string(),
            client_secret: None,
            tenant_id: String::new(),
            scopes: vec![],
            service_type: ServiceType::GoogleDrive,
        };
        let svc = Arc::new(AuthService::new(
            Arc::new(ScriptedProvider {
                outcomes: Mutex::new([Outcome::Renewed].into_iter().collect()),
                calls: Mutex::new(0),
            }),
            Arc::clone(&storage) as Arc<dyn TokenStorage>,
            config.clone(),
        ));
        assert!(svc.try_restore_session().unwrap());
        let refresher = {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || svc.try_background_refresh())
        };
        entered_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the refresh never reached the save");

        let clear = svc.logout().unwrap().unwrap();
        assert!(!svc.wait_for_sign_out_clears(Instant::now()));
        let recorded = storage.signed_out.lock().unwrap().clone();
        assert!(recorded.contains(&"renewed-at".to_string()), "{recorded:?}");
        assert!(
            recorded.contains(&"stale-at".to_string()),
            "the token still on disk was not recorded: {recorded:?}"
        );

        // The next startup, before the save ever lands: the old token is not restored.
        let next_run = AuthService::new(
            Arc::new(ScriptedProvider {
                outcomes: Mutex::new(Default::default()),
                calls: Mutex::new(0),
            }),
            Arc::clone(&storage) as Arc<dyn TokenStorage>,
            config,
        );
        assert!(!next_run.try_restore_session().unwrap());
        assert!(storage.stored.lock().unwrap().is_none());

        release_tx.send(()).unwrap();
        assert!(refresher.join().unwrap().unwrap());
        clear.join().unwrap();
    }

    /// **The exit records a stored sign-in the memory no longer held** (#3181 review): after a
    /// `Declined` refresh the memory is empty while the file keeps the sign-in, and a credentials
    /// change signs out of it. There is no dropped token; the stored one is recorded.
    #[test]
    fn exit_records_a_stored_token_the_sign_out_did_not_hold() {
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let storage = Arc::new(StalledClearStorage {
            stored: Mutex::new(Some(token("kept-at", Some("rt"), 3600))),
            entered: entered_tx,
            release: Mutex::new(release_rx),
            signed_out: Mutex::new(Vec::new()),
        });
        let svc = dropbox_service(Arc::clone(&storage) as Arc<dyn TokenStorage>);

        let clear = svc.logout().unwrap().unwrap();
        entered_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the sign-out never reached the storage");
        assert!(!svc.wait_for_sign_out_clears(Instant::now()));
        assert_eq!(*storage.signed_out.lock().unwrap(), ["kept-at".to_string()]);

        release_tx.send(()).unwrap();
        clear.join().unwrap();
    }

    /// A provider whose every sign-in issues a new access token (`at-1`, `at-2`, ...), as real
    /// ones do.
    struct NumberedSignInProvider {
        sign_ins: Mutex<usize>,
    }

    impl AuthTokenProvider for NumberedSignInProvider {
        fn login(&self, _: &AuthConfig, _: Option<isize>) -> Result<AuthToken, AppError> {
            let mut sign_ins = self.sign_ins.lock().unwrap();
            *sign_ins += 1;
            Ok(token(&format!("at-{sign_ins}"), Some("rt"), 3600))
        }

        fn refresh(&self, _: &AuthConfig, _: &str) -> Result<AuthToken, RefreshError> {
            unreachable!("not refreshed in these tests")
        }
    }

    /// **The exit does not record a sign-in stored after the sign-out** (#3181 review): between
    /// the deadline and the exit's read of the storage, the stuck clear can finish and a later
    /// sign-in of this process store its token. Recording that token would sign the user out of
    /// it at the next startup.
    #[test]
    fn exit_does_not_record_a_sign_in_stored_after_the_sign_out() {
        let storage = Arc::new(RecordingStorage::default());
        let svc = Arc::new(AuthService::new(
            Arc::new(NumberedSignInProvider {
                sign_ins: Mutex::new(0),
            }),
            Arc::clone(&storage) as Arc<dyn TokenStorage>,
            AuthConfig {
                client_id: "test-client".to_string(),
                client_secret: None,
                tenant_id: String::new(),
                scopes: vec![],
                service_type: ServiceType::Dropbox,
            },
        ));
        svc.start_login(None).unwrap();
        svc.logout().unwrap().unwrap().join().unwrap();
        svc.start_login(None).unwrap();
        assert_eq!(storage.load().unwrap().unwrap().access_token, "at-2");

        // What the exit does once it has given up on a sign-out's clear that is still listed —
        // here one that has not unlisted itself yet, stood in for by a listing of our own.
        let listed = PendingClear::list(Arc::clone(&svc), Some("at-1".to_string()));
        svc.record_unfinished_sign_outs(vec![(listed.id, Some("at-1".to_string()))]);
        drop(listed);

        assert_eq!(*storage.signed_out.lock().unwrap(), ["at-1".to_string()]);
    }

    /// A storage standing in for the shared file at the end of a sign-out's clear: right after
    /// the delete (and after `then`, when cleared through
    /// [`clear_and_then`](TokenStorage::clear_and_then)) another instance stores its new
    /// sign-in, and the clear's worker is then held before it returns — the scheduling gap
    /// between the storage's lock being released and the worker's own end.
    struct OvertakenClearStorage {
        stored: Mutex<Option<AuthToken>>,
        overtaken: std::sync::mpsc::SyncSender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        signed_out: Mutex<Vec<String>>,
    }

    impl OvertakenClearStorage {
        fn after_the_delete(&self) {
            *self.stored.lock().unwrap() = Some(token("other-instance-at", Some("rt"), 3600));
            self.overtaken.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
        }
    }

    impl TokenStorage for OvertakenClearStorage {
        fn save(&self, token: &AuthToken) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = Some(token.clone());
            Ok(())
        }

        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self.stored.lock().unwrap().clone())
        }

        fn clear(&self) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = None;
            self.after_the_delete();
            Ok(())
        }

        fn clear_and_then(&self, then: &dyn Fn()) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = None;
            then();
            self.after_the_delete();
            Ok(())
        }

        fn mark_signed_out(&self, access_tokens: &[String]) -> Result<(), AppError> {
            *self.signed_out.lock().unwrap() = access_tokens.to_vec();
            Ok(())
        }
    }

    /// **A token another instance stores right after the clear is not recorded, even while the
    /// clear's worker has not returned** (#3181 review): the clear unlists itself under the
    /// storage's lock, so once that lock is released for the other instance's save the exit no
    /// longer finds it listed.
    #[test]
    fn exit_does_not_record_a_token_stored_as_the_clear_releases_the_storage() {
        let (overtaken_tx, overtaken_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let storage = Arc::new(OvertakenClearStorage {
            stored: Mutex::new(None),
            overtaken: overtaken_tx,
            release: Mutex::new(release_rx),
            signed_out: Mutex::new(Vec::new()),
        });
        let svc = signed_in_service(Arc::clone(&storage) as Arc<dyn TokenStorage>);

        let clear = svc.logout().unwrap().unwrap();
        // The listing the exit took at its deadline, before the clear ran.
        let id = svc.lock_pending_clears().next - 1;
        overtaken_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the clear never ran");

        svc.record_unfinished_sign_outs(vec![(id, Some("token".to_string()))]);
        release_tx.send(()).unwrap();
        clear.join().unwrap();

        assert!(
            storage.signed_out.lock().unwrap().is_empty(),
            "another instance's sign-in was recorded as signed out"
        );
    }

    /// **Nothing is recorded once the clears given up on have finished** (#3181 review): the file
    /// then holds what came after them — here another instance's new sign-in, which this process
    /// never noted. Recording it would sign that instance's user out at the next startup.
    #[test]
    fn exit_records_nothing_once_the_given_up_clears_have_finished() {
        let storage = Arc::new(RecordingStorage::default());
        let svc = signed_in_service(Arc::clone(&storage) as Arc<dyn TokenStorage>);
        // The exit gave up on this clear; it finished right after.
        let given_up = PendingClear::list(Arc::clone(&svc), Some("token".to_string()));
        let id = given_up.id;
        svc.logout().unwrap().unwrap().join().unwrap();
        drop(given_up);
        // Another instance signs in and stores its token.
        storage
            .save(&token("other-instance-at", Some("rt"), 3600))
            .unwrap();

        svc.record_unfinished_sign_outs(vec![(id, Some("token".to_string()))]);

        assert!(
            storage.signed_out.lock().unwrap().is_empty(),
            "another instance's sign-in was recorded as signed out"
        );
    }

    /// **Every service records its unfinished sign-out, not only the first** (#3181 review): the
    /// wait for all services must visit each one after the deadline has passed.
    #[test]
    fn exit_records_the_unfinished_sign_outs_of_every_service() {
        let mut releases = Vec::new();
        let mut storages = Vec::new();
        let mut clears = Vec::new();
        let mut services = crate::application::auth_services::AuthServices::new();
        for service in [ServiceType::Dropbox, ServiceType::PCloud] {
            let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let storage = Arc::new(StalledClearStorage {
                stored: Mutex::new(None),
                entered: entered_tx,
                release: Mutex::new(release_rx),
                signed_out: Mutex::new(Vec::new()),
            });
            let svc = signed_in_service(Arc::clone(&storage) as Arc<dyn TokenStorage>);
            clears.push(svc.logout().unwrap().unwrap());
            entered_rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("the sign-out never reached the storage");
            services.insert(service, svc);
            releases.push(release_tx);
            storages.push(storage);
        }

        assert!(!services.wait_for_sign_out_clears(Duration::ZERO));
        for storage in &storages {
            assert_eq!(*storage.signed_out.lock().unwrap(), ["token".to_string()]);
        }

        for release in releases {
            release.send(()).unwrap();
        }
        for clear in clears {
            clear.join().unwrap();
        }
    }

    /// **A session signed out at an exit that could not clear it is not restored** (#3181
    /// review): the restore clears it, and drops the record once it has.
    #[test]
    fn restore_clears_a_session_signed_out_at_the_last_exit() {
        let f = fixture(token("signed-out-at", Some("rt"), 3600), &[]);
        f.storage
            .mark_signed_out(&["signed-out-at".to_string()])
            .unwrap();

        assert!(!f.svc.try_restore_session().unwrap());
        assert!(!f.svc.is_authenticated().unwrap());
        assert!(f.stored_access_token().is_none());
        assert!(f.storage.signed_out.lock().unwrap().is_empty());
    }

    /// **A token stored after that sign-out is restored** (#3181 review): another instance
    /// refreshed or signed in again before this startup, and the record names only the token
    /// that was signed out. The stale record is dropped.
    #[test]
    fn restore_keeps_a_token_stored_after_the_recorded_sign_out() {
        let f = fixture(token("newer-at", Some("rt"), 3600), &[]);
        f.storage
            .mark_signed_out(&["signed-out-at".to_string()])
            .unwrap();

        assert!(f.svc.try_restore_session().unwrap());
        assert!(f.svc.is_authenticated().unwrap());
        assert_eq!(f.stored_access_token().as_deref(), Some("newer-at"));
        assert!(f.storage.signed_out.lock().unwrap().is_empty());
    }

    /// **A refresh that saves while the sign-out is pending does not survive it** (#3181): the
    /// clear waits for the save (`storage_writes`) and then clears what it stored.
    #[test]
    fn refresh_saved_during_a_sign_out_is_cleared() {
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let storage = Arc::new(StalledSaveStorage {
            stored: Mutex::new(Some(expired_with_refresh_token())),
            entered: entered_tx,
            release: Mutex::new(release_rx),
            signed_out: Mutex::new(Vec::new()),
        });
        let svc = Arc::new(AuthService::new(
            Arc::new(ScriptedProvider {
                outcomes: Mutex::new([Outcome::Renewed].into_iter().collect()),
                calls: Mutex::new(0),
            }),
            Arc::clone(&storage) as Arc<dyn TokenStorage>,
            AuthConfig {
                client_id: "test-client".to_string(),
                client_secret: None,
                tenant_id: String::new(),
                scopes: vec![],
                service_type: ServiceType::GoogleDrive,
            },
        ));
        assert!(svc.try_restore_session().unwrap());
        let refresher = {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || svc.try_background_refresh())
        };
        entered_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the refresh never reached the save");

        // On a thread of its own, so a sign-out that waits for the save fails here instead of
        // holding the test until the save is released.
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || result_tx.send(svc.logout()).unwrap());
        }
        let returned = result_rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT);
        let signed_in = svc.is_authenticated().unwrap();
        release_tx.send(()).unwrap();
        let clear = returned
            .expect("the sign-out waited for the refresh's save")
            .unwrap()
            .unwrap();
        assert!(!signed_in, "the session outlived the sign-out");
        assert!(refresher.join().unwrap().unwrap());
        clear.join().unwrap();

        assert!(storage.stored.lock().unwrap().is_none());
        assert!(!svc.is_authenticated().unwrap());
    }
}

#[cfg(test)]
mod transient_tests {
    //! A refresh that could not reach the token endpoint keeps a running session (#3173): no route
    //! drops the token or announces the loss, and a definitive refusal still does both.

    use super::*;
    use crate::domain::auth::ServiceType;
    use std::collections::VecDeque;
    use std::time::{Duration, SystemTime};

    /// What one refresh of [`ScriptedProvider`] does.
    #[derive(Clone, Copy)]
    enum Outcome {
        Unavailable,
        Rejected,
        Declined,
        Renewed,
    }

    /// Signs in with a token expiring in `expires_in_secs` (negative: already expired) and answers
    /// each refresh with the next scripted outcome — once `held` is cleared, when it is set.
    struct ScriptedProvider {
        expires_in_secs: i64,
        outcomes: Mutex<VecDeque<Outcome>>,
        calls: Mutex<usize>,
        held: Mutex<bool>,
        released: std::sync::Condvar,
    }

    impl ScriptedProvider {
        /// Lets the refreshes held by `held` answer.
        fn release(&self) {
            *self.held.lock().unwrap() = false;
            self.released.notify_all();
        }
    }

    fn token(access_token: &str, expires_in_secs: i64) -> AuthToken {
        let now = SystemTime::now();
        let magnitude = Duration::from_secs(expires_in_secs.unsigned_abs());
        AuthToken {
            access_token: access_token.to_string(),
            refresh_token: Some("rt".to_string()),
            expires_at: Some(if expires_in_secs >= 0 {
                now + magnitude
            } else {
                now - magnitude
            }),
            user_display_name: None,
            user_email: None,
            organization_name: None,
        }
    }

    impl AuthTokenProvider for ScriptedProvider {
        fn login(&self, _: &AuthConfig, _: Option<isize>) -> Result<AuthToken, AppError> {
            Ok(token("login-at", self.expires_in_secs))
        }

        fn refresh(&self, _: &AuthConfig, _: &str) -> Result<AuthToken, RefreshError> {
            *self.calls.lock().unwrap() += 1;
            let held = self.held.lock().unwrap();
            drop(self.released.wait_while(held, |held| *held).unwrap());
            let outcome = self
                .outcomes
                .lock()
                .unwrap()
                .pop_front()
                .expect("more refreshes than scripted");
            let error = || AppError::AuthenticationError("error sending request".into());
            match outcome {
                Outcome::Unavailable => Err(RefreshError::Unavailable(error())),
                Outcome::Rejected => Err(RefreshError::Rejected(error())),
                Outcome::Declined => Err(RefreshError::Declined(error())),
                Outcome::Renewed => Ok(token("renewed-at", 3600)),
            }
        }
    }

    #[derive(Default)]
    struct MemoryStorage(Mutex<Option<AuthToken>>);

    impl TokenStorage for MemoryStorage {
        fn save(&self, token: &AuthToken) -> Result<(), AppError> {
            *self.0.lock().unwrap() = Some(token.clone());
            Ok(())
        }

        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self.0.lock().unwrap().clone())
        }

        fn clear(&self) -> Result<(), AppError> {
            *self.0.lock().unwrap() = None;
            Ok(())
        }
    }

    struct Fixture {
        svc: Arc<AuthService>,
        provider: Arc<ScriptedProvider>,
        losses: Arc<Mutex<usize>>,
    }

    /// A signed-in service with a token expiring in `expires_in_secs`, refreshes answering
    /// `outcomes` (held until [`ScriptedProvider::release`] when `held`), and a listener counting
    /// the announced losses.
    fn signed_in(expires_in_secs: i64, outcomes: &[Outcome], held: bool) -> Fixture {
        signed_in_with(expires_in_secs, outcomes, held, None)
    }

    /// [`signed_in`], with every scripted unavailable refresh counting as one that waited for an
    /// answer (a timeout), reused by the on-demand routes for `retry_after`.
    fn signed_in_slow_unavailable(
        expires_in_secs: i64,
        outcomes: &[Outcome],
        retry_after: Duration,
    ) -> Fixture {
        signed_in_with(expires_in_secs, outcomes, false, Some(retry_after))
    }

    fn signed_in_with(
        expires_in_secs: i64,
        outcomes: &[Outcome],
        held: bool,
        slow_retry_after: Option<Duration>,
    ) -> Fixture {
        let provider = Arc::new(ScriptedProvider {
            expires_in_secs,
            outcomes: Mutex::new(outcomes.iter().copied().collect()),
            calls: Mutex::new(0),
            held: Mutex::new(held),
            released: std::sync::Condvar::new(),
        });
        let mut svc = AuthService::new(
            provider.clone(),
            Arc::new(MemoryStorage::default()),
            AuthConfig {
                client_id: "c".to_string(),
                client_secret: None,
                tenant_id: "t".to_string(),
                scopes: vec![],
                service_type: ServiceType::SharePoint,
            },
        );
        if let Some(retry_after) = slow_retry_after {
            svc.unavailable_slow_after = Duration::ZERO;
            svc.unavailable_retry_after = retry_after;
        }
        let svc = Arc::new(svc);
        svc.start_login(None).unwrap();
        let losses = Arc::new(Mutex::new(0usize));
        let counted = Arc::clone(&losses);
        svc.set_session_lost_listener(Box::new(move |_| *counted.lock().unwrap() += 1));
        Fixture {
            svc,
            provider,
            losses,
        }
    }

    /// Within the 10-minute margin, not yet expired: `get_access_token` refreshes.
    const DUE: i64 = 300;
    const EXPIRED: i64 = -60;

    fn held_access_token(svc: &AuthService) -> Option<String> {
        svc.lock_token()
            .unwrap()
            .as_ref()
            .map(|t| t.access_token.clone())
    }

    /// **`due` in the debug flag file refreshes through the provider instead of failing** (#3164):
    /// the real request, and its timeout against an endpoint that never answers, is what the flag
    /// is set for. Read as a failure, the real-machine check of the timeout would measure nothing.
    #[test]
    fn forced_refresh_flag_due_refreshes_instead_of_failing() {
        for content in ["due", "DUE\r\n", "  due  "] {
            assert!(
                matches!(parse_forced_refresh(content), ForcedRefresh::Due),
                "{content:?}"
            );
        }
    }

    /// The failing kinds of the flag file keep their meaning next to `due` (#3173): `unavailable`
    /// keeps the session, anything else is a refusal.
    #[test]
    fn forced_refresh_flag_failure_kinds_are_unchanged() {
        assert!(matches!(
            parse_forced_refresh("unavailable\n"),
            ForcedRefresh::Fail(RefreshError::Unavailable(_))
        ));
        for content in ["", "refuse", "due later"] {
            assert!(
                matches!(
                    parse_forced_refresh(content),
                    ForcedRefresh::Fail(RefreshError::Rejected(_))
                ),
                "{content:?}"
            );
        }
    }

    fn assert_unavailable_error(result: Result<String, AppError>) {
        // The key is matched as a pattern: it is the detail's catalog key, not a translated message.
        match result {
            Err(AppError::AuthenticationError(ErrorDetail::Localized {
                key: "error-detail-token-refresh-unavailable",
                ..
            })) => {}
            other => panic!("expected the unavailable error: {other:?}"),
        }
    }

    /// The access token still works: the operation goes on with it, and the session stays.
    #[test]
    fn get_access_token_unavailable_keeps_session_and_does_not_notify() {
        let f = signed_in(DUE, &[Outcome::Unavailable], false);

        assert_eq!(f.svc.get_access_token().unwrap(), "login-at");
        assert_eq!(held_access_token(&f.svc).as_deref(), Some("login-at"));
        assert_eq!(
            *f.losses.lock().unwrap(),
            0,
            "announced a network blip as lost"
        );
    }

    /// Expired: the operation fails with the unavailable error, but nothing is dropped or announced
    /// and the service still counts as signed in.
    #[test]
    fn get_access_token_unavailable_on_expired_token_fails_without_dropping() {
        let f = signed_in(EXPIRED, &[Outcome::Unavailable], false);

        assert_unavailable_error(f.svc.get_access_token());
        assert_eq!(held_access_token(&f.svc).as_deref(), Some("login-at"));
        assert!(f.svc.is_authenticated().unwrap());
        assert_eq!(
            *f.losses.lock().unwrap(),
            0,
            "announced a network blip as lost"
        );
    }

    /// The 401 retry: the server refused the access token, so the operation fails, but the session
    /// stays for the next 401 to try again.
    #[test]
    fn force_refresh_unavailable_keeps_session_and_does_not_notify() {
        let f = signed_in(DUE, &[Outcome::Unavailable], false);

        assert_unavailable_error(f.svc.force_refresh_current());
        assert_eq!(held_access_token(&f.svc).as_deref(), Some("login-at"));
        assert_eq!(
            *f.losses.lock().unwrap(),
            0,
            "announced a network blip as lost"
        );
    }

    /// The timer's refresh reports nothing (its `Err` would tear every window's file system down
    /// through `TokenRefreshFailed`) and keeps the session for the next tick.
    #[test]
    fn background_refresh_unavailable_keeps_session() {
        let f = signed_in(EXPIRED, &[Outcome::Unavailable], false);

        assert!(!f.svc.try_background_refresh().unwrap());
        assert_eq!(held_access_token(&f.svc).as_deref(), Some("login-at"));
        assert!(f.svc.is_authenticated().unwrap());
    }

    /// A refused refresh is still a lost session on every route — and so is a declined one: the
    /// endpoint answered (`interaction_required`, ...), and retrying would only fail the same way
    /// with a message blaming the network.
    #[test]
    fn rejected_and_declined_refreshes_still_drop_and_notify() {
        /// Runs one refresh route and says whether it failed.
        type Route = fn(&AuthService) -> bool;
        let routes: [(&str, Route); 3] = [
            ("get_access_token", |svc| svc.get_access_token().is_err()),
            ("force_refresh", |svc| svc.force_refresh_current().is_err()),
            ("background", |svc| svc.try_background_refresh().is_err()),
        ];
        for (route, run) in routes {
            for outcome in [Outcome::Rejected, Outcome::Declined] {
                let f = signed_in(DUE, &[outcome], false);

                assert!(run(&f.svc), "{route}: did not fail");
                assert!(
                    held_access_token(&f.svc).is_none(),
                    "{route}: kept the token"
                );
                assert!(
                    !f.svc.is_authenticated().unwrap(),
                    "{route}: still signed in"
                );
                // The background route reports through its `Err` (`TokenRefreshFailed`) instead.
                let expected = usize::from(route != "background");
                assert_eq!(
                    *f.losses.lock().unwrap(),
                    expected,
                    "{route}: announcements"
                );
            }
        }
    }

    /// When the network comes back, the next call refreshes and adopts the new token: a failure
    /// that came back at once (no network, a 5xx) is not reused (#3164 review) — after sleep the
    /// network may return seconds later, and retrying it costs nothing.
    #[test]
    fn unavailable_refresh_recovers_on_the_next_call() {
        let f = signed_in(EXPIRED, &[Outcome::Unavailable, Outcome::Renewed], false);

        assert_unavailable_error(f.svc.get_access_token());
        assert_eq!(f.svc.get_access_token().unwrap(), "renewed-at");
        assert_eq!(*f.provider.calls.lock().unwrap(), 2);
    }

    /// **The calls right after a refresh that waited out the timeout do not send their own**
    /// (#3164): one operation calls the API several times in a row, and behind an endpoint that
    /// never answers each call would wait out the request timeout again (a Google Drive listing
    /// took 2 × 60 s). A still-valid token goes on being handed out; an expired one fails at once.
    #[test]
    fn calls_right_after_a_slow_unavailable_refresh_do_not_retry_it() {
        let due = signed_in_slow_unavailable(
            DUE,
            &[Outcome::Unavailable, Outcome::Renewed],
            UNAVAILABLE_RETRY_AFTER,
        );
        for _ in 0..3 {
            assert_eq!(due.svc.get_access_token().unwrap(), "login-at");
        }
        assert_unavailable_error(due.svc.force_refresh_current());
        assert_eq!(
            *due.provider.calls.lock().unwrap(),
            1,
            "a call right after the failure sent its own request"
        );

        let expired = signed_in_slow_unavailable(
            EXPIRED,
            &[Outcome::Unavailable, Outcome::Renewed],
            UNAVAILABLE_RETRY_AFTER,
        );
        assert_unavailable_error(expired.svc.get_access_token());
        assert_unavailable_error(expired.svc.get_access_token());
        assert_eq!(*expired.provider.calls.lock().unwrap(), 1);
        assert_eq!(*expired.losses.lock().unwrap(), 0);
    }

    /// Past the retry interval, the next on-demand call tries the slow-failing endpoint again
    /// (the boundary: a reversed comparison would never retry, or never reuse).
    #[test]
    fn a_slow_unavailable_refresh_is_retried_after_the_interval() {
        let retry_after = Duration::from_millis(50);
        let f = signed_in_slow_unavailable(
            EXPIRED,
            &[Outcome::Unavailable, Outcome::Renewed],
            retry_after,
        );

        assert_unavailable_error(f.svc.get_access_token());
        assert_unavailable_error(f.svc.get_access_token());
        assert_eq!(*f.provider.calls.lock().unwrap(), 1, "not reused");
        // A lower bound, not a race: the interval only has to have passed.
        std::thread::sleep(retry_after * 2);
        assert_eq!(f.svc.get_access_token().unwrap(), "renewed-at");
        assert_eq!(*f.provider.calls.lock().unwrap(), 2);
    }

    /// The background refresh is not held back by an on-demand one that could not reach the
    /// endpoint: it is what renews the session once the network is back.
    #[test]
    fn background_refresh_retries_right_after_an_unavailable_one() {
        let f = signed_in_slow_unavailable(
            EXPIRED,
            &[Outcome::Unavailable, Outcome::Renewed],
            UNAVAILABLE_RETRY_AFTER,
        );

        assert_unavailable_error(f.svc.get_access_token());
        assert!(f.svc.try_background_refresh().unwrap());
        assert_eq!(held_access_token(&f.svc).as_deref(), Some("renewed-at"));
        assert_eq!(f.svc.get_access_token().unwrap(), "renewed-at");
    }

    /// A call that waited at the gate while a refresh failed to reach the endpoint does not send
    /// its own request: offline, the waiters would otherwise each wait out the request timeout.
    #[test]
    fn waiters_behind_an_unavailable_refresh_do_not_retry_it() {
        let f = signed_in(EXPIRED, &[Outcome::Unavailable], true);

        let first = {
            let svc = Arc::clone(&f.svc);
            std::thread::spawn(move || svc.get_access_token())
        };
        // Let the first call take the gate and start its request.
        while *f.provider.calls.lock().unwrap() == 0 {
            std::thread::yield_now();
        }
        let second = {
            let svc = Arc::clone(&f.svc);
            std::thread::spawn(move || svc.get_access_token())
        };
        // The second call has read the failure count (the first read it before taking the gate)
        // and waits at the gate; only now does the first request answer.
        while f
            .svc
            .unavailable_reads
            .load(std::sync::atomic::Ordering::SeqCst)
            < 2
        {
            std::thread::yield_now();
        }
        f.provider.release();

        assert_unavailable_error(first.join().unwrap());
        assert_unavailable_error(second.join().unwrap());
        assert_eq!(
            *f.provider.calls.lock().unwrap(),
            1,
            "the waiter sent its own request"
        );
        assert_eq!(*f.losses.lock().unwrap(), 0);
    }

    /// A sign-in that lands while an unavailable refresh is on the network replaces the session:
    /// the operation must not go on with the old account's access token, still-valid or not.
    #[test]
    fn unavailable_refresh_does_not_hand_back_a_replaced_token() {
        let f = signed_in(DUE, &[Outcome::Unavailable], true);
        let call = {
            let svc = Arc::clone(&f.svc);
            std::thread::spawn(move || svc.get_access_token())
        };
        while *f.provider.calls.lock().unwrap() == 0 {
            std::thread::yield_now();
        }
        // Another account signs in while the request is on the network.
        *f.svc.lock_token().unwrap() = Some(token("other-account-at", 3600));
        f.provider.release();

        match call.join().unwrap() {
            Err(AppError::AuthenticationError(ErrorDetail::Localized {
                key: "error-detail-not-signed-in",
                ..
            })) => {}
            other => panic!("handed back the replaced session's token: {other:?}"),
        }
        assert_eq!(
            held_access_token(&f.svc).as_deref(),
            Some("other-account-at")
        );
    }

    /// A failure recorded for one session is not handed to a caller refreshing another: a sign-in
    /// or a successful refresh replaced the token meanwhile, and its refresh may well get through.
    #[test]
    fn an_unavailable_failure_is_reused_only_for_the_same_token() {
        let f = signed_in(DUE, &[], false);
        let seen = f.svc.unavailable_count();
        f.svc.record_unavailable(
            "test",
            "login-at",
            &AppError::AuthenticationError("error sending request".into()),
            Instant::now(),
        );

        assert!(f.svc.unavailable_since(seen, "login-at").is_some());
        assert!(f.svc.unavailable_since(seen, "renewed-at").is_none());
        assert!(f.svc.unavailable_since(seen + 1, "login-at").is_none());
    }

    /// A token that cannot be refreshed counts only until it expires (#3162 keeps that case); one
    /// that can stays signed in past its expiry.
    #[test]
    fn expired_token_counts_as_signed_in_only_with_a_refresh_token() {
        let f = signed_in(EXPIRED, &[], false);
        assert!(f.svc.is_authenticated().unwrap());

        f.svc.lock_token().unwrap().as_mut().unwrap().refresh_token = None;
        assert!(!f.svc.is_authenticated().unwrap());
    }
}
