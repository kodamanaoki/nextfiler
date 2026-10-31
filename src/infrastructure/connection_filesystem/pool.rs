//! 接続型 FS の接続プール（#890）。
//!
//! 1 プールが 1 エンドポイント（1 つの [`ConnectionProfile`]）に対応し、その接続ライフサイクル
//! を一手に担う:
//!
//! - **遅延接続**: 最初の操作時に接続を確立する（構築時には繋がない）。
//! - **再利用**: 借用した健全なセッションはプールへ返し（`max_idle` 本まで）、次の操作で使い回す。
//!   転送（read/write）も [`SessionLease`] 経由で健全終了時にプールへ戻す。
//!   provider が再利用不可と判断したセッション（[`ConnectionProvider::is_reusable`]）は返却時に閉じる。
//! - **切断検出＋再接続（読み取り系のみ）**: 冪等な**読み取り操作**が
//!   [`ConnectionProvider::is_fatal_disconnect`] なエラーを返したときだけ、そのセッションを捨てて
//!   1 回だけ再接続し再試行する（[`with_session_read`](ConnectionPool::with_session_read)）。
//!   **副作用を伴う書き込み操作は自動再実行しない**（[`with_session_write`](ConnectionPool::with_session_write)）。
//!   サーバー側で処理が確定した直後の切断で二重実行（二重コピー等）や偽 `AlreadyExists` /
//!   `PathNotFound` を起こさないため。
//! - **タイムアウト**: [`ConnectionProvider::connect`] へ渡し、下層ソケットに適用させる。
//!
//! 同期実装（共有アイドルプールを `Mutex` で保護）。async は挟まない
//! （[`ConnectionProvider`] の設計方針を参照）。返却手段を [`SessionLease`] へ注入するため、
//! 内部状態は [`Arc`] 共有する。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::{ConnectionProvider, SessionLease};
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 既定の操作タイムアウト。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// 既定で保持するアイドルセッションの上限本数。
pub const DEFAULT_MAX_IDLE: usize = 4;

/// プールの共有内部状態（[`SessionLease`] の返却コールバックが参照するため [`Arc`] 共有する）。
struct Shared<P: ConnectionProvider> {
    provider: P,
    profile: ConnectionProfile,
    credential: Option<Credential>,
    timeout: Duration,
    /// アイドル状態の再利用可能セッション（`max_idle` 本まで）。
    idle: Mutex<Vec<P::Session>>,
    max_idle: usize,
    /// このプールは無効化済みか（#1593）。一度立てたら戻らない。
    retired: AtomicBool,
}

impl<P: ConnectionProvider> Shared<P> {
    /// 新しいセッションを 1 本確立する。
    fn connect_one(&self) -> Result<P::Session, AppError> {
        self.provider
            .connect(&self.profile, self.credential.as_ref(), self.timeout)
    }

    /// 再利用可能なアイドルセッションがあれば取り出し、無ければ新規接続する。
    ///
    /// 無効化済み（[`ConnectionPool::retire`]）なら何も貸さない。**セッションの出口はここ 1 か所**
    /// （`with_session_read` / `with_session_write` / `acquire_lease` はすべてここを通る）なので、
    /// 塞げばこのプールを掴んだままの実行中ジョブも次の操作から失敗する（#1593）。
    fn checkout(&self) -> Result<P::Session, AppError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(AppError::FileSystemRetired(self.profile.endpoint_url()));
        }
        if let Some(session) = self.idle.lock().ok().and_then(|mut g| g.pop()) {
            return Ok(session);
        }
        self.connect_one()
    }

    /// 健全なセッションをプールへ返す（上限超過分は drop して閉じる）。
    ///
    /// 無効化済みなら**プールへ戻さず閉じる**。貸出中のリースは
    /// [`ConnectionPool::retire`] の対象外（転送を途中で壊さないため）で、返却は retire の
    /// あとに起きる。ここで受け取ってしまうと、手放したはずのエンドポイントに生きた
    /// セッションが復活する（#1593）。また provider が再利用不可（[`ConnectionProvider::is_reusable`]）
    /// と判断したセッションも、切断種別のエラーでなくても返さず閉じる。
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
        // ロック失敗・上限超過時は session を drop（接続を閉じる）。
    }
}

/// 1 エンドポイントへの接続プール。詳細はモジュールドキュメントを参照。
pub struct ConnectionPool<P: ConnectionProvider> {
    shared: Arc<Shared<P>>,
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

    /// このプールが接続するエンドポイントのプロファイルを借用する（#2714）。
    pub fn profile(&self) -> &ConnectionProfile {
        &self.shared.profile
    }

    /// 内包する provider を借用する（ブリッジ層が単位操作を呼ぶために使う）。
    pub fn provider(&self) -> &P {
        &self.shared.provider
    }

    /// **読み取り（冪等）**操作をセッションを借用して実行する。切断時は 1 回だけ再接続して再試行する。
    ///
    /// 成功時は健全なセッションをプールへ返す。`op` が
    /// [`is_fatal_disconnect`](ConnectionProvider::is_fatal_disconnect) なエラーを返した場合は、
    /// そのセッションを捨てて 1 回だけ再接続し `op` を再試行する（切断からの自動回復）。
    /// 非切断エラーはセッションを返したうえでそのまま伝播する。
    ///
    /// **`op` は冪等（副作用なし／再実行しても安全）でなければならない**。副作用を伴う操作は
    /// [`with_session_write`](Self::with_session_write) を使うこと。
    pub fn with_session_read<F, R>(&self, op: F) -> Result<R, AppError>
    where
        F: Fn(&P::Session) -> Result<R, AppError>,
    {
        // 2 周: 1 周目で切断を検知したら 2 周目で再接続して再試行する。
        for attempt in 0..2 {
            let session = self.shared.checkout()?;
            match op(&session) {
                Ok(value) => {
                    self.shared.checkin(session);
                    return Ok(value);
                }
                Err(err) if self.shared.provider.is_fatal_disconnect(&err) => {
                    // 切断セッションは捨てる（プールへ返さない）。
                    drop(session);
                    if attempt == 1 {
                        return Err(err);
                    }
                    // 1 周目: ループして再接続 → 再試行。
                }
                Err(err) => {
                    // 非切断エラー: セッションは健全なのでプールへ返す。
                    self.shared.checkin(session);
                    return Err(err);
                }
            }
        }
        unreachable!("with_session_read loop always returns within 2 attempts")
    }

    /// **副作用を伴う（書き込み）**操作をセッションを借用して 1 回だけ実行する（自動再実行しない）。
    ///
    /// `op` を 1 度だけ実行し、成功なら健全なセッションをプールへ返す。切断エラー時はセッションを
    /// 破棄してエラーを伝播する（**再実行しない**）。サーバー側で処理が確定した直後に応答だけ切断
    /// された場合に、fresh session で同じ操作を再実行して二重コピー等を起こすのを避けるため。
    /// 呼び出し側（ジョブ）が必要に応じて明示的に再試行する。非切断エラーはセッションを返して伝播する。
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
                // 切断セッションは破棄する。再実行はしない（副作用の二重適用を防ぐ）。
                drop(session);
                Err(err)
            }
            Err(err) => {
                self.shared.checkin(session);
                Err(err)
            }
        }
    }

    /// 保持しているアイドルセッションをすべて閉じる（[`retire`](Self::retire) の内部処理）。
    ///
    /// 貸出中（`with_session_*` の実行中・[`SessionLease`] 保持中）のセッションは対象外。
    /// 転送の途中で接続を引き剥がして I/O を壊さないため、意図的にアイドル分だけを閉じる
    /// （貸出中のぶんは、返却時に `checkin` が無効化済みとして閉じる）。
    ///
    /// **外へは公開しない。** これ単体は「今の接続を手放す」だけで以後の利用を禁じないため、
    /// 接続管理 UI の「切断」に使うと、タブや実行中ジョブが掴んだままの FS でそのまま操作が
    /// 通ってしまう（#1593）。プールを手放す入口は `retire` の 1 つに保つ。
    fn close_idle(&self) {
        // ロックを握ったまま drop すると、セッションの後始末（ソケットクローズ）の間ずっと
        // 他スレッドの checkout を止めることになる。取り出してからロック外で drop する。
        let sessions = match self.shared.idle.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(_) => return,
        };
        drop(sessions);
    }

    /// **このプールを恒久的に無効化する**（接続管理 UI の「切断」「削除」#1593）。
    ///
    /// 今張っているアイドル接続を閉じるだけでなく、**以後の貸出を禁じる**。ホルダーの
    /// キャッシュから外しても、タブと実行中ジョブは `Arc` を掴んだままで、そちらへ届く手段は
    /// これしかない（以後は [`AppError::FileSystemRetired`]）。
    ///
    /// 貸出中のセッションは**奪わない**（転送の途中で接続を引き剥がして I/O を壊さないため）。
    /// 返却されたぶんは `checkin` が閉じるので、プールへ戻って再利用されることはない。
    ///
    /// 同じエンドポイントを開き直すと、ホルダーが保存済みプロファイルから**新しいプール**を
    /// 作る（`resolve`）。retire したプールが復活することはない。
    pub fn retire(&self) {
        self.shared.retired.store(true, Ordering::Release);
        self.close_idle();
    }

    /// テスト用: プールに残っているアイドルセッションの本数。
    ///
    /// 「返却されたセッションがプールへ入ったか」は貸出の入口からは観測できない
    /// （無効化済みなら貸出そのものが拒否されるため、`checkin` を素通しに戻しても
    /// 貸出側のアサーションは変わらない）。retire 後の返却を検査するにはここを直接見る。
    #[cfg(test)]
    pub(crate) fn idle_count(&self) -> usize {
        self.shared.idle.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// 転送（read/write）用に、1 本のセッションを [`SessionLease`] として貸し出す。
    ///
    /// リースを保持するリーダー／ライターが drop されると、**健全なら**セッションはプールへ返却
    /// されて次の転送で再利用される（複数ファイル転送で毎回 SSH/FTP 再接続・再認証するのを防ぐ）。
    /// I/O 失敗でセッションが壊れた場合は、provider 側が [`SessionLease::poison`] を呼んで返却を
    /// 抑止する。転送はストリームが遅延評価のため、切断時の自動再試行は行わない。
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
        assert_eq!(connects.load(Ordering::SeqCst), 0, "構築時は接続しない");
        // 最初の操作で 1 回だけ接続する。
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
        // 5 操作で接続は 1 回だけ（アイドルセッションを再利用）。
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_read_reconnects_once_on_fatal_disconnect() {
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool =
            ConnectionPool::new(MockConnectionProvider::new(remote.clone()), profile(), None);
        // 1 回目の操作で接続を確立。
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        // 次の読み取りを「1 回だけ切断」させる。プールが再接続して成功するはず。
        let calls = AtomicUsize::new(0);
        let result = pool.with_session_read(|s| {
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
        let result = pool.with_session_read(|s| pool.provider().stat(s, Path::new("/nope")));
        assert!(matches!(result, Err(AppError::PathNotFound(_))));
        assert_eq!(connects.load(Ordering::SeqCst), 1, "再接続しない");
    }

    #[test]
    fn test_write_op_is_not_retried_on_disconnect() {
        // P1: 副作用を伴う操作は切断でも自動再実行しない（二重適用防止）。
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool =
            ConnectionPool::new(MockConnectionProvider::new(remote.clone()), profile(), None);
        // 接続を確立（idle に 1 本）。
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        // 書き込み系: op 内で切断が起きても再実行されず、そのままエラーを返す。
        let calls = AtomicUsize::new(0);
        let result = pool.with_session_write(|s| {
            calls.fetch_add(1, Ordering::SeqCst);
            remote.kill_session(s);
            pool.provider().delete_one(s, Path::new("/"))
        });
        assert!(result.is_err(), "切断エラーをそのまま伝播する");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "op は 1 度だけ実行される");
        assert_eq!(connects.load(Ordering::SeqCst), 1, "再接続しない");
    }

    #[test]
    fn test_lease_returns_session_to_pool_on_drop() {
        // P2: 健全終了時にリースはセッションをプールへ戻し、次の取得で再利用される。
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        {
            let _lease = pool.acquire_lease().unwrap(); // idle から取り出す
        } // drop で健全返却 → idle に戻る

        // リースが戻したセッションを再利用するため、再接続は起きない。
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            1,
            "リースが返したので再利用"
        );
    }

    #[test]
    fn test_close_idle_closes_sessions_and_next_op_reconnects() {
        // #1329: 「切断」はアイドルセッションを閉じる。プールは死なず、次の操作で再接続する。
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        // 切断していなければ再利用されるので接続は増えない（対照）。
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1, "切断前は再利用");

        pool.close_idle();

        // アイドルが空になったので次の操作は新規接続になる。
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            2,
            "切断後は再接続してから続行する"
        );
    }

    #[test]
    fn test_close_idle_on_never_connected_pool_is_noop() {
        // 未接続のプールへ切断を呼んでも何も起きない（接続もしない）。
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.close_idle();
        assert_eq!(connects.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_close_idle_does_not_steal_a_leased_session() {
        // 貸出中のセッションは切断の対象外。リースが drop されたらプールへ戻り、再利用される。
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        {
            let _lease = pool.acquire_lease().unwrap(); // 1 本目を貸し出す（idle は空）
            assert_eq!(connects.load(Ordering::SeqCst), 1);
            pool.close_idle(); // 貸出中の 1 本には触れない
        } // drop で健全返却 → idle へ戻る

        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(
            connects.load(Ordering::SeqCst),
            1,
            "貸出中のセッションは閉じられず再利用される"
        );
    }

    // ─── retire（#1593）────────────────────────────────────────────────

    /// retire したプールは**貸出の入口 3 つすべて**で拒否する。
    ///
    /// `with_session_read` / `with_session_write` / `acquire_lease` は同じ `checkout` を
    /// 通るが、そこは実装の都合であって契約ではない。3 つとも見るのは、将来どれかが別経路に
    /// なったときに「切断したのに操作できる」形で壊れるのを、ここで止めるため。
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
            "無効化後は接続そのものを試みない"
        );
    }

    /// エラーは**どのエンドポイントを手放したのか**まで伝える。ここが空だと、複数接続を
    /// 開いているときにどれが切れたのか画面から分からない。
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
            _ => panic!("無効化済みとして失敗すべき"),
        }
    }

    /// **転送中のリースが返ってきてもプールへ戻さない**（#1593 の受け入れ条件）。
    ///
    /// retire は貸出中のセッションを奪わない（転送を途中で壊さないため）ので、返却は必ず
    /// retire のあとに起きる。ここで受け取ってしまうと、手放したはずのエンドポイントに
    /// 生きたセッションが残り、`close_idle` だけでは決して閉じられない。
    #[test]
    fn test_lease_returned_after_retire_is_not_pooled() {
        let remote = MockRemote::with_dirs(&["/"]);
        let sessions = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        {
            let _lease = pool.acquire_lease().unwrap();
            assert_eq!(sessions.load(Ordering::SeqCst), 1);
            pool.retire(); // 転送中に切断された
            assert_eq!(pool.idle_count(), 0, "貸出中の 1 本は奪わない");
        } // drop で返却が走る

        assert_eq!(
            pool.idle_count(),
            0,
            "無効化後に返ってきたセッションはプールへ入れず閉じる"
        );
        assert!(matches!(
            pool.acquire_lease().err(),
            Some(AppError::FileSystemRetired(_))
        ));
    }

    /// retire は**戻らない**。切断のあと同じエンドポイントを開き直すのは、ホルダーが作る
    /// 新しいプールの仕事で、このインスタンスが復活するわけではない。
    #[test]
    fn test_retire_is_permanent_and_idempotent() {
        let remote = MockRemote::with_dirs(&["/"]);
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .expect("無効化前は使える");
        pool.retire();
        pool.retire(); // 2 回呼んでも壊れない
        pool.close_idle();
        assert!(matches!(
            pool.with_session_read(|s| pool.provider().stat(s, Path::new("/"))),
            Err(AppError::FileSystemRetired(_))
        ));
    }

    #[test]
    fn test_poisoned_lease_discards_session() {
        // P2: poison したリースはセッションを返さず、次の取得は再接続になる。
        let remote = MockRemote::with_dirs(&["/"]);
        let connects = remote.connect_count();
        let pool = ConnectionPool::new(MockConnectionProvider::new(remote), profile(), None);
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        {
            let mut lease = pool.acquire_lease().unwrap();
            lease.poison(); // I/O 失敗を模擬 → 返却を抑止
        }

        // 返却されなかったため、次の取得は新規接続になる。
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 2, "poison で破棄→再接続");
    }

    /// 落ちる条件: `checkin` が `is_reusable` を見ない（非切断エラーで返ったセッションが戻る）。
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
        assert_eq!(pool.idle_count(), 0, "再利用不可なセッションは返さない");
        pool.with_session_read(|s| pool.provider().stat(s, Path::new("/")))
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 2, "閉じたので再接続になる");
    }

    /// 落ちる条件: リース返却コールバックの `checkin` が `is_reusable` を見ない。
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
        assert_eq!(connects.load(Ordering::SeqCst), 2, "閉じたので再接続になる");
    }

    /// 落ちる条件: 成功経路の `checkin` が `is_reusable` を見ない。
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
        assert_eq!(connects.load(Ordering::SeqCst), 2, "閉じたので再接続になる");
    }
}
