//! 接続型 FS の接続プール（#890）。
//!
//! 1 プールが 1 エンドポイント（1 つの [`ConnectionProfile`]）に対応し、その接続ライフサイクル
//! を一手に担う:
//!
//! - **遅延接続**: 最初の操作時に接続を確立する（構築時には繋がない）。
//! - **再利用**: 借用した健全なセッションはプールへ返し（`max_idle` 本まで）、次の操作で使い回す。
//! - **切断検出＋再接続**: 操作が [`ConnectionProvider::is_fatal_disconnect`] なエラーを返したら、
//!   そのセッションを捨てて 1 回だけ再接続し、操作を再試行する。
//! - **タイムアウト**: [`ConnectionProvider::connect`] へ渡し、下層ソケットに適用させる。
//!
//! 同期実装（共有アイドルプールを `Mutex` で保護）。async は挟まない
//! （[`ConnectionProvider`] の設計方針を参照）。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::ConnectionProvider;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use std::sync::Mutex;
use std::time::Duration;

/// 既定の操作タイムアウト。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// 既定で保持するアイドルセッションの上限本数。
pub const DEFAULT_MAX_IDLE: usize = 4;

/// 1 エンドポイントへの接続プール。詳細はモジュールドキュメントを参照。
pub struct ConnectionPool<P: ConnectionProvider> {
    provider: P,
    profile: ConnectionProfile,
    credential: Option<Credential>,
    timeout: Duration,
    /// アイドル状態の再利用可能セッション（`max_idle` 本まで）。
    idle: Mutex<Vec<P::Session>>,
    max_idle: usize,
}

impl<P: ConnectionProvider> ConnectionPool<P> {
    /// プールを構築する（この時点では接続しない）。
    pub fn new(provider: P, profile: ConnectionProfile, credential: Option<Credential>) -> Self {
        Self::with_config(
            provider,
            profile,
            credential,
            DEFAULT_TIMEOUT,
            DEFAULT_MAX_IDLE,
        )
    }

    /// タイムアウトとアイドル上限を明示してプールを構築する。
    pub fn with_config(
        provider: P,
        profile: ConnectionProfile,
        credential: Option<Credential>,
        timeout: Duration,
        max_idle: usize,
    ) -> Self {
        Self {
            provider,
            profile,
            credential,
            timeout,
            idle: Mutex::new(Vec::new()),
            max_idle,
        }
    }

    /// 内包する provider を借用する（ブリッジ層が単位操作を呼ぶために使う）。
    pub fn provider(&self) -> &P {
        &self.provider
    }

    /// 新しいセッションを 1 本確立する。
    fn connect_one(&self) -> Result<P::Session, AppError> {
        self.provider
            .connect(&self.profile, self.credential.as_ref(), self.timeout)
    }

    /// 再利用可能なアイドルセッションがあれば取り出し、無ければ新規接続する。
    fn checkout(&self) -> Result<P::Session, AppError> {
        if let Some(session) = self.idle.lock().ok().and_then(|mut g| g.pop()) {
            return Ok(session);
        }
        self.connect_one()
    }

    /// 健全なセッションをプールへ返す（上限超過分は drop して閉じる）。
    fn checkin(&self, session: P::Session) {
        if let Ok(mut guard) = self.idle.lock()
            && guard.len() < self.max_idle
        {
            guard.push(session);
        }
        // ロック失敗・上限超過時は session を drop（接続を閉じる）。
    }

    /// セッションを借用して単位操作 `op` を実行する。
    ///
    /// 成功時は健全なセッションをプールへ返す。`op` が
    /// [`is_fatal_disconnect`](ConnectionProvider::is_fatal_disconnect) なエラーを返した場合は、
    /// そのセッションを捨てて 1 回だけ再接続し `op` を再試行する（切断からの自動回復）。
    /// 非切断エラーはセッションを返したうえでそのまま伝播する。
    pub fn with_session<F, R>(&self, op: F) -> Result<R, AppError>
    where
        F: Fn(&P::Session) -> Result<R, AppError>,
    {
        // 2 周: 1 周目で切断を検知したら 2 周目で再接続して再試行する。
        for attempt in 0..2 {
            let session = self.checkout()?;
            match op(&session) {
                Ok(value) => {
                    self.checkin(session);
                    return Ok(value);
                }
                Err(err) if self.provider.is_fatal_disconnect(&err) => {
                    // 切断セッションは捨てる（プールへ返さない）。
                    drop(session);
                    if attempt == 1 {
                        return Err(err);
                    }
                    // 1 周目: ループして再接続 → 再試行。
                }
                Err(err) => {
                    // 非切断エラー: セッションは健全なのでプールへ返す。
                    self.checkin(session);
                    return Err(err);
                }
            }
        }
        unreachable!("with_session loop always returns within 2 attempts")
    }

    /// 転送（read/write）用に、所有権ごと 1 本のセッションを取り出す。
    ///
    /// 返したセッションはプールの追跡から外れ、呼び出し側（リーダー／ライター）が転送の間
    /// 占有する。転送は 1 本の接続を占有するため、切断時の自動再試行は行わない
    /// （ストリームは遅延評価で、操作を包み直せないため）。
    pub fn acquire_owned(&self) -> Result<P::Session, AppError> {
        self.checkout()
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
        assert_eq!(connects.load(Ordering::SeqCst), 0, "構築時は接続しない");
        // 最初の操作で 1 回だけ接続する。
        pool.with_session(|s| pool.provider().list_dir(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_session_is_reused_across_operations() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        for _ in 0..5 {
            pool.with_session(|s| pool.provider().stat(s, Path::new("/")))
                .unwrap();
        }
        // 5 操作で接続は 1 回だけ（アイドルセッションを再利用）。
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_reconnects_once_on_fatal_disconnect() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool =
            ConnectionPool::new(MockConnectionProvider::new(remote.clone()), profile(), None);
        // 1 回目の操作で接続を確立。
        pool.with_session(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        // 次の操作を「1 回だけ切断」させる。プールが再接続して成功するはず。
        let calls = AtomicUsize::new(0);
        let result = pool.with_session(|s| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                // 1 回目: 切断をシミュレート（このセッションを死んだ状態にする）。
                remote.kill_session(s);
            }
            pool.provider().stat(s, Path::new("/"))
        });
        assert!(result.is_ok(), "再接続して回復するはず");
        // 追加で 1 回再接続している（合計 2）。
        assert_eq!(connects.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_non_disconnect_error_propagates_without_reconnect() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        // 存在しないパスの stat は PathNotFound（切断ではない）→ 再接続しない。
        let result = pool.with_session(|s| pool.provider().stat(s, Path::new("/nope")));
        assert!(matches!(result, Err(AppError::PathNotFound(_))));
        assert_eq!(connects.load(Ordering::SeqCst), 1, "再接続しない");
    }
}
