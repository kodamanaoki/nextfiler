//! FTPS サーバー証明書の TOFU（Trust On First Use）検証と信頼済み証明書の永続化（#871）。
//!
//! FTPS（Explicit TLS）は公的 CA・社内 CA・自己署名と様々な証明書を提示する。公的 CA だけを
//! 信頼するルート検証では自己署名・社内 CA サーバーに繋がらないため、SFTP のホスト鍵 TOFU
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
//! 暗号化。[`crate::infrastructure::credential`] 参照）。本モジュールは rustls 型に依存せず
//! **文字列のフィンガープリントのみ**を扱うため、ネットワーク・TLS なしに単体テストできる。

use crate::domain::error::AppError;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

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
/// [`std::sync::Arc`] 共有し、TLS 検証（照合）と UI（TOFU 受理での更新）が使う。
/// [`crate::infrastructure::sftp_filesystem::host_key::KnownHostsStore`] の証明書版。
#[derive(Debug)]
pub struct TrustedCertsStore {
    file_path: PathBuf,
    /// `host:port` → `SHA256:...` の対応。ロード済みキャッシュ兼、保存元。
    entries: Mutex<BTreeMap<String, String>>,
}

/// `host` と `port` から信頼ストアのキー（`host:port`）を作る。
fn endpoint_key(host: &str, port: u16) -> String {
    format!("{}:{}", host, port)
}

impl TrustedCertsStore {
    /// 既定の保存先 `<data_dir>/nextfiler/ftp_trusted_certs.json` を使うストアを構築し、
    /// 既存の内容をロードする。
    pub fn new() -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push("ftp_trusted_certs.json");
        Self::with_path(path)
    }

    /// 保存先ファイルを明示してストアを構築し、既存の内容をロードする。
    pub fn with_path(file_path: PathBuf) -> Self {
        let entries = Self::load_from(&file_path);
        Self {
            file_path,
            entries: Mutex::new(entries),
        }
    }

    fn load_from(path: &PathBuf) -> BTreeMap<String, String> {
        if !path.exists() {
            return BTreeMap::new();
        }
        match std::fs::read_to_string(path) {
            Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
            Err(e) => {
                log::warn!("Failed to read ftp_trusted_certs {:?}: {}", path, e);
                BTreeMap::new()
            }
        }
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
    pub fn remove(&self, host: &str, port: u16) -> Result<(), AppError> {
        let removed = {
            let mut guard = self.entries.lock().unwrap();
            guard.remove(&endpoint_key(host, port)).is_some()
        };
        if removed { self.persist() } else { Ok(()) }
    }

    fn persist(&self) -> Result<(), AppError> {
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;
        }
        let json = {
            let guard = self.entries.lock().unwrap();
            serde_json::to_string_pretty(&*guard)
                .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?
        };
        std::fs::write(&self.file_path, json)
            .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))
    }
}

impl Default for TrustedCertsStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, TrustedCertsStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustedCertsStore::with_path(dir.path().join("ftp_trusted_certs.json"));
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
        let path = dir.path().join("ftp_trusted_certs.json");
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
}
