//! 接続型 FS の保存済み接続を横断して束ねるユースケース（#1329）。
//!
//! SFTP / FTP / WebDAV / S3 の各ホルダーを [`ConnectionRegistry`] として受け取り、接続管理
//! ダイアログが扱う「1 本の行の並び」へ均す。プロトコルごとの差（識別子に何を含めるか、
//! TOFU 記録を持つか、実セッションを持つか）はレジストリ側に閉じているため、本サービスは
//! 並びの決定と操作の委譲だけを行う。
//!
//! infrastructure 層には依存しない（domain の trait 越しにだけ触る）。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_registry::ConnectionRegistry;
use crate::domain::error::AppError;

/// 接続管理ダイアログの 1 行。
#[derive(Debug, Clone)]
pub struct ConnectionRow {
    /// 保存済みの接続プロファイル。
    pub profile: ConnectionProfile,
    /// アプリがこのエンドポイントの FS を保持しているか（＝切断の対象になるか）。
    ///
    /// **ソケットが今この瞬間張られているかではない**（[`ConnectionRegistry::is_mounted`]）。
    pub mounted: bool,
    /// この行を担当するレジストリの位置（[`ConnectionManagerService::new`] に渡した順）。
    registry_index: usize,
}

/// URL スキームから一覧のプロトコル列に出す表示名を返す。
///
/// 表示名は**アドレスバーへ入力するスキームそのもの**にする（`davs` を「WebDAV」とだけ書くと
/// `webdav://` との区別が付かず、編集でどちらを開くか判断できなくなる）。固有名詞なので翻訳
/// しない。未知のスキームは大文字化して返す。
pub fn protocol_label(scheme: &str) -> String {
    match scheme.to_ascii_lowercase().as_str() {
        "sftp" => "SFTP".to_string(),
        "ftp" => "FTP".to_string(),
        "ftps" => "FTPS".to_string(),
        "webdav" => "WebDAV".to_string(),
        "davs" => "DAVS".to_string(),
        "s3" => "S3".to_string(),
        "s3http" => "S3HTTP".to_string(),
        "seafile" => "Seafile".to_string(),
        "seafilehttp" => "Seafile (HTTP)".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

/// 一覧の接続先列に出す表示文字列（`user@host:port`。ユーザー名が無ければ `host:port`）。
///
/// S3 の `username` はアクセスキー ID で、同一エンドポイントの別アカウントを見分ける唯一の
/// 手がかりなのでここに出す。ポートは常に出す（`sftp://host:22` と `:2222` は別の接続先）。
pub fn endpoint_label(profile: &ConnectionProfile) -> String {
    let host_port = match profile.port {
        Some(port) => format!("{}:{}", profile.host, port),
        None => profile.host.clone(),
    };
    match profile.username.as_deref() {
        Some(user) if !user.is_empty() => format!("{user}@{host_port}"),
        _ => host_port,
    }
}

/// 保存済み接続の一覧・切断・削除を束ねるユースケース。
pub struct ConnectionManagerService<'a> {
    registries: Vec<&'a dyn ConnectionRegistry>,
}

impl<'a> ConnectionManagerService<'a> {
    /// レジストリを並べて構築する。行の `registry_index` はこの並びを指す。
    pub fn new(registries: Vec<&'a dyn ConnectionRegistry>) -> Self {
        Self { registries }
    }

    /// 全レジストリの保存済み接続を 1 本の並びにして返す。
    ///
    /// 並びは (プロトコル表示名, ホスト, ポート, ユーザー名) の昇順で安定させる。レジストリを
    /// 追加した順や JSON の保存順に引きずられると、同じ一覧を開き直すたびに行が入れ替わり、
    /// 選択していた行が別の接続へすり替わる。
    pub fn rows(&self) -> Vec<ConnectionRow> {
        let mut rows: Vec<ConnectionRow> = self
            .registries
            .iter()
            .enumerate()
            .flat_map(|(registry_index, registry)| {
                registry.list().into_iter().map(move |profile| {
                    let mounted = registry.is_mounted(&profile);
                    ConnectionRow {
                        profile,
                        mounted,
                        registry_index,
                    }
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            protocol_label(&a.profile.scheme)
                .cmp(&protocol_label(&b.profile.scheme))
                .then_with(|| a.profile.host.cmp(&b.profile.host))
                .then_with(|| a.profile.port.cmp(&b.profile.port))
                .then_with(|| a.profile.username.cmp(&b.profile.username))
        });
        rows
    }

    /// セッションを閉じ、生成済み FS をキャッシュから外す。保存済みの設定は消さない。
    pub fn disconnect(&self, row: &ConnectionRow) {
        if let Some(registry) = self.registries.get(row.registry_index) {
            registry.disconnect(&row.profile);
        }
    }

    /// 切断したうえで、保存済みプロファイル・資格情報・TOFU 記録を削除する。
    pub fn forget(&self, row: &ConnectionRow) -> Result<(), AppError> {
        match self.registries.get(row.registry_index) {
            Some(registry) => registry.forget(&row.profile),
            None => Ok(()),
        }
    }

    /// 編集で接続先そのものが変わったとき、置き換え前のエントリを後始末する。
    ///
    /// 接続の identity（scheme / host / port / path）が変わると
    /// [`ConnectionProfile::credential_key`] も変わるため、保存し直しただけでは**古い
    /// プロファイルと古い DPAPI ファイルが孤児として残る**。identity が変わっていなければ
    /// 保存時の upsert が上書き済みなので何もしない。
    pub fn forget_replaced(
        &self,
        previous: &ConnectionRow,
        current: &ConnectionProfile,
    ) -> Result<(), AppError> {
        if previous.profile.same_endpoint(current) {
            return Ok(());
        }
        self.forget(previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 呼ばれた操作を記録するだけのレジストリ。
    ///
    /// [`ConnectionRegistry`] は `Send + Sync` なので内部可変性は `Mutex` で持つ
    /// （`RefCell` は `Sync` でない）。
    #[derive(Default)]
    struct MockRegistry {
        profiles: Mutex<Vec<ConnectionProfile>>,
        mounted: Mutex<Vec<String>>,
        disconnected: Mutex<Vec<String>>,
        forgotten: Mutex<Vec<String>>,
        forget_error: Option<String>,
    }

    impl MockRegistry {
        fn with(profiles: Vec<ConnectionProfile>) -> Self {
            Self {
                profiles: Mutex::new(profiles),
                ..Default::default()
            }
        }

        fn mount(self, key: &str) -> Self {
            self.mounted.lock().unwrap().push(key.to_string());
            self
        }

        fn failing_forget(mut self, message: &str) -> Self {
            self.forget_error = Some(message.to_string());
            self
        }

        fn recorded(lock: &Mutex<Vec<String>>) -> Vec<String> {
            lock.lock().unwrap().clone()
        }
    }

    impl ConnectionRegistry for MockRegistry {
        fn list(&self) -> Vec<ConnectionProfile> {
            self.profiles.lock().unwrap().clone()
        }
        fn is_mounted(&self, profile: &ConnectionProfile) -> bool {
            self.mounted
                .lock()
                .unwrap()
                .contains(&profile.credential_key())
        }
        fn disconnect(&self, profile: &ConnectionProfile) {
            let key = profile.credential_key();
            self.disconnected.lock().unwrap().push(key.clone());
            self.mounted.lock().unwrap().retain(|k| k != &key);
        }
        fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
            if let Some(message) = &self.forget_error {
                return Err(AppError::InternalError(message.clone().into()));
            }
            self.disconnect(profile);
            self.forgotten
                .lock()
                .unwrap()
                .push(profile.credential_key());
            self.profiles
                .lock()
                .unwrap()
                .retain(|p| !p.same_endpoint(profile));
            Ok(())
        }
    }

    fn profile(scheme: &str, host: &str, port: u16, user: Option<&str>) -> ConnectionProfile {
        ConnectionProfile {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port: Some(port),
            path: None,
            username: user.map(|u| u.to_string()),
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    #[test]
    fn test_protocol_label_keeps_the_scheme_distinguishable() {
        // `webdav` と `davs`、`s3` と `s3http` は別エンドポイント。表示でも区別が付くこと。
        assert_eq!(protocol_label("webdav"), "WebDAV");
        assert_eq!(protocol_label("davs"), "DAVS");
        assert_ne!(protocol_label("webdav"), protocol_label("davs"));
        assert_eq!(protocol_label("s3"), "S3");
        assert_eq!(protocol_label("s3http"), "S3HTTP");
        assert_ne!(protocol_label("s3"), protocol_label("s3http"));
        assert_eq!(protocol_label("seafile"), "Seafile");
        assert_eq!(protocol_label("seafilehttp"), "Seafile (HTTP)");
        assert_ne!(protocol_label("seafile"), protocol_label("seafilehttp"));
        assert_eq!(protocol_label("sftp"), "SFTP");
        assert_eq!(protocol_label("ftps"), "FTPS");
        // 大小は問わない。未知のスキームも消えずに出る。
        assert_eq!(protocol_label("SFTP"), "SFTP");
        assert_eq!(protocol_label("wpd"), "WPD");
    }

    #[test]
    fn test_endpoint_label_shows_user_and_port() {
        assert_eq!(
            endpoint_label(&profile("sftp", "host.example", 2222, Some("alice"))),
            "alice@host.example:2222"
        );
        assert_eq!(
            endpoint_label(&profile("webdav", "host.example", 80, None)),
            "host.example:80"
        );
        // 空ユーザー名は `@` を出さない（登録経路は空を `None` にするが、手で編集した
        // 保存ファイルなどから `Some("")` が来ても `@host` と書かない）。
        assert_eq!(
            endpoint_label(&profile("ftp", "host.example", 21, Some(""))),
            "host.example:21"
        );
    }

    #[test]
    fn test_rows_merge_registries_in_a_stable_order() {
        // 登録順・JSON の保存順に関係なく、同じ並びで返ること（行選択がすり替わらない）。
        let sftp = MockRegistry::with(vec![
            profile("sftp", "z.example", 22, Some("u")),
            profile("sftp", "a.example", 22, Some("u")),
        ]);
        let ftp = MockRegistry::with(vec![profile("ftp", "m.example", 21, Some("u"))]);

        let service = ConnectionManagerService::new(vec![&sftp, &ftp]);
        let labels: Vec<String> = service
            .rows()
            .iter()
            .map(|r| {
                format!(
                    "{} {}",
                    protocol_label(&r.profile.scheme),
                    endpoint_label(&r.profile)
                )
            })
            .collect();

        assert_eq!(
            labels,
            vec![
                "FTP u@m.example:21",
                "SFTP u@a.example:22",
                "SFTP u@z.example:22",
            ]
        );
    }

    #[test]
    fn test_rows_report_mounted_state_per_endpoint() {
        let key = profile("sftp", "a.example", 22, Some("u")).credential_key();
        let sftp = MockRegistry::with(vec![
            profile("sftp", "a.example", 22, Some("u")),
            profile("sftp", "b.example", 22, Some("u")),
        ])
        .mount(&key);

        let service = ConnectionManagerService::new(vec![&sftp]);
        let rows = service.rows();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].mounted, "a.example は接続中");
        assert!(!rows[1].mounted, "b.example は未接続");
    }

    #[test]
    fn test_disconnect_does_not_remove_the_saved_connection() {
        let key = profile("sftp", "a.example", 22, Some("u")).credential_key();
        let sftp =
            MockRegistry::with(vec![profile("sftp", "a.example", 22, Some("u"))]).mount(&key);
        let service = ConnectionManagerService::new(vec![&sftp]);

        let row = service.rows().remove(0);
        service.disconnect(&row);

        assert_eq!(MockRegistry::recorded(&sftp.disconnected), vec![key]);
        assert!(
            MockRegistry::recorded(&sftp.forgotten).is_empty(),
            "切断は削除を伴わない"
        );
        assert_eq!(service.rows().len(), 1, "保存済み接続は残る");
        assert!(!service.rows()[0].mounted);
    }

    #[test]
    fn test_forget_removes_the_row() {
        let sftp = MockRegistry::with(vec![
            profile("sftp", "a.example", 22, Some("u")),
            profile("sftp", "b.example", 22, Some("u")),
        ]);
        let service = ConnectionManagerService::new(vec![&sftp]);

        let row = service.rows().remove(0);
        service.forget(&row).unwrap();

        let rest = service.rows();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].profile.host, "b.example");
    }

    #[test]
    fn test_operations_are_routed_to_the_owning_registry() {
        // 行が別レジストリの接続を巻き込んで消さないこと。
        let sftp = MockRegistry::with(vec![profile("sftp", "host", 22, Some("u"))]);
        let ftp = MockRegistry::with(vec![profile("ftp", "host", 21, Some("u"))]);
        let service = ConnectionManagerService::new(vec![&sftp, &ftp]);

        // 並びは FTP → SFTP。FTP の行を消す。
        let rows = service.rows();
        assert_eq!(rows[0].profile.scheme, "ftp");
        service.forget(&rows[0]).unwrap();

        assert_eq!(MockRegistry::recorded(&ftp.forgotten).len(), 1);
        assert!(
            MockRegistry::recorded(&sftp.forgotten).is_empty(),
            "SFTP 側は無傷"
        );
        assert_eq!(sftp.list().len(), 1);
    }

    #[test]
    fn test_forget_propagates_the_error() {
        let sftp = MockRegistry::with(vec![profile("sftp", "host", 22, Some("u"))])
            .failing_forget("disk is full");
        let service = ConnectionManagerService::new(vec![&sftp]);
        let row = service.rows().remove(0);
        assert!(service.forget(&row).is_err());
    }

    #[test]
    fn test_forget_replaced_cleans_up_only_when_the_endpoint_changed() {
        let sftp = MockRegistry::with(vec![profile("sftp", "old.example", 22, Some("u"))]);
        let service = ConnectionManagerService::new(vec![&sftp]);
        let row = service.rows().remove(0);

        // 同じ接続先へ保存し直した（ユーザー名だけ変えた）→ upsert 済みなので何もしない。
        service
            .forget_replaced(&row, &profile("sftp", "old.example", 22, Some("other")))
            .unwrap();
        assert!(
            MockRegistry::recorded(&sftp.forgotten).is_empty(),
            "identity が同じなら古いエントリを消してはいけない（消すと保存したばかりの接続が消える）"
        );

        // ホストを変えた → 古いプロファイルと DPAPI ファイルが孤児になるので消す。
        service
            .forget_replaced(&row, &profile("sftp", "new.example", 22, Some("u")))
            .unwrap();
        assert_eq!(
            MockRegistry::recorded(&sftp.forgotten),
            vec!["sftp_old_example_p22".to_string()]
        );
    }

    #[test]
    fn test_forget_replaced_detects_a_port_only_change() {
        // ポートも identity。ホストが同じでも別エンドポイントなので後始末が要る。
        let sftp = MockRegistry::with(vec![profile("sftp", "host", 22, Some("u"))]);
        let service = ConnectionManagerService::new(vec![&sftp]);
        let row = service.rows().remove(0);

        service
            .forget_replaced(&row, &profile("sftp", "host", 2222, Some("u")))
            .unwrap();
        assert_eq!(MockRegistry::recorded(&sftp.forgotten).len(), 1);
    }
}
