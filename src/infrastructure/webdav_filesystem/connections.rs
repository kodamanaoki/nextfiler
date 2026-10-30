//! WebDAV 接続の共有ホルダー（#870）。
//!
//! アプリ全体で 1 インスタンスを [`Arc`] 共有し、スキーム解決（[`FileSystem`] の取得）・
//! 接続プロファイル／資格情報の永続化・証明書 TOFU を集約する。FTP の
//! [`FtpConnections`](crate::infrastructure::ftp_filesystem::FtpConnections) と同型だが、
//! WebDAV は HTTP のため接続プールを持たず（reqwest の内部プールが担う）、
//! `Arc<dyn FileSystem>` として [`WebDavFileSystem`] を直接キャッシュする。
//!
//! # エンドポイント同一性
//!
//! エンドポイントは **(scheme, host, port)** で識別する（`webdav://` と `davs://` は別
//! エンドポイント。ユーザー名は含めない）。1 サーバー・1 スキームにつき 1 組のプロファイル／
//! 資格情報を保持する。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cert_tofu::{
    CapturedCert, CertMode, TrustedCertsStore, trust_record_is_shared_with_other_profile,
};
use crate::infrastructure::connection_filesystem::{CachedFileSystem, Registration};
use crate::infrastructure::webdav_filesystem::client::{
    WEBDAV_DEFAULT_PORT_HTTP, WEBDAV_DEFAULT_PORT_HTTPS, WebDavClient,
};
use crate::infrastructure::webdav_filesystem::filesystem::WebDavFileSystem;
use crate::infrastructure::webdav_filesystem::repository::WebDavConnectionRepository;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// 接続確立・プローブのタイムアウト。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// 無通信（応答待ち）のタイムアウト。転送全体の上限ではない（大きなファイルを打ち切らない）。
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// `webdav://` / `davs://` のスキーム文字列を `secure` から返す。
fn scheme_str(secure: bool) -> &'static str {
    if secure { "davs" } else { "webdav" }
}

/// `secure` に応じた既定ポートを返す（HTTPS 443 / HTTP 80）。
pub fn default_port(secure: bool) -> u16 {
    if secure {
        WEBDAV_DEFAULT_PORT_HTTPS
    } else {
        WEBDAV_DEFAULT_PORT_HTTP
    }
}

/// (secure, host, port, user) から WebDAV のエンドポイントプロファイルを組み立てる。
/// `path` は None（サーバー上のブラウズパスはエンドポイント識別子に含めない）。
///
/// WebDAV の接続 identity を決める**単一ソース**。接続管理 UI（#1329）は編集で接続先が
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

/// 資格情報からユーザー名とパスワードを取り出す。匿名（`None`）なら両方空扱い。
fn user_password(credential: Option<&Credential>) -> Result<(String, Option<String>), AppError> {
    match credential {
        Some(Credential::UsernamePassword {
            username, password, ..
        }) => Ok((username.clone(), Some(password.clone()))),
        None => Ok((String::new(), None)),
        Some(Credential::PrivateKey { .. })
        | Some(Credential::SshAgent { .. })
        | Some(Credential::AccessKey { .. })
        | Some(Credential::ApiToken { .. })
        | Some(Credential::MegaSession { .. })
        | Some(Credential::Oauth(_)) => Err(AppError::AuthenticationError(
            "WebDAV requires a username/password or anonymous access"
                .to_string()
                .into(),
        )),
    }
}

/// WebDAV 接続の共有ホルダー。
pub struct WebDavConnections {
    /// `davs://` のサーバー証明書 TOFU 用ストア（接続と TOFU プローブで共有）。
    trusted_certs: Arc<TrustedCertsStore>,
    /// プロファイル（JSON）／資格情報（DPAPI）の永続化。
    repository: WebDavConnectionRepository,
    /// エンドポイント（`credential_key`、scheme を含む）→ 生成済み [`FileSystem`] のキャッシュ。
    cache: RwLock<HashMap<String, CachedFileSystem<dyn FileSystem>>>,
}

impl Default for WebDavConnections {
    fn default() -> Self {
        Self::new()
    }
}

impl WebDavConnections {
    /// 既定パスのストア／リポジトリでホルダーを構築する。
    pub fn new() -> Self {
        Self {
            trusted_certs: Arc::new(TrustedCertsStore::for_scheme("webdav")),
            repository: WebDavConnectionRepository::new(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// テスト用: 一時パスの証明書ストア／リポジトリを注入して構築する（実データを汚さない）。
    #[cfg(test)]
    pub(super) fn with_parts(
        trusted_certs: Arc<TrustedCertsStore>,
        repository: WebDavConnectionRepository,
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

    /// クライアントを組み立てる（この時点では接続しない）。
    fn build_client(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        credential: Option<&Credential>,
        cert_mode: CertMode,
    ) -> Result<WebDavClient, AppError> {
        let (user, password) = user_password(credential)?;
        WebDavClient::new(
            host,
            port,
            secure,
            &user,
            password.as_deref(),
            self.trusted_certs.clone(),
            CONNECT_TIMEOUT,
            READ_TIMEOUT,
            cert_mode,
        )
    }

    /// プロファイルと資格情報から [`FileSystem`] を構築する。
    fn build_fs(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let secure = profile.scheme.eq_ignore_ascii_case("davs");
        let port = profile.port.unwrap_or_else(|| default_port(secure));
        let client =
            self.build_client(&profile.host, port, secure, credential, CertMode::Strict)?;
        let endpoint = format!("{}:{}", profile.host, port);
        Ok(Arc::new(WebDavFileSystem::new(client, endpoint)))
    }

    /// `davs://` のサーバー証明書だけを取得する（TOFU プローブ）。UI が受理判断に使う。
    ///
    /// 認証は行わない（`OPTIONS /` のハンドシェイクだけで証明書は捕捉できる）。
    pub fn probe_cert(&self, host: &str, port: u16) -> Result<CapturedCert, AppError> {
        let client = self.build_client(host, port, true, None, CertMode::CaptureOnly)?;
        block_on_async(client.probe_handshake())??;
        client.captured_cert().ok_or_else(|| {
            AppError::InternalError(
                "WebDAV server certificate was not captured during handshake".into(),
            )
        })
    }

    /// サーバー証明書を信頼済みとして記録する（TOFU 受理・証明書更新の確定時）。
    pub fn trust_cert(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        self.trusted_certs.insert(host, port, fingerprint)
    }

    /// 資格情報とパスを事前検証する: 実際に `PROPFIND Depth: 0` を投げて確かめる。
    ///
    /// [`register`](Self::register) は遅延接続のため、資格情報が誤っていてもその時点では
    /// 失敗しない。接続ダイアログのフローでは register の**前に**本関数で確かめ、失敗なら
    /// ユーザーへ即時に提示して保存・キャッシュを回避する。`davs://` は事前に
    /// [`trust_cert`](Self::trust_cert) 済みであること（TOFU 受理後に呼ぶ）。
    pub fn probe_auth(
        &self,
        host: &str,
        port: u16,
        secure: bool,
        path: &str,
        credential: Option<&Credential>,
    ) -> Result<(), AppError> {
        let client = self.build_client(host, port, secure, credential, CertMode::Strict)?;
        block_on_async(client.validate_access(path))?
    }

    /// 接続ダイアログの確立後に呼ぶ: プロファイル（＋任意で資格情報）を永続化し、
    /// [`FileSystem`] を生成してキャッシュし、それを返す。
    pub fn register(
        &self,
        host: &str,
        port: u16,
        user: &str,
        secure: bool,
        credential: Option<Credential>,
        save_credentials: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let mut profile = endpoint_profile(host, port, user, secure);
        profile.credential_kind = credential.as_ref().map(|c| c.kind());
        self.repository.upsert_profile(&profile)?;
        match (save_credentials, credential.as_ref()) {
            (true, Some(cred)) => self.repository.save_credential(&profile, cred)?,
            // 「保存しない」も「匿名に変えた」も**状態の宣言**。以前保存した `.dat` を残すと、
            // 編集でチェックを外しても古い資格情報で再起動後も自動再接続できてしまう
            // （#1329 のレビュー指摘）。
            _ => self.repository.delete_credential(&profile)?,
        }
        let key = profile.credential_key();
        let registration = Registration {
            username: profile.username.clone(),
            credential: credential.clone(),
        };
        // 登録内容が変わったときだけ置き換えて旧を retire する（#2877）。同じなら既存を返す
        // ——資格情報を変えない繋ぎ直しで、旧インスタンスを握る実行中のジョブを落とさないため。
        if let Some((fs, existing)) = self.cache.read().unwrap().get(&key)
            && *existing == registration
        {
            return Ok(fs.clone());
        }
        let fs = self.build_fs(&profile, credential.as_ref())?;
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

    /// エンドポイント (secure, host, port) の [`FileSystem`] を解決する（スキーム解決から呼ぶ）。
    ///
    /// キャッシュヒットならそれを返す。未キャッシュなら保存済みプロファイル／資格情報から遅延
    /// 生成する（アプリ再起動後も保存済み資格情報で再接続できる）。プロファイルが未保存なら
    /// [`AppError::ConnectionNotRegistered`] を返し、呼び出し側（ナビゲーション）が接続
    /// ダイアログへ誘導する。
    ///
    /// 資格情報の扱いは、プロファイルの `credential_kind`（登録時に資格情報を伴っていたか）で
    /// 分岐する。
    ///
    /// - `credential_kind == None`（**元から匿名**で登録した接続）→ そのまま匿名で構築する。
    ///   認証不要な公開 WebDAV サーバーに繋げるようにするため。
    /// - `credential_kind == Some(_)` なのに資格情報を読めない（保存しない選択をした／DPAPI の
    ///   復号に失敗した）→ [`AppError::ConnectionNotRegistered`] を返す。ここで匿名クライアントを
    ///   作ってしまうと、呼び出し側（ナビゲーション）の未接続フォールバックが発火せず、
    ///   接続ダイアログの代わりに背景の初回列挙で 401 が出るだけになる（FTP と挙動が食い違い、
    ///   DPAPI 復号失敗のような真の原因も隠れる）。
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
        let credential = self.repository.load_credential(&profile);
        // 資格情報を伴って登録された接続なのに読めない場合は、匿名で繋いで 401 を出すのではなく
        // 「未接続」として扱い、接続ダイアログへ誘導させる（doc コメント参照）。
        if credential.is_none() && profile.credential_kind.is_some() {
            return Err(AppError::ConnectionNotRegistered(format!(
                "{scheme}://{host}:{port}"
            )));
        }
        let registration = Registration {
            username: profile.username.clone(),
            credential: credential.clone(),
        };
        let fs = self.build_fs(&profile, credential.as_ref())?;
        self.cache
            .write()
            .unwrap()
            .insert(key, (fs.clone(), registration));
        Ok(fs)
    }
}

impl ConnectionRegistry for WebDavConnections {
    fn list(&self) -> Vec<ConnectionProfile> {
        WebDavConnections::list(self)
    }

    fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
        self.cache
            .read()
            .unwrap()
            .contains_key(&profile.credential_key())
    }

    /// キャッシュから外し、**外したインスタンスを無効化する**（#1593）。
    ///
    /// WebDAV は HTTP のため接続プールを持たないが、その代わり
    /// [`WebDavClient`] が資格情報を保持している。キャッシュから外すだけでは、既に `Arc` を
    /// 配ったタブや実行中ジョブが**消したはずの資格情報のまま通信を続けられる**。
    /// [`FileSystem::retire`] がクライアントを無効化して、そこも塞ぐ。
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
    /// 同じ操作をやり直せなくなり、消したかった資格情報や信頼記録が孤児として残る。
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        ConnectionRegistry::disconnect(self, profile);
        self.repository.delete_credential(profile)?;
        if let Some(port) = profile.port
            && !trust_record_is_shared_with_other_profile(&self.repository.load_all(), profile)
        {
            // 証明書 TOFU は `webdav` / `davs` で 1 つのストアを共有する（キーは host:port）。
            self.trusted_certs.remove(&profile.host, port)?;
        }
        self.repository.delete_profile(profile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connections(dir: &std::path::Path) -> WebDavConnections {
        WebDavConnections::with_parts(
            Arc::new(TrustedCertsStore::with_path(
                dir.join("webdav_trusted_certs.json"),
            )),
            WebDavConnectionRepository::with_profile_path(dir.join("webdav.json")),
        )
    }

    fn credential() -> Credential {
        Credential::UsernamePassword {
            username: "alice".to_string(),
            domain: None,
            password: "secret".to_string(),
        }
    }

    #[test]
    fn test_scheme_and_default_port_follow_secure() {
        assert_eq!(scheme_str(true), "davs");
        assert_eq!(scheme_str(false), "webdav");
        assert_eq!(default_port(true), 443);
        assert_eq!(default_port(false), 80);
    }

    #[test]
    fn test_endpoint_profile_excludes_browse_path() {
        // ブラウズパスはエンドポイント識別子に含めない（1 サーバー 1 プロファイル）。
        let profile = endpoint_profile("cloud.example.com", 443, "alice", true);
        assert_eq!(profile.scheme, "davs");
        assert_eq!(profile.port, Some(443));
        assert_eq!(profile.path, None);
        assert_eq!(profile.credential_key(), "davs_cloud_example_com_p443");
    }

    #[test]
    fn test_endpoint_profile_omits_empty_user() {
        let profile = endpoint_profile("host", 80, "", false);
        assert_eq!(profile.username, None);
    }

    #[test]
    fn test_resolve_unregistered_endpoint_reports_not_connected() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        // `dyn FileSystem` は Debug を実装しないため expect_err ではなく match で確かめる。
        match conns.resolve("cloud.example.com", 443, true) {
            Err(AppError::ConnectionNotRegistered(_)) => {}
            Err(other) => panic!("expected ConnectionNotRegistered, got {other:?}"),
            Ok(_) => panic!("未登録エンドポイントは解決できないはず"),
        }
    }

    #[test]
    fn test_register_then_resolve_hits_cache() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        // 資格情報は保存しない（DPAPI の実データを汚さない）。
        let fs = conns
            .register(
                "cloud.example.com",
                443,
                "alice",
                true,
                Some(credential()),
                false,
            )
            .expect("register は遅延構築のためネットワーク不要");
        let resolved = conns
            .resolve("cloud.example.com", 443, true)
            .expect("キャッシュから解決できる");
        assert!(Arc::ptr_eq(&fs, &resolved), "同一インスタンスを返す");
    }

    #[test]
    fn test_register_persists_profile() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        conns
            .register("nas.local", 5006, "bob", true, Some(credential()), false)
            .unwrap();
        let profiles = conns.list();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].host, "nas.local");
        assert_eq!(profiles[0].port, Some(5006));
        assert_eq!(profiles[0].scheme, "davs");
    }

    #[test]
    fn test_registry_disconnect_keeps_the_saved_connection() {
        // #1329: 切断はキャッシュから外すだけ。保存済み接続は残り、次の解決で作り直される。
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let profile = endpoint_profile("cloud.example.com", 443, "alice", true);
        conns
            .register(
                "cloud.example.com",
                443,
                "alice",
                true,
                Some(credential()),
                false,
            )
            .unwrap();
        assert!(ConnectionRegistry::is_mounted(&conns, &profile));

        ConnectionRegistry::disconnect(&conns, &profile);
        assert!(!ConnectionRegistry::is_mounted(&conns, &profile));
        assert_eq!(
            ConnectionRegistry::list(&conns).len(),
            1,
            "切断で保存済み接続が消えてはいけない"
        );
    }

    /// **切断・削除は、既に配った `Arc` まで無効化する**（#1593）。
    ///
    /// WebDAV はクライアントが資格情報を保持しているため、キャッシュから外すだけでは
    /// 「一覧では未接続なのに、開いているタブからは消したはずの資格情報で操作できる」状態が
    /// 残る。見るのはホルダーの状態ではなく、**配った側から操作できなくなること**。
    #[test]
    fn test_releasing_a_connection_retires_the_filesystem_already_handed_out() {
        for release in [
            &ConnectionRegistry::disconnect as &dyn Fn(&WebDavConnections, &ConnectionProfile),
            &|h, p| ConnectionRegistry::forget(h, p).unwrap(),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let conns = connections(dir.path());
            let profile = endpoint_profile("webdav-retire-test.invalid", 443, "alice", true);
            let handed_out = conns
                .register(
                    "webdav-retire-test.invalid",
                    443,
                    "alice",
                    true,
                    Some(credential()),
                    false,
                )
                .unwrap();

            release(&conns, &profile);

            assert!(
                matches!(
                    handed_out.get_item(std::path::Path::new("/dav")),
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
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let host = "webdav-reregister-test.invalid";
        let handed_out = conns
            .register(host, 443, "alice", true, Some(credential()), false)
            .unwrap();
        let current = conns
            .register(host, 443, "bob", true, Some(credential()), false)
            .unwrap();
        assert!(
            matches!(
                handed_out.get_item(std::path::Path::new("/dav")),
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
        let resolved = conns.resolve(host, 443, true).unwrap();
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
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let host = "webdav-reregister-test.invalid";
        let handed_out = conns
            .register(host, 443, "alice", true, Some(credential()), false)
            .unwrap();
        let corrected = Credential::UsernamePassword {
            username: "alice".to_string(),
            domain: None,
            password: "corrected".to_string(),
        };
        conns
            .register(host, 443, "alice", true, Some(corrected), false)
            .unwrap();
        assert!(matches!(
            handed_out.get_item(std::path::Path::new("/dav")),
            Err(AppError::FileSystemRetired(_))
        ));
    }

    /// #2877: 資格情報もユーザー名も変えない繋ぎ直し（接続管理の編集で何も変えずに OK 等）は、
    /// 配ったインスタンスを置き換えない——retire すると、それを握って実行中のジョブが次のファイルで
    /// `FileSystemRetired` になって途中で落ちる。同一インスタンスであることだけを見る
    /// （`get_item` は実接続を試みるので呼ばない）。
    #[test]
    fn test_reconnecting_with_the_same_registration_keeps_the_filesystem_already_handed_out() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let host = "webdav-reconnect-test.invalid";
        let handed_out = conns
            .register(host, 443, "alice", true, Some(credential()), false)
            .unwrap();
        let again = conns
            .register(host, 443, "alice", true, Some(credential()), false)
            .unwrap();
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&handed_out) as *const (),
                Arc::as_ptr(&again) as *const ()
            ),
            "同じ登録内容の再登録は、配布済みのインスタンスを返す"
        );
        let resolved = conns.resolve(host, 443, true).unwrap();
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
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        let profile = endpoint_profile("webdav-registry-test.invalid", 443, "alice", true);
        conns
            .register(
                "webdav-registry-test.invalid",
                443,
                "alice",
                true,
                Some(credential()),
                false,
            )
            .unwrap();
        conns
            .trust_cert("webdav-registry-test.invalid", 443, "SHA256:ABC")
            .unwrap();

        ConnectionRegistry::forget(&conns, &profile).unwrap();

        assert!(!ConnectionRegistry::is_mounted(&conns, &profile));
        assert!(ConnectionRegistry::list(&conns).is_empty());
        assert!(
            conns
                .trusted_certs()
                .get("webdav-registry-test.invalid", 443)
                .is_none(),
            "サーバー証明書の信頼記録も消える"
        );
    }

    #[test]
    fn test_webdav_and_davs_are_distinct_endpoints() {
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        conns
            .register("host", 443, "u", true, Some(credential()), false)
            .unwrap();
        // 平文側は別エンドポイントなので未登録のまま。
        assert!(conns.resolve("host", 443, false).is_err());
        assert_eq!(conns.list().len(), 1);
    }

    #[test]
    fn test_resolve_without_saved_credential_builds_anonymous_client() {
        // 資格情報を保存しない選択でも、プロファイルがあれば匿名で構築できる。
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        conns
            .register("public.example.com", 80, "", false, None, false)
            .unwrap();
        // キャッシュを介さず、保存済みプロファイルからの再構築経路を通す。
        conns.cache.write().unwrap().clear();
        assert!(conns.resolve("public.example.com", 80, false).is_ok());
    }

    #[test]
    fn test_resolve_without_saved_credential_prompts_reconnect() {
        // 資格情報つきで登録したが保存しなかった場合、匿名へ暗黙フォールバックせず
        // 未接続として扱う（ナビゲーションが接続ダイアログへ誘導できるようにするため）。
        let dir = tempfile::tempdir().unwrap();
        let conns = connections(dir.path());
        conns
            .register(
                "cloud.example.com",
                443,
                "alice",
                true,
                Some(credential()),
                false,
            )
            .unwrap();
        // キャッシュを介さず、保存済みプロファイルからの再構築経路（再起動相当）を通す。
        conns.cache.write().unwrap().clear();
        match conns.resolve("cloud.example.com", 443, true) {
            Err(AppError::ConnectionNotRegistered(_)) => {}
            Err(other) => panic!("expected ConnectionNotRegistered, got {other:?}"),
            Ok(_) => panic!("資格情報が読めないなら匿名で繋がず再接続を促すべき"),
        }
    }

    #[test]
    fn test_user_password_rejects_non_password_credentials() {
        assert!(user_password(None).unwrap().1.is_none());
        let (user, pass) = user_password(Some(&credential())).unwrap();
        assert_eq!(user, "alice");
        assert_eq!(pass.as_deref(), Some("secret"));

        let key = Credential::PrivateKey {
            username: "u".to_string(),
            key_path: std::path::PathBuf::from("k"),
            passphrase: None,
        };
        assert!(matches!(
            user_password(Some(&key)),
            Err(AppError::AuthenticationError(_))
        ));
    }
}
