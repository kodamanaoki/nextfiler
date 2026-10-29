//! TLS サーバー証明書の TOFU（Trust On First Use）検証と信頼済み証明書の永続化。
//!
//! FTPS（#871）と WebDAV over HTTPS（`davs://`、#870）は、公的 CA・社内 CA・自己署名と
//! 様々な証明書を提示する。公的 CA だけを信頼するルート検証では自己署名・社内 CA のサーバー
//! （NAS・セルフホストの Nextcloud/ownCloud 等）に繋がらないため、SFTP のホスト鍵 TOFU
//! （[`crate::infrastructure::sftp_filesystem::host_key`]）と同思想で、サーバー証明書の
//! フィンガープリント（SHA256 over DER）を初回に記録し以後は一致を要求する。
//!
//! - **未知（New）**: 初回接続。UI が TOFU ダイアログで受理を確認し、受理なら
//!   [`TrustedCertsStore::insert`] で記録する。
//! - **一致（Match）**: 記録済みと同一。そのまま接続してよい。
//! - **不一致（Mismatch）**: 記録済みと異なる証明書。中間者攻撃か証明書更新。既定では拒否し、
//!   UI が明示的な警告のうえでのみ更新を許す（証明書更新でも改めて受理を求める）。
//!
//! フィンガープリント自体は秘匿情報ではないため平文 JSON で保存する（資格情報は別途 DPAPI
//! 暗号化。[`crate::infrastructure::credential`] 参照）。信頼ストアはスキームごとに別ファイル
//! （[`TrustedCertsStore::for_scheme`]）とし、FTPS と WebDAV の信頼を混同させない。
//!
//! # モジュール構成
//!
//! - [`TrustedCertsStore`] / [`CertStatus`] / [`fingerprint_of_der`] — rustls 非依存の判定・永続化。
//!   ネットワーク・TLS なしに単体テストできる。
//! - [`TofuCertVerifier`] / [`build_tofu_tls_config`] — 上記を rustls の
//!   [`ServerCertVerifier`] へ接続する層。プロトコル（FTPS / HTTPS）を問わず共用する。
//! - [`platform_trust`] — TOFU とは**別に**、Windows の証明書ストアでも検証できるかを見る層
//!   （#1035）。接続の可否はここでは変わらず、外部アプリへ URL を引き渡してよいかの材料になる。

pub mod platform_trust;

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::error::AppError;
use crate::infrastructure::cert_tofu::platform_trust::ChainVerifier;
use crate::infrastructure::json_file::{
    StoreLoadProblem, load_json_for_cache, write_json_atomically,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// 記録済み証明書と提示証明書の照合結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CertStatus {
    /// 未知のサーバー（初回接続）。TOFU 対象。
    New,
    /// 記録済みと一致。
    Match,
    /// 記録済みと**不一致**（中間者攻撃・証明書更新の疑い）。`stored` は記録済みの
    /// フィンガープリント。
    Mismatch { stored: String },
}

/// TLS ハンドシェイクで捕捉した、サーバー提示証明書とその評価結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedCert {
    /// サーバーが提示したリーフ証明書の SHA256 フィンガープリント（`SHA256:HEX` 形式）。
    pub fingerprint: String,
    /// 記録済みとの照合結果。
    pub status: CertStatus,
    /// 提示チェーンを **Windows の証明書ストア**でも検証できたか（#1035）。
    ///
    /// TOFU の可否（`status`）とは独立で、接続の成否には影響しない。**外部アプリ
    /// （デスクトップ Office）へ URL を引き渡してよいか**の判断材料で、判定器を渡していない
    /// 接続（FTPS）や検証できなかった場合は偽になる。
    pub platform_trusted: bool,
}

/// リーフ証明書（DER）の SHA256 フィンガープリントを `SHA256:HEX`（大文字16進）で返す。
///
/// SSH の `SHA256:base64` とは表記が異なるが、証明書指紋は大文字16進が慣例のため 16 進で表す。
pub fn fingerprint_of_der(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    let hex: String = digest.iter().map(|b| format!("{b:02X}")).collect();
    format!("SHA256:{hex}")
}

/// `host:port` をキーに信頼済み証明書フィンガープリントを永続化するストア。
///
/// スレッド横断で共有するため内部を [`Mutex`] で保護する。1 プロセス内で
/// [`Arc`] 共有し、TLS 検証（照合）と UI（TOFU 受理での更新）が使う。
/// [`crate::infrastructure::sftp_filesystem::host_key::KnownHostsStore`] の証明書版。
#[derive(Debug)]
pub struct TrustedCertsStore {
    file_path: PathBuf,
    /// `host:port` → `SHA256:...` の対応。ロード済みキャッシュ兼、保存元。
    entries: Mutex<BTreeMap<String, String>>,
    /// 読み込み時の問題（壊れた原本の退避済み／書き込み拒否）。無ければ `None`。
    load_problem: Option<StoreLoadProblem>,
}

/// 削除しようとしている接続と**同じ (host, port)** を使う別のプロファイルが残るか（#1329）。
///
/// 信頼記録のキーは `host:port` だけで scheme を含まない。したがって 1 つのストアを共有する
/// `ftp` / `ftps`（WebDAV なら `webdav` / `davs`）では、片方を消すともう片方の記録まで消える。
///
/// 現実に踏むのは**編集でスキームを切り替えた**ときで、`ftp://h:21` → `ftps://h:21` は
/// 明示 FTPS（AUTH TLS）が 21 番のままなので普通に起こる。新しい FTPS 接続が証明書を受理・
/// 保存した直後に、置き換え前の FTP プロファイルの削除が同じキーの記録を消してしまい、次の
/// 再接続で「未登録の証明書」として TOFU を問い直すことになる。残る側が同じキーを使うなら
/// 記録には手を出さない。
pub fn trust_record_is_shared_with_other_profile(
    profiles: &[ConnectionProfile],
    target: &ConnectionProfile,
) -> bool {
    profiles
        .iter()
        .any(|p| p.host == target.host && p.port == target.port && !p.same_endpoint(target))
}

/// `host` と `port` から信頼ストアのキー（`host:port`）を作る。
fn endpoint_key(host: &str, port: u16) -> String {
    format!("{}:{}", host, port)
}

impl TrustedCertsStore {
    /// スキーム専用の保存先 `<data_dir>/nextfiler/<scheme>_trusted_certs.json` を使うストアを
    /// 構築し、既存の内容をロードする。
    ///
    /// スキームごとに分けるのは、FTPS と WebDAV(HTTPS) で同一ホストでも別サービス・別証明書で
    /// あり得るため（信頼を混同させない）。`scheme="ftp"` のとき従来の
    /// `ftp_trusted_certs.json` と一致するので、既存の信頼記録をそのまま引き継げる。
    pub fn for_scheme(scheme: &str) -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push(format!("{scheme}_trusted_certs.json"));
        Self::with_path(path)
    }

    /// 保存先ファイルを明示してストアを構築し、既存の内容をロードする。
    pub fn with_path(file_path: PathBuf) -> Self {
        let (entries, load_problem) =
            load_json_for_cache::<BTreeMap<String, String>>(&file_path, "trusted certs");
        Self {
            file_path,
            entries: Mutex::new(entries),
            load_problem,
        }
    }

    /// 読み込み時に問題があったか。接続フローが TOFU ダイアログで利用者へ知らせるために使う。
    pub fn load_problem(&self) -> Option<StoreLoadProblem> {
        self.load_problem.clone()
    }

    /// 記録済みフィンガープリントを返す（未記録なら `None`）。
    pub fn get(&self, host: &str, port: u16) -> Option<String> {
        self.entries
            .lock()
            .unwrap()
            .get(&endpoint_key(host, port))
            .cloned()
    }

    /// 提示されたフィンガープリントを記録済みと照合する（副作用なし）。
    pub fn evaluate(&self, host: &str, port: u16, presented: &str) -> CertStatus {
        match self.get(host, port) {
            None => CertStatus::New,
            Some(stored) if stored == presented => CertStatus::Match,
            Some(stored) => CertStatus::Mismatch { stored },
        }
    }

    /// フィンガープリントを記録して永続化する（TOFU 受理・証明書更新の確定時に呼ぶ）。
    /// 既存エントリは上書きする。
    pub fn insert(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        {
            let mut guard = self.entries.lock().unwrap();
            guard.insert(endpoint_key(host, port), fingerprint.to_string());
        }
        self.persist()
    }

    /// サーバーの記録を削除して永続化する（接続プロファイル削除時に呼ぶ）。存在しなければ何もしない。
    ///
    /// 削除して**よいか**は [`trust_record_is_shared_with_other_profile`] で先に確かめること。
    /// 記録のキーは `host:port` だけで scheme を含まないため、同じホスト・ポートを使う別
    /// スキームの接続が残っていると巻き添えで消える。
    pub fn remove(&self, host: &str, port: u16) -> Result<(), AppError> {
        // NotWritable ではメモリを変える前に拒否する（変えると 2 回目の削除が素通りする）。
        self.refuse_if_not_writable()?;
        let removed = {
            let mut guard = self.entries.lock().unwrap();
            guard.remove(&endpoint_key(host, port)).is_some()
        };
        if removed { self.persist() } else { Ok(()) }
    }

    /// 読めなかった原本・退避できなかった原本は、このセッションでは上書きしない。
    fn refuse_if_not_writable(&self) -> Result<(), AppError> {
        if matches!(self.load_problem, Some(StoreLoadProblem::NotWritable)) {
            return Err(AppError::Io(std::io::Error::other(format!(
                "refusing to overwrite {}: the existing file could not be read or preserved",
                self.file_path.display()
            ))));
        }
        Ok(())
    }

    fn persist(&self) -> Result<(), AppError> {
        self.refuse_if_not_writable()?;
        // ロックを握ったままディスクへ書く（並行する書き込みの順序が入れ替わらないようにするため）。
        let guard = self.entries.lock().unwrap();
        write_json_atomically(&self.file_path, &*guard)
    }
}

// ─── rustls 連携（TOFU 検証器）────────────────────────────────────────────

/// 証明書検証ポリシー。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertMode {
    /// 記録済みかつ一致する証明書のみ受理する（通常接続）。
    Strict,
    /// どの証明書も受理し、提示証明書と評価結果を捕捉するだけにする（TOFU プローブ）。
    CaptureOnly,
}

/// ring を crypto backend にした CryptoProvider を返す（TLS 署名検証に使う）。
///
/// reqwest を `rustls-no-provider` 構成にしている都合でプロセス既定が未設定になり得るため、
/// プロセス既定に依存せず明示的に構築する。
fn ring_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// 指紋 TOFU でサーバー証明書を検証する rustls の [`ServerCertVerifier`]。
///
/// 公的 CA チェーンやホスト名は検証せず（TOFU がそれを置き換える）、リーフ証明書の SHA256
/// 指紋を [`TrustedCertsStore`] と照合する。ハンドシェイク署名（サーバーが秘密鍵を保持する
/// 証明）は crypto provider の既定アルゴリズムで検証し、なりすましを防ぐ。
#[derive(Debug)]
pub struct TofuCertVerifier {
    store: Arc<TrustedCertsStore>,
    host: String,
    port: u16,
    mode: CertMode,
    /// 検証中に捕捉した提示証明書と評価結果（接続後に呼び出し側が参照する）。
    captured: Arc<Mutex<Option<CapturedCert>>>,
    provider: Arc<CryptoProvider>,
    /// OS の信頼設定でもチェーンを検証する判定器（#1035）。`None` なら判定しない
    /// （＝ `platform_trusted` は常に偽）。
    chain_verifier: Option<Arc<dyn ChainVerifier>>,
}

impl ServerCertVerifier for TofuCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fingerprint = fingerprint_of_der(end_entity.as_ref());
        let status = self.store.evaluate(&self.host, self.port, &fingerprint);
        // OS 側の検証はここ（ハンドシェイク中）で済ませる。提示チェーンが手元にあるのは
        // この瞬間だけで、後から判定しようとすると接続をやり直す羽目になる（#1035）。
        let platform_trusted = self.chain_verifier.as_ref().is_some_and(|verifier| {
            let mut chain: Vec<&[u8]> = Vec::with_capacity(1 + intermediates.len());
            chain.push(end_entity.as_ref());
            chain.extend(intermediates.iter().map(|der| der.as_ref()));
            verifier.is_trusted(&chain, &self.host)
        });
        *self.captured.lock().unwrap() = Some(CapturedCert {
            fingerprint,
            status: status.clone(),
            platform_trusted,
        });
        match self.mode {
            // TOFU プローブはどの証明書も受理して指紋を捕捉するだけ。
            CertMode::CaptureOnly => Ok(ServerCertVerified::assertion()),
            CertMode::Strict => match status {
                CertStatus::Match => Ok(ServerCertVerified::assertion()),
                CertStatus::New => Err(rustls::Error::General(
                    "unknown server certificate (not yet trusted)".to_string(),
                )),
                CertStatus::Mismatch { .. } => Err(rustls::Error::General(
                    "server certificate mismatch (possible man-in-the-middle)".to_string(),
                )),
            },
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// 指紋 TOFU 検証器を組み込んだ rustls [`ClientConfig`] を構築する。
///
/// 戻り値の 2 番目は、ハンドシェイク中に捕捉した提示証明書を受け取るための共有セル。
/// 接続後に参照して TOFU ダイアログの提示内容（指紋・照合結果）に使う
/// （[`CertMode::CaptureOnly`] のプローブでは必ず埋まる）。
///
/// `chain_verifier` を渡すと、TOFU とは別に OS の信頼設定でも検証して結果を
/// [`CapturedCert::platform_trusted`] に載せる（#1035）。接続の可否は変わらない。外部アプリへ
/// URL を引き渡す経路を持つプロトコルだけが渡す（WebDAV は
/// [`WindowsChainVerifier`](platform_trust::WindowsChainVerifier)、FTPS は `None`）。
pub fn build_tofu_tls_config(
    store: Arc<TrustedCertsStore>,
    host: &str,
    port: u16,
    mode: CertMode,
    chain_verifier: Option<Arc<dyn ChainVerifier>>,
) -> (Arc<ClientConfig>, Arc<Mutex<Option<CapturedCert>>>) {
    let captured = Arc::new(Mutex::new(None));
    let provider = ring_provider();
    let verifier = Arc::new(TofuCertVerifier {
        store,
        host: host.to_string(),
        port,
        mode,
        captured: captured.clone(),
        provider: provider.clone(),
        chain_verifier,
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring provider supports safe default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    (Arc::new(config), captured)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, TrustedCertsStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustedCertsStore::with_path(dir.path().join("trusted_certs.json"));
        (dir, store)
    }

    #[test]
    fn test_fingerprint_of_der_is_stable_uppercase_hex() {
        // 既知ベクタ: SHA256("") = e3b0c442...。大文字 16 進・`SHA256:` 接頭。
        let fp = fingerprint_of_der(b"");
        assert_eq!(
            fp,
            "SHA256:E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
        );
        // 同じ入力なら同じ指紋、違う入力なら違う指紋。
        assert_eq!(
            fingerprint_of_der(b"cert-bytes"),
            fingerprint_of_der(b"cert-bytes")
        );
        assert_ne!(fingerprint_of_der(b"a"), fingerprint_of_der(b"b"));
    }

    #[test]
    fn test_unknown_server_is_new() {
        let (_d, store) = temp_store();
        assert_eq!(
            store.evaluate("example.com", 21, "SHA256:ABC"),
            CertStatus::New
        );
    }

    #[test]
    fn test_insert_then_match() {
        let (_d, store) = temp_store();
        store.insert("example.com", 21, "SHA256:ABC").unwrap();
        assert_eq!(
            store.evaluate("example.com", 21, "SHA256:ABC"),
            CertStatus::Match
        );
        assert_eq!(store.get("example.com", 21).as_deref(), Some("SHA256:ABC"));
    }

    #[test]
    fn test_mismatch_reports_stored() {
        let (_d, store) = temp_store();
        store.insert("example.com", 21, "SHA256:ABC").unwrap();
        assert_eq!(
            store.evaluate("example.com", 21, "SHA256:XYZ"),
            CertStatus::Mismatch {
                stored: "SHA256:ABC".to_string()
            }
        );
    }

    fn tofu_profile(scheme: &str, host: &str, port: Option<u16>) -> ConnectionProfile {
        ConnectionProfile {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port,
            path: None,
            username: None,
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    #[test]
    fn test_trust_record_sharing_is_decided_by_host_and_port_only() {
        // #1329: 信頼記録のキーは scheme を含まない。編集で ftp://h:21 → ftps://h:21 と
        // 切り替えたとき、置き換え前の削除が新しい方の記録を巻き込まないための判定。
        let plain = tofu_profile("ftp", "h", Some(21));
        let secure = tofu_profile("ftps", "h", Some(21));
        let other_port = tofu_profile("ftps", "h", Some(990));
        let other_host = tofu_profile("ftps", "other", Some(21));

        assert!(
            trust_record_is_shared_with_other_profile(&[plain.clone(), secure], &plain),
            "同じ host:port の別スキームが残るなら共有している"
        );
        assert!(
            !trust_record_is_shared_with_other_profile(std::slice::from_ref(&plain), &plain),
            "自分しかいなければ共有していない"
        );
        assert!(
            !trust_record_is_shared_with_other_profile(&[plain.clone(), other_port], &plain),
            "ポートが違えば別のキー"
        );
        assert!(
            !trust_record_is_shared_with_other_profile(&[plain.clone(), other_host], &plain),
            "ホストが違えば別のキー"
        );
    }

    #[test]
    fn test_port_disambiguates_host() {
        // 同一ホストでも別ポートは別サービス。証明書を共有しない。
        let (_d, store) = temp_store();
        store.insert("example.com", 21, "SHA256:AAA").unwrap();
        assert_eq!(
            store.evaluate("example.com", 990, "SHA256:BBB"),
            CertStatus::New
        );
    }

    #[test]
    fn test_persistence_across_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted_certs.json");
        {
            let store = TrustedCertsStore::with_path(path.clone());
            store.insert("host", 21, "SHA256:PERSISTED").unwrap();
        }
        let reloaded = TrustedCertsStore::with_path(path);
        assert_eq!(
            reloaded.get("host", 21).as_deref(),
            Some("SHA256:PERSISTED")
        );
    }

    #[test]
    fn test_insert_overwrites_on_accepted_cert_change() {
        let (_d, store) = temp_store();
        store.insert("host", 21, "SHA256:OLD").unwrap();
        // 明示的な証明書更新（UI が警告のうえ受理した場合）。
        store.insert("host", 21, "SHA256:NEW").unwrap();
        assert_eq!(store.evaluate("host", 21, "SHA256:NEW"), CertStatus::Match);
    }

    #[test]
    fn test_remove_forgets_server() {
        let (_d, store) = temp_store();
        store.insert("host", 21, "SHA256:ABC").unwrap();
        store.remove("host", 21).unwrap();
        assert_eq!(store.evaluate("host", 21, "SHA256:ABC"), CertStatus::New);
        // 存在しないサーバーの削除は何もしない（エラーにしない）。
        store.remove("host", 21).unwrap();
    }

    #[test]
    fn test_for_scheme_uses_separate_files_per_scheme() {
        // FTPS と WebDAV(HTTPS) で信頼ストアを分離する（同一ホストでも別サービス）。
        let ftp = TrustedCertsStore::for_scheme("ftp");
        let webdav = TrustedCertsStore::for_scheme("webdav");
        assert_ne!(ftp.file_path, webdav.file_path);
        assert!(
            ftp.file_path.ends_with("ftp_trusted_certs.json"),
            "既存 FTP 信頼記録を引き継ぐため従来のファイル名を保つ: {:?}",
            ftp.file_path
        );
        assert!(webdav.file_path.ends_with("webdav_trusted_certs.json"));
    }

    #[test]
    fn test_build_tofu_tls_config_constructs() {
        // build_tofu_tls_config が期待する「ring provider が安全既定バージョンを持つ」不変条件。
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TrustedCertsStore::with_path(
            dir.path().join("trusted_certs.json"),
        ));
        let (_config, captured) =
            build_tofu_tls_config(store, "example.com", 443, CertMode::CaptureOnly, None);
        // ハンドシェイク前は未捕捉。
        assert!(captured.lock().unwrap().is_none());
    }

    #[test]
    fn test_tofu_verifier_supports_signature_schemes() {
        let verifier = verifier_with_chain_verifier(CertMode::CaptureOnly, None);
        assert!(!verifier.supported_verify_schemes().is_empty());
    }

    // ─── OS 信頼判定の捕捉（#1035）──────────────────────────────────────

    /// 常に決まった答えを返す [`ChainVerifier`]。Win32 を呼ばずに捕捉経路だけを検証する。
    #[derive(Debug)]
    struct FixedChainVerifier(bool);

    impl ChainVerifier for FixedChainVerifier {
        fn is_trusted(&self, _chain: &[&[u8]], _host: &str) -> bool {
            self.0
        }
    }

    fn verifier_with_chain_verifier(
        mode: CertMode,
        chain_verifier: Option<Arc<dyn ChainVerifier>>,
    ) -> TofuCertVerifier {
        let dir = tempfile::tempdir().unwrap();
        TofuCertVerifier {
            store: Arc::new(TrustedCertsStore::with_path(
                dir.path().join("trusted_certs.json"),
            )),
            host: "nas.local".to_string(),
            port: 443,
            mode,
            captured: Arc::new(Mutex::new(None)),
            provider: ring_provider(),
            chain_verifier,
        }
    }

    /// ハンドシェイクを 1 回通し、捕捉された [`CapturedCert`] を返す。
    fn capture_through_handshake(verifier: &TofuCertVerifier) -> CapturedCert {
        verifier
            .verify_server_cert(
                &CertificateDer::from(b"leaf-der".to_vec()),
                &[CertificateDer::from(b"intermediate-der".to_vec())],
                &ServerName::try_from("nas.local").unwrap(),
                &[],
                UnixTime::now(),
            )
            .expect("CaptureOnly はどの証明書も受理する");
        verifier
            .captured
            .lock()
            .unwrap()
            .clone()
            .expect("ハンドシェイクで捕捉される")
    }

    #[test]
    fn test_platform_trust_is_captured_during_handshake() {
        // 判定器が真を返せば platform_trusted も真。TOFU の照合結果（未知 = New）とは独立。
        let verifier = verifier_with_chain_verifier(
            CertMode::CaptureOnly,
            Some(Arc::new(FixedChainVerifier(true))),
        );
        let captured = capture_through_handshake(&verifier);
        assert!(captured.platform_trusted);
        assert_eq!(captured.status, CertStatus::New);
    }

    #[test]
    fn test_platform_trust_is_false_when_chain_is_rejected() {
        let verifier = verifier_with_chain_verifier(
            CertMode::CaptureOnly,
            Some(Arc::new(FixedChainVerifier(false))),
        );
        assert!(!capture_through_handshake(&verifier).platform_trusted);
    }

    #[test]
    fn test_platform_trust_is_false_without_a_chain_verifier() {
        // 判定器を渡さないプロトコル（FTPS）は「判定していない」＝偽に倒す。
        let verifier = verifier_with_chain_verifier(CertMode::CaptureOnly, None);
        assert!(!capture_through_handshake(&verifier).platform_trusted);
    }

    #[test]
    fn corrupt_file_is_kept_in_backup_across_insert() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted_certs.json");
        {
            let store = TrustedCertsStore::with_path(path.clone());
            store.insert("a", 21, "SHA256:aaa").unwrap();
            store.insert("b", 21, "SHA256:bbb").unwrap();
        }
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 3);
        std::fs::write(&path, &bytes).unwrap();

        let store = TrustedCertsStore::with_path(path.clone());
        let backup = dir.path().join("trusted_certs.json.invalid");
        assert_eq!(
            store.load_problem(),
            Some(StoreLoadProblem::Preserved(backup.clone()))
        );
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        // 記録が読めなかったので b は未知として扱われる。
        assert_eq!(store.evaluate("b", 21, "SHA256:bbb"), CertStatus::New);

        store.insert("c", 21, "SHA256:ccc").unwrap();
        // 退避した原本は a と b を含む壊れた JSON のまま残る。
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
    }

    #[test]
    fn unpreservable_corrupt_file_refuses_insert_and_keeps_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted_certs.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        // 退避先の名前を全部ディレクトリで塞いで、退避を失敗させる。
        crate::infrastructure::json_file::block_all_backups(&path);

        let store = TrustedCertsStore::with_path(path.clone());
        assert_eq!(store.load_problem(), Some(StoreLoadProblem::NotWritable));
        assert!(store.insert("c", 21, "SHA256:ccc").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not valid json");
    }

    #[test]
    fn backup_keeps_reporting_after_the_original_is_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted_certs.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        let backup = dir.path().join("trusted_certs.json.invalid");

        let store = TrustedCertsStore::with_path(path.clone());
        assert_eq!(
            store.load_problem(),
            Some(StoreLoadProblem::Preserved(backup.clone()))
        );
        store.insert("c", 21, "SHA256:ccc").unwrap();

        // 本体は正しい JSON に置き換わったが、退避が残る間は問題として報告し続ける。
        let reloaded = TrustedCertsStore::with_path(path.clone());
        assert_eq!(
            reloaded.load_problem(),
            Some(StoreLoadProblem::Preserved(backup.clone()))
        );
        assert_eq!(reloaded.evaluate("c", 21, "SHA256:ccc"), CertStatus::Match);

        std::fs::remove_file(&backup).unwrap();
        let cleared = TrustedCertsStore::with_path(path);
        assert_eq!(cleared.load_problem(), None);
    }

    #[test]
    fn remove_is_refused_without_touching_memory_when_not_writable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted_certs.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        crate::infrastructure::json_file::block_all_backups(&path);

        let store = TrustedCertsStore::with_path(path.clone());
        assert_eq!(store.load_problem(), Some(StoreLoadProblem::NotWritable));
        // insert はメモリへ入れたあと persist が拒否する（順序は #2876 の範囲）。
        assert!(store.insert("c", 21, "SHA256:ccc").is_err());
        assert!(store.remove("c", 21).is_err());
        assert!(store.get("c", 21).is_some());
        assert!(store.remove("c", 21).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not valid json");
    }
}
