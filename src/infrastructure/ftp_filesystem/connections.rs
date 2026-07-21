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
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::cert_tofu::{CapturedCert, TrustedCertsStore};
use crate::infrastructure::connection_filesystem::{ConnectionFileSystem, ConnectionPool};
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
fn endpoint_profile(host: &str, port: u16, user: &str, secure: bool) -> ConnectionProfile {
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
    cache: RwLock<HashMap<String, Arc<dyn FileSystem>>>,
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

    /// プロファイルと資格情報から遅延接続の [`FileSystem`] を構築する（この時点では繋がない）。
    fn build_fs(&self, profile: &ConnectionProfile, credential: Credential) -> Arc<dyn FileSystem> {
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
        }
        let fs = self.build_fs(&profile, credential);
        self.cache
            .write()
            .unwrap()
            .insert(profile.credential_key(), fs.clone());
        Ok(fs)
    }

    /// 保存済み接続プロファイルの一覧を返す（将来の接続一覧 UI 用）。
    pub fn list(&self) -> Vec<ConnectionProfile> {
        self.repository.load_all()
    }

    /// エンドポイント (secure, host, port) の [`FileSystem`] を解決する（[`SchemeProvider`] から呼ぶ）。
    ///
    /// キャッシュヒットならそれを返す。未キャッシュなら保存済み資格情報から遅延生成する（アプリ
    /// 再起動後も保存済み資格情報で再接続できる）。プロファイル／資格情報が未保存なら
    /// [`AppError::CredentialsNotConfigured`] を返し、呼び出し側（ナビゲーション）が接続ダイアログへ誘導する。
    ///
    /// [`SchemeProvider`]: crate::application::navigator scheme dispatch
    pub fn resolve(
        &self,
        host: &str,
        port: u16,
        secure: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let key = endpoint_profile(host, port, "", secure).credential_key();
        if let Some(fs) = self.cache.read().unwrap().get(&key) {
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
            return Err(AppError::CredentialsNotConfigured(format!(
                "{scheme}://{host}:{port} is not connected"
            )));
        };
        let Some(credential) = self.repository.load_credential(&profile) else {
            return Err(AppError::CredentialsNotConfigured(format!(
                "no saved credential for {scheme}://{host}:{port}"
            )));
        };
        let fs = self.build_fs(&profile, credential);
        self.cache.write().unwrap().insert(key, fs.clone());
        Ok(fs)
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
            Err(AppError::CredentialsNotConfigured(_))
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
