//! SFTP 接続の共有ホルダー（#539 Phase 2c）。
//!
//! アプリ全体で 1 インスタンスを [`Arc`] 共有し、スキーム解決（[`FileSystem`] の取得）・
//! 接続プロファイル／資格情報の永続化・ホスト鍵 TOFU を集約する。クラウドの
//! [`CloudFileSystems`](crate::application::navigator::CloudFileSystems) に相当するが、
//! 固定サービス数ではなく**接続先エンドポイント単位**で [`FileSystem`] を遅延生成・キャッシュする。
//!
//! # エンドポイント同一性
//!
//! 資格情報抽象（#885）の [`ConnectionProfile::same_endpoint`] に合わせ、SFTP のエンドポイントは
//! **(host, port)** で識別する（ユーザー名は識別子に含めない）。したがって 1 サーバーにつき 1 組の
//! プロファイル／資格情報を保持する（同一サーバーへ別ユーザーで繋ぐと上書きになる）。多くの用途で
//! サーバーへは単一ユーザーで接続するため、この制限は許容する。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::{Credential, CredentialKind};
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::connection_filesystem::{
    CachedFileSystem, ConnectionFileSystem, ConnectionPool, Registration,
};
use crate::infrastructure::sftp_filesystem::blocking::SftpRuntime;
use crate::infrastructure::sftp_filesystem::host_key::{CapturedHostKey, KnownHostsStore};
use crate::infrastructure::sftp_filesystem::provider::SftpProvider;
use crate::infrastructure::sftp_filesystem::repository::{SFTP_SCHEME, SftpConnectionRepository};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;
use tokio::runtime::Builder;

/// 接続確立・プローブのタイムアウト。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// SFTP 接続の共有ホルダー。
pub struct SftpConnections {
    /// russh の async を駆動する専用 multi-thread ランタイム（アプリ共有の tokio とは独立）。
    /// **遅延生成**する（sftp:// を一度も使わないユーザーではワーカースレッドを立てない）。
    runtime: OnceLock<Arc<SftpRuntime>>,
    /// ホスト鍵 TOFU 用 known_hosts ストア（接続と TOFU プローブで共有）。
    known_hosts: Arc<KnownHostsStore>,
    /// プロファイル（JSON）／資格情報（DPAPI）の永続化。
    repository: SftpConnectionRepository,
    /// エンドポイント（`credential_key`）→ 生成済み [`FileSystem`] のキャッシュ。
    ///
    /// 値を `Arc<dyn FileSystem>` ではなく具象型で持つのは、切断（#1329）でプールの
    /// [`ConnectionFileSystem::disconnect`] を呼ぶため。型消去は取り出すときに行う。
    /// 値の [`Registration`] は、そのインスタンスを作った登録内容（#2877）。
    cache: RwLock<HashMap<String, CachedFileSystem<ConnectionFileSystem<SftpProvider>>>>,
    /// テスト専用: エンドポイント（`credential_key`）→ 差し替える [`FileSystem`]（#2073）。
    ///
    /// `cache` は切断（#1329）のために具象型で持っているのでモックを挿せない。横断集約一覧の
    /// SFTP 行を `resolve_fs` で解決するテストが、別ホストに別インスタンスのモック FS を
    /// 割り当てるための口。`resolve` はこちらを先に見る。
    #[cfg(test)]
    test_overrides: RwLock<HashMap<String, Arc<dyn FileSystem>>>,
}

impl Default for SftpConnections {
    fn default() -> Self {
        Self::new()
    }
}

/// (host, port, user) から SFTP のエンドポイントプロファイルを組み立てる。
/// `path` は None（サーバー上のブラウズパスはエンドポイント識別子に含めない）。
///
/// SFTP の接続 identity を決める**単一ソース**。接続管理 UI（#1329）は編集で接続先が
/// 置き換わったかを [`ConnectionProfile::same_endpoint`] で判定するため、ここから作った
/// プロファイルを使う（判定側で identity の規則を書き写すと必ずずれる）。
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
    /// 既定パスのリポジトリでホルダーを構築する（ランタイムは初回使用時に遅延生成）。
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

    /// テスト用: 一時パスの known_hosts / repository を注入して構築する（実データディレクトリを汚さない）。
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

    /// テスト用: 既定パス・遅延ランタイムのホルダーを `Arc` で返す（配線テストのダミー用）。
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// テスト用: エンドポイント `(host, port)` の FS を差し替える（実接続を作らない）。理由は
    /// [`test_overrides`](Self::test_overrides) の doc。
    #[cfg(test)]
    pub(crate) fn inject_for_test(&self, host: &str, port: u16, fs: Arc<dyn FileSystem>) {
        let key = endpoint_profile(host, port, "").credential_key();
        self.test_overrides.write().unwrap().insert(key, fs);
    }

    /// 専用ランタイムを遅延生成して返す（初回のみ multi-thread ランタイムを立てる）。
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

    /// TOFU 検証に使う known_hosts ストアを借用する。
    pub fn known_hosts(&self) -> &Arc<KnownHostsStore> {
        &self.known_hosts
    }

    /// 新しい provider を作る（runtime と known_hosts は共有）。
    fn new_provider(&self) -> SftpProvider {
        SftpProvider::new(self.runtime(), self.known_hosts.clone())
    }

    /// プロファイルと資格情報から遅延接続の FS を構築する（この時点では繋がない）。
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Credential,
    ) -> Arc<ConnectionFileSystem<SftpProvider>> {
        let pool = ConnectionPool::new(self.new_provider(), profile.clone(), Some(credential));
        Arc::new(ConnectionFileSystem::new(pool))
    }

    /// ホスト鍵だけを取得する（TOFU プローブ）。UI が受理判断に使う。
    pub fn probe_host_key(&self, host: &str, port: u16) -> Result<CapturedHostKey, AppError> {
        self.new_provider()
            .probe_host_key(host, port, CONNECT_TIMEOUT)
    }

    /// ホスト鍵を信頼済みとして記録する（TOFU 受理・鍵更新の確定時）。
    pub fn trust_host_key(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        self.known_hosts.insert(host, port, fingerprint)
    }

    /// 資格情報を事前検証する: 実際に 1 本接続して認証まで通し、成功なら即座に切断する。
    ///
    /// [`register`](Self::register) は遅延接続の [`FileSystem`] を作るため、資格情報が誤っていても
    /// この時点では失敗せず、背景の初回列挙で初めて認証エラーになる（そのときには誤資格情報が
    /// DPAPI 保存・キャッシュ済みになりうる）。接続ダイアログのフローでは register の**前に**本
    /// 関数で認証を確かめ、失敗ならユーザーへ即時に提示して保存・キャッシュを回避する。
    ///
    /// ホスト鍵は [`HostKeyMode::Strict`](super::session) で検証するため、事前に
    /// [`trust_host_key`](Self::trust_host_key) 済みであること（接続ダイアログは TOFU 受理後に呼ぶ）。
    /// TOFU プローブ（[`probe_host_key`](Self::probe_host_key)）と異なり UI スレッド（tokio ランタイム
    /// コンテキスト内）から呼ばれても安全なよう、provider 側で必要に応じスクラッチスレッド経由で
    /// `block_on` する。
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

    /// 接続ダイアログの確立後に呼ぶ: プロファイル（＋任意で資格情報）を永続化し、
    /// [`FileSystem`] を生成してキャッシュし、それを返す。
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
            // 「保存しない」は**状態の宣言**であって「何もしない」ではない。以前保存した
            // `.dat` を残すと、接続を編集してチェックを外しても古いパスワード／鍵で再起動後も
            // 自動再接続できてしまう（#1329 のレビュー指摘）。
            self.repository.delete_credential(&profile)?;
        }
        let key = profile.credential_key();
        let registration = Registration {
            username: profile.username.clone(),
            credential: Some(credential.clone()),
        };
        // 登録内容が変わったときだけ置き換えて旧を retire する（#2877）。同じなら既存を返す
        // ——資格情報を変えない繋ぎ直しで、旧インスタンスを握る実行中のジョブを落とさないため。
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
            // 変わった登録内容で置き換えられた旧インスタンスは無効化する
            // （古い資格情報で通信を続けさせない）。
            old.retire();
        }
        Ok(fs)
    }

    /// 保存済み接続プロファイルの一覧を返す（接続管理 UI #1329 と [`ConnectionRegistry`] 用）。
    pub fn list(&self) -> Vec<ConnectionProfile> {
        self.repository.load_all()
    }

    /// エンドポイント (host, port) の [`FileSystem`] を解決する（[`SchemeProvider`] から呼ぶ）。
    ///
    /// キャッシュヒットならそれを返す。未キャッシュなら保存済み資格情報から遅延生成する（アプリ
    /// 再起動後も保存済み資格情報で再接続できる）。プロファイル／資格情報が未保存なら
    /// [`AppError::ConnectionNotRegistered`] を返し、呼び出し側（ナビゲーション）が接続ダイアログへ誘導する。
    ///
    /// [`SchemeProvider`]: crate::application::navigator scheme dispatch
    pub fn resolve(&self, host: &str, port: u16) -> Result<Arc<dyn FileSystem>, AppError> {
        let key = endpoint_profile(host, port, "").credential_key();
        #[cfg(test)]
        if let Some(fs) = self.test_overrides.read().unwrap().get(&key) {
            return Ok(fs.clone());
        }
        if let Some((fs, _)) = self.cache.read().unwrap().get(&key) {
            return Ok(fs.clone());
        }
        // 保存済みプロファイルを (host, port) で引く。
        let profile = self
            .repository
            .load_all()
            .into_iter()
            .find(|p| p.host == host && p.port == Some(port));
        let Some(profile) = profile else {
            return Err(AppError::ConnectionNotRegistered(format!(
                "sftp://{host}:{port}"
            )));
        };
        let Some(credential) = self.repository.load_credential(&profile) else {
            return Err(AppError::ConnectionNotRegistered(format!(
                "sftp://{host}:{port}"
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

    /// 資格情報種別（表示・再接続 UI 用のヘルパ）。未保存なら `None`。
    pub fn credential_kind(&self, host: &str, port: u16) -> Option<CredentialKind> {
        self.repository
            .load_all()
            .into_iter()
            .find(|p| p.host == host && p.port == Some(port))
            .and_then(|p| p.credential_kind)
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

    /// キャッシュから外し、**外したインスタンスを無効化する**（#1593）。
    ///
    /// キャッシュから外すだけでは、既に `Arc` を配ったタブや実行中ジョブには届かない。
    /// [`FileSystem::retire`] がプールを閉じて以後の貸出を止めるので、手放したエンドポイントへ
    /// 新しい操作が流れることも、転送の返却でセッションがプールへ戻ることもなくなる。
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

    /// 秘密情報とホスト鍵を先に消し、**どれかが失敗したらプロファイルは残したまま中断する**。
    ///
    /// プロファイルを先に（あるいは失敗を無視して）消すと、一覧から行だけが消えて UI から
    /// 同じ操作をやり直せなくなり、消したかった資格情報やホスト鍵が孤児として残る。
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        ConnectionRegistry::disconnect(self, profile);
        self.repository.delete_credential(profile)?;
        if let Some(port) = profile.port {
            // known_hosts のキーも `host:port` だが、SFTP の identity は (sftp, host, port) で
            // ストアを使うのも SFTP だけなので、同じキーを共有する別プロファイルは存在しない
            // （FTP / WebDAV は 2 スキームで 1 ストアを共有するため巻き添えの判定が要る）。
            self.known_hosts.remove(&profile.host, port)?;
        }
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一時パスのホルダー（実データディレクトリを汚さない）。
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
            h.resolve("host.example", 22),
            Err(AppError::ConnectionNotRegistered(_))
        ));
    }

    #[test]
    fn test_endpoint_profile_key_ignores_user() {
        // (host, port) が同じなら user が違ってもキャッシュキー（credential_key）は同一。
        let a = endpoint_profile("host", 22, "alice").credential_key();
        let b = endpoint_profile("host", 22, "bob").credential_key();
        assert_eq!(a, b);
        assert_eq!(a, "sftp_host_p22");
        // ポートが違えば別キー。
        let c = endpoint_profile("host", 2222, "alice").credential_key();
        assert_ne!(a, c);
    }

    /// 実データディレクトリの DPAPI ファイルと衝突しないホスト名（`.invalid` は予約 TLD）。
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
        // #1329: 切断は「今のセッションを手放す」だけで、保存済み接続は消さない。
        let (_d, h) = temp_holder();
        let profile = endpoint_profile(TEST_HOST, 22, "u");

        assert!(
            !ConnectionRegistry::is_mounted(&h, &profile),
            "登録前は未接続"
        );

        // save_credentials=false: プロファイル JSON（一時パス）だけを書き、DPAPI は触らない。
        h.register(TEST_HOST, 22, "u", test_credential(), false)
            .unwrap();
        assert!(ConnectionRegistry::is_mounted(&h, &profile));
        assert_eq!(ConnectionRegistry::list(&h).len(), 1);

        ConnectionRegistry::disconnect(&h, &profile);
        assert!(!ConnectionRegistry::is_mounted(&h, &profile));
        assert_eq!(
            ConnectionRegistry::list(&h).len(),
            1,
            "切断で保存済み接続が消えてはいけない"
        );
    }

    /// **切断・削除は、既に配った `Arc` まで無効化する**（#1593）。
    ///
    /// キャッシュから外すだけでは、タブや実行中ジョブが掴んだままの FS でそのまま操作が
    /// 通ってしまう。見るのはホルダーの状態ではなく、**配った側から操作できなくなること**。
    #[test]
    fn test_releasing_a_connection_retires_the_filesystem_already_handed_out() {
        for release in [
            // 切断と削除は「保存済み設定を残すか」だけが違い、配った FS の扱いは同じ。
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
                "手放した接続の FS は、配った先から操作できてはいけない"
            );
        }
    }

    /// #2877: 同じエンドポイントの再登録（接続管理の編集で host:port を変えない場合）は、
    /// 既に配った旧インスタンスを無効化する。キャッシュの置き換えだけだと、タブや実行中ジョブが
    /// 掴んだ旧 FS が古い資格情報で通信を続けてしまう。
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
            "置き換えられた旧インスタンスは、配った先から操作できてはいけない"
        );
        assert!(
            !std::ptr::eq(
                Arc::as_ptr(&handed_out) as *const (),
                Arc::as_ptr(&current) as *const ()
            ),
            "再登録で新しいインスタンスが作られる"
        );
        // current に get_item は呼ばない（実接続を試みるため）。キャッシュ上の現行であることだけ見る。
        let resolved = h.resolve(TEST_HOST, 22).unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&resolved) as *const (),
                Arc::as_ptr(&current) as *const ()
            ),
            "キャッシュ上の現行インスタンスは再登録で返った FS"
        );
    }

    /// #2877: ユーザー名は同じでパスワードだけを直した再登録も、登録内容が変わったものとして
    /// 旧インスタンスを retire する。同一判定がユーザー名だけを見る形に退行すると、ここだけが落ちる。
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

    /// #2877: 資格情報もユーザー名も変えない繋ぎ直し（接続管理の編集で何も変えずに OK 等）は、
    /// 配ったインスタンスを置き換えない——retire すると、それを握って実行中のジョブが次のファイルで
    /// `FileSystemRetired` になって途中で落ちる。同一インスタンスであることだけを見る
    /// （`get_item` は実接続を試みるので呼ばない）。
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
            "同じ登録内容の再登録は、配布済みのインスタンスを返す"
        );
        let resolved = h.resolve(TEST_HOST, 22).unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&resolved) as *const (),
                Arc::as_ptr(&handed_out) as *const ()
            ),
            "キャッシュ上のインスタンスも配布済みのまま"
        );
    }

    #[test]
    fn test_registry_forget_removes_profile_and_host_key() {
        // #1329: 削除は切断に加えてプロファイルと TOFU 記録まで消す。
        let (_d, h) = temp_holder();
        let profile = endpoint_profile(TEST_HOST, 22, "u");

        h.register(TEST_HOST, 22, "u", test_credential(), false)
            .unwrap();
        h.trust_host_key(TEST_HOST, 22, "SHA256:abc").unwrap();
        // 巻き添えを検出するための別エンドポイント（同じホストの別ポート）。
        h.trust_host_key(TEST_HOST, 2222, "SHA256:other").unwrap();

        ConnectionRegistry::forget(&h, &profile).unwrap();

        assert!(!ConnectionRegistry::is_mounted(&h, &profile));
        assert!(ConnectionRegistry::list(&h).is_empty());
        assert!(
            h.known_hosts().get(TEST_HOST, 22).is_none(),
            "ホスト鍵の記録も消える"
        );
        assert_eq!(
            h.known_hosts().get(TEST_HOST, 2222).as_deref(),
            Some("SHA256:other"),
            "別ポートのホスト鍵は巻き添えにしない"
        );
    }

    #[test]
    fn test_registry_forget_unknown_endpoint_succeeds() {
        // 一覧に無いエントリへの削除は冪等（二重クリックや別セッションとの競合で起きうる）。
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

    /// ホルダーを実 SFTP dev サーバー（`C:\tmp\sftp-devserver`, atmoz/sftp）に対して
    /// end-to-end 検証する。CI 非対象（`#[ignore]`）。実行:
    /// `cargo test --lib sftp_filesystem::connections::tests::live_holder -- --ignored --nocapture`
    #[test]
    #[ignore = "requires local SFTP dev server at 127.0.0.1:2222"]
    fn live_holder_register_resolve_and_list() {
        use crate::domain::credential::Credential;
        use crate::domain::file_system::collect_directory;
        use std::path::Path;

        let (_d, h) = temp_holder();

        // TOFU: プローブ → 期待指紋一致 → 信頼登録。
        let captured = h.probe_host_key("127.0.0.1", 2222).unwrap();
        assert_eq!(
            captured.fingerprint,
            "SHA256:B6eKOpVEwIUVg4f+3+vzw/FIpm5AKcuJs3GBmgJzx1I"
        );
        h.trust_host_key("127.0.0.1", 2222, &captured.fingerprint)
            .unwrap();

        // register: 資格情報を保存せず（save=false）FS を生成・キャッシュ。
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

        // register が返した FS で /upload を列挙できる。
        let items = collect_directory(fs.as_ref(), Path::new("/upload")).unwrap();
        let names: std::collections::BTreeSet<_> = items.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains("hello.txt"), "got {names:?}");
        assert!(names.contains("日本語.txt"), "UTF-8 name; got {names:?}");

        // resolve はキャッシュ済み FS を返す（同一インスタンス）。
        let resolved = h.resolve("127.0.0.1", 2222).unwrap();
        assert!(
            Arc::ptr_eq(&fs, &resolved),
            "resolve should return the cached FS registered above"
        );
    }

    /// 終了時の経路の再現（#2350）: 共有サービスごとホルダーが `#[tokio::main]` の内側で落ち、
    /// 接続キャッシュの provider が持つ所有ランタイムの最後の参照がそこで drop される。
    /// 素の `Runtime` なら終了待ちがパニックする（実機では FFI 越しに 0xC0000409 で abort）。
    #[tokio::test]
    async fn dropping_holder_with_cached_fs_inside_async_context_does_not_panic() {
        let (_d, h) = temp_holder();
        // 遅延接続なので繋ぎに行かない。provider の生成でランタイムが立つ。
        h.register(TEST_HOST, 22, "u", test_credential(), false)
            .unwrap();
        assert!(
            h.runtime.get().is_some(),
            "register should create the runtime"
        );
        drop(h);
    }
}
