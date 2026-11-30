//! The connection pool of a connection file system (#890).
//!
//! One pool corresponds to one endpoint (one [`ConnectionProfile`]) and single-handedly takes on
//! its connection lifecycle:
//!
//! - **Lazy connection**: the connection is established at the first operation (it does not
//!   connect at construction).
//! - **Reuse**: a healthy borrowed session is returned to the pool (up to `max_idle` sessions) and
//!   reused by the next operation. Transfers (read/write) also go back to the pool on a healthy
//!   end through a [`SessionLease`]. A session that the provider judges not reusable
//!   ([`ConnectionProvider::is_reusable`]) is closed on return.
//! - **Disconnect detection + reconnection (reads only)**: only when an idempotent **read
//!   operation** returns an error for which [`ConnectionProvider::is_fatal_disconnect`] holds,
//!   that session is discarded and the operation reconnects once and retries
//!   ([`with_session_read`](ConnectionPool::with_session_read)). A fatal disconnection on a read or
//!   a write also closes **every idle session** (they share the endpoint and died with it), so the
//!   retry and the next operation connect anew instead of picking another dead one (#3335).
//!   Sessions on loan are left alone. **Write operations that have side
//!   effects are not automatically re-run**
//!   ([`with_session_write`](ConnectionPool::with_session_write)). This is so that a disconnect
//!   right after the server has committed the work does not cause double execution (a double copy,
//!   etc.) or a false `AlreadyExists` / `PathNotFound`.
//! - **Timeout**: passed to [`ConnectionProvider::connect`] and applied to the underlying socket.
//!
//! A synchronous implementation (the shared idle pool is protected by a `Mutex`). No async is
//! interposed (see the design policy of [`ConnectionProvider`]). The means of return is injected
//! into [`SessionLease`], so the internal state is shared through an [`Arc`].

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::{ConnectionProvider, SessionLease};
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The default operation timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// The default upper limit on the number of idle sessions kept.
pub const DEFAULT_MAX_IDLE: usize = 4;

/// The shared internal state of the pool (shared through an [`Arc`] because the return callback of
/// [`SessionLease`] refers to it).
struct Shared<P: ConnectionProvider> {
    provider: P,
    profile: ConnectionProfile,
    credential: Option<Credential>,
    timeout: Duration,
    /// Reusable sessions in the idle state (up to `max_idle`).
    idle: Mutex<Vec<P::Session>>,
    max_idle: usize,
    /// Whether this pool has been invalidated (#1593). Once set, it never goes back.
    retired: AtomicBool,
}

impl<P: ConnectionProvider> Shared<P> {
    /// Establishes one new session.
    fn connect_one(&self) -> Result<P::Session, AppError> {
        self.provider
            .connect(&self.profile, self.credential.as_ref(), self.timeout)
    }

    /// Takes out a reusable idle session if there is one, and otherwise connects anew.
    ///
    /// If invalidated ([`ConnectionPool::retire`]), nothing is lent. **The exit of sessions is this
    /// one place** (`with_session_read` / `with_session_write` / `acquire_lease` all pass through
    /// here), so blocking it makes even a running job that still holds this pool fail from its
    /// next operation (#1593).
    fn checkout(&self) -> Result<P::Session, AppError> {
        self.checkout_with(true)
    }

    /// [`checkout`](Self::checkout), but with `reuse_idle == false` it always connects anew and
    /// leaves the idle sessions alone. The read retry uses that (#3335): a session on loan that a
    /// parallel operation returns between the drop of the idle sessions and the retry may have
    /// died in the same disconnection (a WPD `stat` of the device root succeeds without talking
    /// to the device), and the retry must not pick it.
    fn checkout_with(&self, reuse_idle: bool) -> Result<P::Session, AppError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(AppError::FileSystemRetired(self.profile.endpoint_url()));
        }
        if reuse_idle && let Some(session) = self.idle.lock().ok().and_then(|mut g| g.pop()) {
            return Ok(session);
        }
        self.connect_one()
    }

    /// Returns a healthy session to the pool (anything over the limit is dropped and closed).
    ///
    /// If invalidated, it is **closed instead of being put back in the pool**. Leases on loan are
    /// outside the scope of [`ConnectionPool::retire`] (so as not to break a transfer midway), and
    /// the return happens after the retire. If it were accepted here, a live session would revive
    /// on the endpoint that was supposed to have been released (#1593). Also, a session that the
    /// provider judges not reusable ([`ConnectionProvider::is_reusable`]) is closed rather than
    /// returned, even if the error was not of a disconnect kind.
    fn checkin(&self, session: P::Session) {
        if self.retired.load(Ordering::Acquire) {
            return;
        }
        if !self.provider.is_reusable(&session) {
            return;
        }
        if let Ok(mut guard) = self.idle.lock()
            && guard.len() < self.max_idle
        {
            guard.push(session);
        }
        // On a lock failure or when over the limit, drop the session (closes the connection).
    }

    /// Closes every idle session. Sessions on loan are not touched.
    ///
    /// Called by [`ConnectionPool::retire`] and on a fatal disconnection (#3335): the idle
    /// sessions share the endpoint of the one that broke, and after a replug or a server restart
    /// they are dead too. Keeping them would make the read retry pick one of them instead of
    /// connecting anew, and the next write would fail on another.
    fn drop_idle(&self) {
        // Dropping while holding the lock would block other threads' checkout for the whole time
        // the session is being cleaned up (socket close). Take them out and then drop outside the
        // lock.
        let sessions = match self.idle.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(_) => return,
        };
        drop(sessions);
    }
}

/// The connection pool for one endpoint. See the module documentation for details.
pub struct ConnectionPool<P: ConnectionProvider> {
    shared: Arc<Shared<P>>,
}

impl<P: ConnectionProvider> ConnectionPool<P> {
    /// Builds a pool (does not connect at this point).
    pub fn new(provider: P, profile: ConnectionProfile, credential: Option<Credential>) -> Self {
        Self::with_config(
            provider,
            profile,
            credential,
            DEFAULT_TIMEOUT,
            DEFAULT_MAX_IDLE,
        )
    }

    /// Builds a pool with the timeout and the idle limit specified explicitly.
    pub fn with_config(
        provider: P,
        profile: ConnectionProfile,
        credential: Option<Credential>,
        timeout: Duration,
        max_idle: usize,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                provider,
                profile,
                credential,
                timeout,
                idle: Mutex::new(Vec::new()),
                max_idle,
                retired: AtomicBool::new(false),
            }),
        }
    }

    /// Borrows the profile of the endpoint this pool connects to (#2714).
    pub fn profile(&self) -> &ConnectionProfile {
        &self.shared.profile
    }

    /// Borrows the contained provider (used by the bridge layer to call unit operations).
    pub fn provider(&self) -> &P {
        &self.shared.provider
    }

    /// Runs a **read (idempotent)** operation by borrowing a session. On a disconnect, it
    /// reconnects once and retries.
    ///
    /// On success the healthy session is returned to the pool. If `op` returns an error for which
    /// [`is_fatal_disconnect`](ConnectionProvider::is_fatal_disconnect) holds, that session and
    /// all the idle ones are discarded, it reconnects once and retries `op` (automatic recovery
    /// from a disconnect). A
    /// non-disconnect error is propagated as is after the session is returned.
    ///
    /// **`op` must be idempotent (no side effects / safe to re-run)**. For operations with side
    /// effects use [`with_session_write`](Self::with_session_write).
    pub fn with_session_read<F, R>(&self, op: F) -> Result<R, AppError>
    where
        F: Fn(&P::Session) -> Result<R, AppError>,
    {
        // Two rounds: if a disconnect is detected in the first round, reconnect and retry in the
        // second. The second round always opens a new connection, not an idle session
        // (`checkout_with`).
        for attempt in 0..2 {
            let session = self.shared.checkout_with(attempt == 0)?;
            match op(&session) {
                Ok(value) => {
                    self.shared.checkin(session);
                    return Ok(value);
                }
                Err(err) if self.shared.provider.is_fatal_disconnect(&err) => {
                    // Discard the disconnected session (do not return it to the pool), and the
                    // idle ones with it: they died in the same disconnection, and the retry must
                    // connect anew rather than take one of them (#3335).
                    drop(session);
                    self.shared.drop_idle();
                    if attempt == 1 {
                        return Err(err);
                    }
                    // First round: loop to reconnect → retry.
                }
                Err(err) => {
                    // Non-disconnect error: the session is healthy, so return it to the pool.
                    self.shared.checkin(session);
                    return Err(err);
                }
            }
        }
        unreachable!("with_session_read loop always returns within 2 attempts")
    }

    /// Runs an operation **with side effects (a write)** exactly once by borrowing a session (no
    /// automatic re-run).
    ///
    /// Runs `op` only once, and on success returns the healthy session to the pool. On a
    /// disconnect error it discards the session and all the idle ones and propagates the error
    /// (**does not re-run**).
    /// This is to avoid re-running the same operation on a fresh session and causing a double copy
    /// or the like when only the reply is cut off right after the server has committed the work.
    /// The caller (the job) retries explicitly when needed. A non-disconnect error is propagated
    /// after the session is returned.
    pub fn with_session_write<F, R>(&self, op: F) -> Result<R, AppError>
    where
        F: FnOnce(&P::Session) -> Result<R, AppError>,
    {
        let session = self.shared.checkout()?;
        match op(&session) {
            Ok(value) => {
                self.shared.checkin(session);
                Ok(value)
            }
            Err(err) if self.shared.provider.is_fatal_disconnect(&err) => {
                // Discard the disconnected session and the idle ones (#3335, see
                // `Shared::drop_idle`), so the next operation connects anew. Do not re-run
                // (prevents double application of side effects).
                drop(session);
                self.shared.drop_idle();
                Err(err)
            }
            Err(err) => {
                self.shared.checkin(session);
                Err(err)
            }
        }
    }

    /// Closes all the idle sessions held (the internal processing of [`retire`](Self::retire)).
    ///
    /// Sessions on loan (during `with_session_*` or while a [`SessionLease`] is held) are out of
    /// scope. So as not to tear the connection away midway through a transfer and break its I/O,
    /// only the idle ones are intentionally closed (the ones on loan are closed by `checkin` as
    /// invalidated when they are returned).
    ///
    /// **Not exposed outside.** On its own this only "releases the current connections" and does
    /// not forbid later use, so if it were used for "Disconnect" in the connection management UI,
    /// operations would still go through on an FS that a tab or a running job holds (#1593). Keep
    /// the entry for releasing a pool to the single one, `retire`.
    fn close_idle(&self) {
        self.shared.drop_idle();
    }

    /// **Permanently invalidates this pool** ("Disconnect" and "Delete" of the connection
    /// management UI, #1593).
    ///
    /// It not only closes the idle connections currently open but also **forbids later lending**.
    /// Even after it is removed from the holder's cache, tabs and running jobs keep holding the
    /// `Arc`, and this is the only means to reach them (afterwards
    /// [`AppError::FileSystemRetired`]).
    ///
    /// Sessions on loan are **not taken away** (so as not to tear the connection away midway
    /// through a transfer and break its I/O). The ones returned are closed by `checkin`, so they
    /// never go back into the pool to be reused.
    ///
    /// When the same endpoint is opened again, the holder creates a **new pool** from the saved
    /// profile (`resolve`). A retired pool never revives.
    pub fn retire(&self) {
        self.shared.retired.store(true, Ordering::Release);
        self.close_idle();
    }

    /// For tests: the number of idle sessions remaining in the pool.
    ///
    /// "Whether a returned session entered the pool" cannot be observed from the lending entry
    /// (if invalidated, the lending itself is refused, so even if `checkin` is reverted to a
    /// pass-through, the assertions on the lending side do not change). To inspect a return after
    /// retire, look at this directly.
    #[cfg(test)]
    pub(crate) fn idle_count(&self) -> usize {
        self.shared.idle.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// Lends one session as a [`SessionLease`] for a transfer (read/write).
    ///
    /// When the reader / writer holding the lease is dropped, **if healthy** the session is
    /// returned to the pool and reused by the next transfer (preventing SSH/FTP reconnection and
    /// re-authentication every time in a multi-file transfer). If the session breaks through an
    /// I/O failure, the provider side calls [`SessionLease::poison`] to suppress the return. A
    /// transfer does not automatically retry on a disconnect, because the stream is evaluated
    /// lazily.
    pub fn acquire_lease(&self) -> Result<SessionLease<P::Session>, AppError> {
        let session = self.shared.checkout()?;
        let shared = self.shared.clone();
        Ok(SessionLease::new(
            session,
            Box::new(move |session| shared.checkin(session)),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::connection_filesystem::mock::{MockConnectionProvider, MockRemote};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn profile() -> ConnectionProfile {
        ConnectionProfile {
            scheme: "mock".to_string(),
            host: "host".to_string(),
            port: None,
            path: None,
            username: Some("u".to_string()),
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    #[test]
    fn test_lazy_connect_does_not_connect_on_construction() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        assert_eq!(
            connects.load(Ordering::SeqCst),
            0,
            "does not connect at construction"
        );
        // Connects only once, at the first operation.
        pool.with_session_read(|s| pool.provider().list_dir(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_session_is_reused_across_operations() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        for _ in 0..5 {
            pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
                .unwrap();
        }
        // Only one connection for 5 operations (the idle session is reused).
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_read_reconnects_once_on_fatal_disconnect() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool =
            ConnectionPool::new(MockConnectionProvider::new(remote.clone()), profile(), None);
        // Establish the connection with the first operation.
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        // Make the next read "disconnect only once". The pool should reconnect and succeed.
        let calls = AtomicUsize::new(0);
        let result = pool.with_session_read(|s| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                // First time: simulate a disconnect (put this session into a dead state).
                remote.kill_session(s);
            }
            pool.provider().stat(s, Path::new("/"))
        });
        assert!(result.is_ok(), "it should reconnect and recover");
        // It reconnected once more (2 in total).
        assert_eq!(connects.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_non_disconnect_error_propagates_without_reconnect() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        // The stat of a nonexistent path is PathNotFound (not a disconnect) → do not reconnect.
        let result = pool.with_session_read(|s| pool.provider().stat(s, Path::new("/nope")));
        assert!(matches!(result, Err(AppError::PathNotFound(_))));
        assert_eq!(connects.load(Ordering::SeqCst), 1, "does not reconnect");
    }

    #[test]
    fn test_write_op_is_not_retried_on_disconnect() {
        // P1: An operation with side effects is not automatically re-run even on a disconnect
        // (prevents double application).
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool =
            ConnectionPool::new(MockConnectionProvider::new(remote.clone()), profile(), None);
        // Establish a connection (one in idle).
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        // Write kind: even if a disconnect occurs inside op it is not re-run, and the error is
        // returned as is.
        let calls = AtomicUsize::new(0);
        let result = pool.with_session_write(|s| {
            calls.fetch_add(1, Ordering::SeqCst);
            remote.kill_session(s);
            pool.provider().delete_one(s, Path::new("/"))
        });
        assert!(result.is_err(), "the disconnect error is propagated as is");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "op is executed only once");
        assert_eq!(connects.load(Ordering::SeqCst), 1, "does not reconnect");
    }

    #[test]
    fn test_lease_returns_session_to_pool_on_drop() {
        // P2: On a healthy end the lease puts the session back in the pool, and it is reused by
        // the next acquisition.
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        {
            let _lease = pool.acquire_lease().unwrap(); // take it out of idle
        } // healthy return on drop → back to idle

        // The session the lease returned is reused, so no reconnection happens.
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            1,
            "reused because the lease returned it"
        );
    }

    #[test]
    fn test_close_idle_closes_sessions_and_next_op_reconnects() {
        // #1329: "Disconnect" closes the idle sessions. The pool does not die, and the next
        // operation reconnects.
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        // Without a disconnect it is reused, so connections do not increase (contrast).
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            1,
            "reused before the disconnect"
        );

        pool.close_idle();

        // Idle is now empty, so the next operation makes a new connection.
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            2,
            "after the disconnect it reconnects and then continues"
        );
    }

    #[test]
    fn test_close_idle_on_never_connected_pool_is_noop() {
        // Calling a disconnect on a never-connected pool does nothing (and does not connect).
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.close_idle();
        assert_eq!(connects.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_close_idle_does_not_steal_a_leased_session() {
        // A session on loan is out of scope for a disconnect. When the lease is dropped it returns
        // to the pool and is reused.
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        {
            let _lease = pool.acquire_lease().unwrap(); // lend the first one (idle is empty)
            assert_eq!(connects.load(Ordering::SeqCst), 1);
            pool.close_idle(); // does not touch the one on loan
        } // healthy return on drop → back to idle

        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            1,
            "the session on loan is not closed and is reused"
        );
    }

    // ─── retire (#1593) ───────────────────────────────────────────────────

    /// A retired pool refuses at **all three lending entries**.
    ///
    /// `with_session_read` / `with_session_write` / `acquire_lease` pass through the same
    /// `checkout`, but that is an implementation detail and not the contract. All three are checked
    /// to stop, here, the breakage in the form "it was disconnected yet operations still work" if
    /// one of them ever takes a different route.
    #[test]
    fn test_retired_pool_refuses_every_way_of_taking_a_session() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.retire();

        let read = pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")));
        assert!(matches!(read, Err(AppError::FileSystemRetired(_))));
        let write = pool.with_session_write(|s| pool.provider().create_dir(s, Path::new("/x")));
        assert!(matches!(write, Err(AppError::FileSystemRetired(_))));
        assert!(matches!(
            pool.acquire_lease().err(),
            Some(AppError::FileSystemRetired(_))
        ));
        assert_eq!(
            connects.load(Ordering::SeqCst),
            0,
            "after invalidation it does not even attempt a connection"
        );
    }

    /// The error conveys even **which endpoint was released**. If this is empty, then with several
    /// connections open it is not clear from the screen which one was cut.
    #[test]
    fn test_retired_pool_names_the_endpoint_it_released() {
        let pool = ConnectionPool::new(
            MockConnectionProvider::new(MockRemote::with_dirs(&["/"])),
            ConnectionProfile {
                port: Some(2222),
                ..profile()
            },
            None,
        );
        pool.retire();
        match pool.acquire_lease() {
            Err(AppError::FileSystemRetired(endpoint)) => {
                assert_eq!(endpoint, "mock://host:2222");
            }
            _ => panic!("it should fail as invalidated"),
        }
    }

    /// **A lease that comes back during a transfer is not put back in the pool** (the acceptance
    /// condition of #1593).
    ///
    /// retire does not take away sessions on loan (so as not to break a transfer midway), so the
    /// return always happens after the retire. If it were accepted here, a live session would be
    /// left on the endpoint that was supposed to have been released, and `close_idle` alone could
    /// never close it.
    #[test]
    fn test_lease_returned_after_retire_is_not_pooled() {
        let remote = MockRemote::with_dirs(&["/"]);
        let sessions = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        {
            let _lease = pool.acquire_lease().unwrap();
            assert_eq!(sessions.load(Ordering::SeqCst), 1);
            pool.retire(); // disconnected during the transfer
            assert_eq!(pool.idle_count(), 0, "the one on loan is not taken away");
        } // the return runs on drop

        assert_eq!(
            pool.idle_count(),
            0,
            "a session that returns after invalidation is closed, not put into the pool"
        );
        assert!(matches!(
            pool.acquire_lease().err(),
            Some(AppError::FileSystemRetired(_))
        ));
    }

    /// retire **never goes back**. Reopening the same endpoint after a disconnect is the job of the
    /// new pool the holder creates, and this instance does not revive.
    #[test]
    fn test_retire_is_permanent_and_idempotent() {
        let remote = MockRemote::with_dirs(&["/"]);
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .expect("usable before invalidation");
        pool.retire();
        pool.retire(); // calling it twice does not break it
        pool.close_idle();
        assert!(matches!(
            pool.with_session_read(|s| pool.provider().stat(s, Path::new("/"))),
            Err(AppError::FileSystemRetired(_))
        ));
    }

    #[test]
    fn test_poisoned_lease_discards_session() {
        // P2: A poisoned lease does not return the session, and the next acquisition reconnects.
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        {
            let mut lease = pool.acquire_lease().unwrap();
            lease.poison(); // simulate an I/O failure → suppress the return
        }

        // It was not returned, so the next acquisition makes a new connection.
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            2,
            "discarded by poison → reconnect"
        );
    }

    /// Fails when: `checkin` does not look at `is_reusable` (a session returned after a
    /// non-disconnect error goes back into the pool).
    #[test]
    fn test_unreusable_session_is_closed_after_a_non_disconnect_error() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool =
            ConnectionPool::new(MockConnectionProvider::new(remote.clone()), profile(), None);
        let result: Result<(), AppError> = pool.with_session_write(|s| {
            remote.spoil_session(s);
            Err(AppError::PathNotFound("/nope".to_string()))
        });
        assert!(matches!(result, Err(AppError::PathNotFound(_))));
        assert_eq!(
            pool.idle_count(),
            0,
            "a non-reusable session is not returned"
        );
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            2,
            "it was closed, so it reconnects"
        );
    }

    /// Fails when: the `checkin` of the lease return callback does not look at `is_reusable`.
    #[test]
    fn test_unreusable_session_is_closed_on_lease_return() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool =
            ConnectionPool::new(MockConnectionProvider::new(remote.clone()), profile(), None);
        {
            let lease = pool.acquire_lease().unwrap();
            remote.spoil_session(lease.get());
        }
        assert_eq!(pool.idle_count(), 0);
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            2,
            "it was closed, so it reconnects"
        );
    }

    // ─── stale idle sessions after a disconnection (#3335) ───────────────

    /// Puts two sessions in the idle list, both killed as a replug would kill them.
    fn pool_with_two_dead_idle_sessions(
        remote: &MockRemote,
    ) -> ConnectionPool<MockConnectionProvider> {
        let pool =
            ConnectionPool::new(MockConnectionProvider::new(remote.clone()), profile(), None);
        {
            let a = pool.acquire_lease().unwrap();
            let b = pool.acquire_lease().unwrap();
            remote.kill_session(a.get());
            remote.kill_session(b.get());
        } // both leases return them (a dead session is still reusable to the pool's eyes)
        assert_eq!(pool.idle_count(), 2);
        pool
    }

    /// Fails when: the read retry takes the other dead idle session instead of connecting anew
    /// (the first read after a replug failed with an error, #3335).
    #[test]
    fn test_read_retry_does_not_reuse_another_dead_idle_session() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = pool_with_two_dead_idle_sessions(&remote);
        assert_eq!(connects.load(Ordering::SeqCst), 2);

        let calls = AtomicUsize::new(0);
        let result = pool.with_session_read(|s| {
            calls.fetch_add(1, Ordering::SeqCst);
            pool.provider().stat(s, Path::new("/"))
        });
        assert!(result.is_ok(), "the retry runs on a new connection");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one dead round, one good");
        assert_eq!(
            connects.load(Ordering::SeqCst),
            3,
            "exactly one new connection"
        );
        assert_eq!(pool.idle_count(), 1, "only the new session is kept");
    }

    /// Fails when: a disconnection on a write leaves the other dead idle sessions in the pool, so
    /// the next operation fails on one of them.
    #[test]
    fn test_write_disconnect_drops_idle_sessions_without_rerunning() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = pool_with_two_dead_idle_sessions(&remote);

        let calls = AtomicUsize::new(0);
        let result = pool.with_session_write(|s| {
            calls.fetch_add(1, Ordering::SeqCst);
            pool.provider().create_dir(s, Path::new("/x"))
        });
        assert!(result.is_err(), "the disconnection is reported");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "a write is not re-run");
        assert_eq!(
            pool.idle_count(),
            0,
            "the other dead idle session is dropped"
        );

        pool.with_session_write(|s| pool.provider().create_dir(s, Path::new("/x")))
            .expect("the next write connects anew");
        assert_eq!(connects.load(Ordering::SeqCst), 3);
    }

    /// Fails when: the retry's checkout takes an idle session (one that a parallel operation
    /// returned after the drop, PR#3340 review P2) instead of connecting anew, or skips the
    /// retired check.
    #[test]
    fn test_retry_checkout_connects_anew_even_with_an_idle_session() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        {
            let _returned_meanwhile = pool.acquire_lease().unwrap();
        }
        assert_eq!(pool.idle_count(), 1);
        let fresh = pool.shared.checkout_with(false).unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            2,
            "a new connection is opened"
        );
        assert_eq!(pool.idle_count(), 1, "the idle session is not taken");
        drop(fresh);

        pool.retire();
        assert!(matches!(
            pool.shared.checkout_with(false).err(),
            Some(AppError::FileSystemRetired(_))
        ));
        assert_eq!(connects.load(Ordering::SeqCst), 2);
    }

    /// Fails when: a poisoned transfer lease also drops the idle sessions. A lease is poisoned on
    /// any I/O failure, not only a disconnection, so it lets go of its own session only.
    #[test]
    fn test_poisoned_lease_keeps_the_other_idle_sessions() {
        let remote = MockRemote::with_dirs(&["/"]);
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        {
            let _a = pool.acquire_lease().unwrap();
            let _b = pool.acquire_lease().unwrap();
        }
        assert_eq!(pool.idle_count(), 2);
        {
            let mut lease = pool.acquire_lease().unwrap();
            lease.poison();
        }
        assert_eq!(pool.idle_count(), 1, "only the poisoned session is gone");
    }

    /// Fails when: idle sessions are dropped on any error, not only on a disconnection (contrast).
    #[test]
    fn test_non_disconnect_error_keeps_idle_sessions() {
        let remote = MockRemote::with_dirs(&["/"]);
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        {
            let _a = pool.acquire_lease().unwrap();
            let _b = pool.acquire_lease().unwrap();
        }
        assert_eq!(pool.idle_count(), 2);
        let result = pool.with_session_read(|s| pool.provider().stat(s, Path::new("/nope")));
        assert!(matches!(result, Err(AppError::PathNotFound(_))));
        assert_eq!(pool.idle_count(), 2, "a healthy pool keeps its sessions");
    }

    /// Fails when: the `checkin` on the success path does not look at `is_reusable`.
    #[test]
    fn test_unreusable_session_is_closed_after_success() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool =
            ConnectionPool::new(MockConnectionProvider::new(remote.clone()), profile(), None);
        pool.with_session_read(|s| {
            remote.spoil_session(s);
            pool.provider().stat(s, Path::new("/"))
        })
        .unwrap();
        assert_eq!(pool.idle_count(), 0);
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            2,
            "it was closed, so it reconnects"
        );
    }
}
