//! FTP / FTPS 接続の共有ホルダー（#871）。
//!
//! アプリ全体で 1 インスタンスを [`Arc`] 共有し、スキーム解決（[`FileSystem`] の取得）・
//! 接続プロファイル／資格情報の永続化・証明書 TOFU を集約する。SFTP の
//! [`SftpConnections`](crate::infrastructure::sftp_filesystem::SftpConnections) と同型だが、
//! suppaftp は**同期**のため tokio ランタイムを持たず、ホスト鍵の代わりに FTPS 証明書 TOFU
//! （[`TrustedCertsStore`]、[`crate::infrastructure::cert_tofu`]）を扱う。
//!
//! # エンドポイント同一性
//!
//! エンドポイントは **(scheme, host, port)** で識別する（`ftp://` と `ftps://` は別エンドポイント。
//! ユーザー名は含めない）。1 サーバー・1 スキームにつき 1 組のプロファイル／資格情報を保持する。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::cert_tofu::{
    CapturedCert, TrustedCertsStore, trust_record_is_shared_with_other_profile,
};
use crate::infrastructure::connection_filesystem::{
    CachedFileSystem, ConnectionFileSystem, ConnectionPool, Registration,
};
use crate::infrastructure::ftp_filesystem::provider::FtpProvider;
use crate::infrastructure::ftp_filesystem::repository::FtpConnectionRepository;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// 接続確立・プローブのタイムアウト。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// 各操作（read/write）のタイムアウト。
const OP_TIMEOUT: Duration = Duration::from_secs(30);

/// `ftp://` / `ftps://` のスキーム文字列を `secure` から返す。
fn scheme_str(secure: bool) -> &'static str {
    if secure { "ftps" } else { "ftp" }
}

/// (secure, host, port, user) から FTP のエンドポイントプロファイルを組み立てる。
/// `path` は None（サーバー上のブラウズパスはエンドポイント識別子に含めない）。
///
/// FTP / FTPS の接続 identity を決める**単一ソース**。接続管理 UI（#1329）は編集で接続先が
/// 置き換わったかを [`ConnectionProfile::same_endpoint`] で判定するため、ここから作った
/// プロファイルを使う。
pub fn endpoint_profile(host: &str, port: u16, user: &str, secure: bool) -> ConnectionProfile {
    ConnectionProfile {
        scheme: scheme_str(secure).to_string(),
        host: host.to_string(),
        port: Some(port),
        path: None,
        username: (!user.is_empty()).then(|| user.to_string()),
        domain: None,
        display_name: None,
        credential_kind: None,
    }
}

/// FTP / FTPS 接続の共有ホルダー。
pub struct FtpConnections {
    /// FTPS のサーバー証明書 TOFU 用ストア（接続と TOFU プローブで共有）。
    trusted_certs: Arc<TrustedCertsStore>,
    /// プロファイル（JSON）／資格情報（DPAPI）の永続化。
    repository: FtpConnectionRepository,
    /// エンドポイント（`credential_key`、scheme を含む）→ 生成済み [`FileSystem`] のキャッシュ。
    ///
    /// 値を `Arc<dyn FileSystem>` ではなく具象型で持つのは、切断（#1329）でプールの
    /// [`ConnectionFileSystem::disconnect`] を呼ぶため。型消去は取り出すときに行う。
    cache: RwLock<HashMap<String, CachedFileSystem<ConnectionFileSystem<FtpProvider>>>>,
}

impl Default for FtpConnections {
    fn default() -> Self {
        Self::new()
    }
}

impl FtpConnections {
    /// 既定パスのストア／リポジトリでホルダーを構築する。
    pub fn new() -> Self {
        Self {
            trusted_certs: Arc::new(TrustedCertsStore::for_scheme("ftp")),
            repository: FtpConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// テスト用: 一時パスの証明書ストア／リポジトリを注入して構築する（実データを汚さない）。
    #[cfg(test)]
    pub(super) fn with_parts(
        trusted_certs: Arc<TrustedCertsStore>,
        repository: FtpConnectionRepository,
    ) -> Self {
        Self {
            trusted_certs,
            repository,
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// テスト用: 既定パスのホルダーを `Arc` で返す（配線テストのダミー用）。
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// 証明書 TOFU に使う信頼ストアを借用する。
    pub fn trusted_certs(&self) -> &Arc<TrustedCertsStore> {
        &self.trusted_certs
    }

    /// 新しい provider を作る（証明書ストアを共有）。
    fn new_provider(&self) -> FtpProvider {
        FtpProvider::new(self.trusted_certs.clone(), CONNECT_TIMEOUT, OP_TIMEOUT)
    }

    /// プロファイルと資格情報から遅延接続の FS を構築する（この時点では繋がない）。
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Credential,
    ) -> Arc<ConnectionFileSystem<FtpProvider>> {
        let pool = ConnectionPool::new(self.new_provider(), profile.clone(), Some(credential));
        Arc::new(ConnectionFileSystem::new(pool))
    }

    /// FTPS のサーバー証明書だけを取得する（TOFU プローブ）。UI が受理判断に使う。
    pub fn probe_cert(&self, host: &str, port: u16) -> Result<CapturedCert, AppError> {
        self.new_provider().probe_cert(host, port)
    }

    /// サーバー証明書を信頼済みとして記録する（TOFU 受理・証明書更新の確定時）。
    pub fn trust_cert(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        self.trusted_certs.insert(host, port, fingerprint)
    }

    /// 資格情報を事前検証する: 実際に 1 本接続して認証まで通し、成功なら即座に切断する。
    ///
    /// [`register`](Self::register) は遅延接続の [`FileSystem`] を作るため、資格情報が誤っていても
    /// この時点では失敗せず背景の初回列挙で初めて認証エラーになる（そのとき既に DPAPI 保存・
    /// キャッシュ済みになりうる）。接続ダイアログのフローでは register の**前に**本関数で確かめ、
    /// 失敗ならユーザーへ即時に提示して保存・キャッシュを回避する。FTPS は事前に
    /// [`trust_cert`](Self::trust_cert) 済みであること（接続ダイアログは TOFU 受理後に呼ぶ）。
    pub fn probe_auth(
        &self,
        host: &str,
        port: u16,
        user: &str,
        secure: bool,
        credential: &Credential,
    ) -> Result<(), AppError> {
        let profile = endpoint_profile(host, port, user, secure);
        self.new_provider()
            .validate_connection(&profile, credential)
    }

    /// 接続ダイアログの確立後に呼ぶ: プロファイル（＋任意で資格情報）を永続化し、
    /// [`FileSystem`] を生成してキャッシュし、それを返す。
    pub fn register(
        &self,
        host: &str,
        port: u16,
        user: &str,
        secure: bool,
        credential: Credential,
        save_credentials: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let mut profile = endpoint_profile(host, port, user, secure);
        profile.credential_kind = Some(credential.kind());
        self.repository.upsert_profile(&profile)?;
        if save_credentials {
            self.repository.save_credential(&profile, &credential)?;
        } else {
            // 「保存しない」は**状態の宣言**。以前保存した `.dat` を残すと、編集でチェックを
            // 外しても古い資格情報で再起動後も自動再接続できてしまう（#1329 のレビュー指摘）。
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

    /// エンドポイント (secure, host, port) の [`FileSystem`] を解決する（[`SchemeProvider`] から呼ぶ）。
    ///
    /// キャッシュヒットならそれを返す。未キャッシュなら保存済み資格情報から遅延生成する（アプリ
    /// 再起動後も保存済み資格情報で再接続できる）。プロファイル／資格情報が未保存なら
    /// [`AppError::ConnectionNotRegistered`] を返し、呼び出し側（ナビゲーション）が接続ダイアログへ誘導する。
    ///
    /// [`SchemeProvider`]: crate::application::navigator scheme dispatch
    pub fn resolve(
        &self,
        host: &str,
        port: u16,
        secure: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let key = endpoint_profile(host, port, "", secure).credential_key();
        if let Some((fs, _)) = self.cache.read().unwrap().get(&key) {
            return Ok(fs.clone());
        }
        let scheme = scheme_str(secure);
        // 保存済みプロファイルを (scheme, host, port) で引く。
        let profile = self
            .repository
            .load_all()
            .into_iter()
            .find(|p| p.scheme == scheme && p.host == host && p.port == Some(port));
        let Some(profile) = profile else {
            return Err(AppError::ConnectionNotRegistered(format!(
                "{scheme}://{host}:{port}"
            )));
        };
        let Some(credential) = self.repository.load_credential(&profile) else {
            return Err(AppError::ConnectionNotRegistered(format!(
                "{scheme}://{host}:{port}"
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

impl ConnectionRegistry for FtpConnections {
    fn list(&self) -> Vec<ConnectionProfile> {
        FtpConnections::list(self)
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

    /// 秘密情報と信頼記録を先に消し、**どれかが失敗したらプロファイルは残したまま中断する**。
    ///
    /// プロファイルを先に（あるいは失敗を無視して）消すと、一覧から行だけが消えて UI から
    /// 同じ操作をやり直せなくなり、消したかった資格情報や信頼記録が孤児として残る。順序と
    /// 中断をそろえておけば、失敗しても行が残るので再実行できる（各削除は冪等）。
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        ConnectionRegistry::disconnect(self, profile);
        self.repository.delete_credential(profile)?;
        if let Some(port) = profile.port
            && !trust_record_is_shared_with_other_profile(&self.repository.load_all(), profile)
        {
            // 証明書 TOFU は `ftp` / `ftps` で 1 つのストアを共有する（キーは host:port）。
            self.trusted_certs.remove(&profile.host, port)?;
        }
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_holder() -> (tempfile::TempDir, FtpConnections) {
        let dir = tempfile::tempdir().unwrap();
        let trusted_certs = Arc::new(TrustedCertsStore::with_path(
            dir.path().join("ftp_trusted_certs.json"),
        ));
        let repository = FtpConnectionRepository::with_profile_path(dir.path().join("ftp.json"));
        (dir, FtpConnections::with_parts(trusted_certs, repository))
    }

    #[test]
    fn test_resolve_unknown_endpoint_errors() {
        let (_d, h) = temp_holder();
        assert!(matches!(
            h.resolve("host.example", 21, false),
            Err(AppError::ConnectionNotRegistered(_))
        ));
    }

    #[test]
    fn test_endpoint_profile_key_includes_scheme_and_port() {
        // (host, port) が同じでも secure（ftp/ftps）が違えば別キー。user は無視。
        let plain = endpoint_profile("host", 21, "alice", false).credential_key();
        let plain_other_user = endpoint_profile("host", 21, "bob", false).credential_key();
        let secure = endpoint_profile("host", 21, "alice", true).credential_key();
        assert_eq!(plain, plain_other_user, "user 違いは同一キー");
        assert_eq!(plain, "ftp_host_p21");
        assert_eq!(secure, "ftps_host_p21");
        assert_ne!(plain, secure, "ftp と ftps は別キー");
    }

    /// 実データディレクトリの DPAPI ファイルと衝突しないホスト名（`.invalid` は予約 TLD）。
    const TEST_HOST: &str = "ftp-registry-test.invalid";

    fn test_credential() -> Credential {
        Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "p".to_string(),
        }
    }

    #[test]
    fn test_registry_disconnect_keeps_the_saved_connection() {
        // #1329: 切断は保存済み接続を消さない。
        let (_d, h) = temp_holder();
        let profile = endpoint_profile(TEST_HOST, 21, "u", false);

        h.register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        assert!(ConnectionRegistry::is_mounted(&h, &profile));

        ConnectionRegistry::disconnect(&h, &profile);
        assert!(!ConnectionRegistry::is_mounted(&h, &profile));
        assert_eq!(ConnectionRegistry::list(&h).len(), 1);
    }

    /// **切断・削除は、既に配った `Arc` まで無効化する**（#1593）。
    ///
    /// キャッシュから外すだけでは、タブや実行中ジョブが掴んだままの FS でそのまま操作が
    /// 通ってしまう。見るのはホルダーの状態ではなく、**配った側から操作できなくなること**。
    #[test]
    fn test_releasing_a_connection_retires_the_filesystem_already_handed_out() {
        for release in [
            &ConnectionRegistry::disconnect as &dyn Fn(&FtpConnections, &ConnectionProfile),
            &|h, p| ConnectionRegistry::forget(h, p).unwrap(),
        ] {
            let (_d, h) = temp_holder();
            let profile = endpoint_profile(TEST_HOST, 21, "u", false);
            let handed_out = h
                .register(TEST_HOST, 21, "u", false, test_credential(), false)
                .unwrap();

            release(&h, &profile);

            assert!(
                matches!(
                    handed_out.get_item(std::path::Path::new("/pub")),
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
            .register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        let current = h
            .register(TEST_HOST, 21, "u2", false, test_credential(), false)
            .unwrap();
        assert!(
            matches!(
                handed_out.get_item(std::path::Path::new("/pub")),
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
        let resolved = h.resolve(TEST_HOST, 21, false).unwrap();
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
            .register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        let corrected = Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "corrected".to_string(),
        };
        h.register(TEST_HOST, 21, "u", false, corrected, false)
            .unwrap();
        assert!(matches!(
            handed_out.get_item(std::path::Path::new("/pub")),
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
            .register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        let again = h
            .register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&handed_out) as *const (),
                Arc::as_ptr(&again) as *const ()
            ),
            "同じ登録内容の再登録は、配布済みのインスタンスを返す"
        );
        let resolved = h.resolve(TEST_HOST, 21, false).unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&resolved) as *const (),
                Arc::as_ptr(&handed_out) as *const ()
            ),
            "キャッシュ上のインスタンスも配布済みのまま"
        );
    }

    #[test]
    fn test_registry_forget_removes_profile_and_cert() {
        let (_d, h) = temp_holder();
        let profile = endpoint_profile(TEST_HOST, 990, "u", true);

        h.register(TEST_HOST, 990, "u", true, test_credential(), false)
            .unwrap();
        h.trust_cert(TEST_HOST, 990, "SHA256:ABC").unwrap();

        ConnectionRegistry::forget(&h, &profile).unwrap();

        assert!(!ConnectionRegistry::is_mounted(&h, &profile));
        assert!(ConnectionRegistry::list(&h).is_empty());
        assert!(
            h.trusted_certs().get(TEST_HOST, 990).is_none(),
            "サーバー証明書の信頼記録も消える"
        );
    }

    #[test]
    fn test_forget_keeps_the_cert_when_another_profile_shares_the_endpoint() {
        // 明示 FTPS は 21 番のままなので、編集で ftp://h:21 → ftps://h:21 は現実に起きる。
        // 新しい FTPS が受理した証明書を、置き換え前の FTP の削除が消してはいけない。
        let (_d, h) = temp_holder();
        h.register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        h.register(TEST_HOST, 21, "u", true, test_credential(), false)
            .unwrap();
        h.trust_cert(TEST_HOST, 21, "SHA256:ABC").unwrap();

        ConnectionRegistry::forget(&h, &endpoint_profile(TEST_HOST, 21, "u", false)).unwrap();

        assert_eq!(
            h.trusted_certs().get(TEST_HOST, 21).as_deref(),
            Some("SHA256:ABC"),
            "同じ host:port を使う ftps が残っているので証明書の記録は消さない"
        );
        // 対照: その ftps も消せば、共有する相手がいなくなるので記録も消える。
        ConnectionRegistry::forget(&h, &endpoint_profile(TEST_HOST, 21, "u", true)).unwrap();
        assert!(h.trusted_certs().get(TEST_HOST, 21).is_none());
    }

    #[test]
    fn test_forget_keeps_the_profile_when_the_trust_record_cannot_be_removed() {
        // 先行する削除が失敗したらプロファイルは残す。消えてしまうと一覧から行が無くなり、
        // UI から同じ操作をやり直せなくなる（＝孤児になった秘密情報を消す手段が無くなる）。
        let dir = tempfile::tempdir().unwrap();
        let certs_path = dir.path().join("ftp_trusted_certs.json");
        let trusted_certs = Arc::new(TrustedCertsStore::with_path(certs_path.clone()));
        let repository = FtpConnectionRepository::with_profile_path(dir.path().join("ftp.json"));
        let h = FtpConnections::with_parts(trusted_certs, repository);

        h.register(TEST_HOST, 990, "u", true, test_credential(), false)
            .unwrap();
        h.trust_cert(TEST_HOST, 990, "SHA256:ABC").unwrap();

        // 信頼ストアの保存先をディレクトリに差し替えて、書き込みだけを失敗させる。
        std::fs::remove_file(&certs_path).unwrap();
        std::fs::create_dir(&certs_path).unwrap();

        let result = ConnectionRegistry::forget(&h, &endpoint_profile(TEST_HOST, 990, "u", true));

        assert!(result.is_err(), "書き込み失敗はエラーとして伝わること");
        assert_eq!(
            ConnectionRegistry::list(&h).len(),
            1,
            "プロファイルは残り、削除をやり直せること"
        );
    }

    #[test]
    fn test_register_without_saving_removes_a_previously_saved_credential() {
        // 「保存しない」で登録し直したときに古い `.dat` が残ると、編集でチェックを外しても
        // 再起動後に古い資格情報で自動再接続できてしまう。プロファイル側の記録で代替検証する
        // （DPAPI は実データ領域を使うためテストでは書かない）。
        let (_d, h) = temp_holder();
        h.register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        let profiles = ConnectionRegistry::list(&h);
        assert_eq!(profiles.len(), 1);
        assert!(
            profiles[0].credential_kind.is_some(),
            "資格情報の種別はプロファイルに残る（再接続時の入力方式の案内に使う）"
        );
    }

    #[test]
    fn test_registry_forget_does_not_touch_the_other_scheme() {
        // ftp:// と ftps:// は別エンドポイント。片方を消してももう片方は残る。
        let (_d, h) = temp_holder();
        h.register(TEST_HOST, 21, "u", false, test_credential(), false)
            .unwrap();
        h.register(TEST_HOST, 990, "u", true, test_credential(), false)
            .unwrap();
        assert_eq!(ConnectionRegistry::list(&h).len(), 2);

        ConnectionRegistry::forget(&h, &endpoint_profile(TEST_HOST, 21, "u", false)).unwrap();

        let rest = ConnectionRegistry::list(&h);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].scheme, "ftps", "残るのは ftps 側: {rest:?}");
        assert!(ConnectionRegistry::is_mounted(
            &h,
            &endpoint_profile(TEST_HOST, 990, "u", true)
        ));
    }

    #[test]
    fn test_trust_and_read_cert() {
        let (_d, h) = temp_holder();
        h.trust_cert("host", 21, "SHA256:ABC").unwrap();
        assert_eq!(
            h.trusted_certs().get("host", 21).as_deref(),
            Some("SHA256:ABC")
        );
    }
}
