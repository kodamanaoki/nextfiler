//! SFTP ホスト鍵の TOFU（Trust On First Use）検証と known_hosts 永続化（#539）。
//!
//! SSH 接続のなりすまし（MITM）を防ぐため、サーバーが提示するホスト公開鍵の
//! フィンガープリント（SHA256）を初回に記録し、以後は一致を要求する。
//!
//! - **未知（New）**: 初回接続。UI が TOFU ダイアログで受理を確認し、受理なら
//!   [`KnownHostsStore::insert`] で記録する。
//! - **一致（Match）**: 記録済みと同一。そのまま接続してよい。
//! - **不一致（Mismatch）**: 記録済みと異なる鍵。中間者攻撃かサーバー鍵の入れ替え。
//!   既定では拒否し、UI が明示的な警告のうえでのみ更新を許す。
//!
//! フィンガープリント自体は秘匿情報ではないため、known_hosts は平文 JSON で保存する
//! （資格情報は別途 DPAPI 暗号化。[`crate::infrastructure::credential`] 参照）。
//! 本モジュールは russh 型に依存せず**文字列のフィンガープリントのみ**を扱うため、
//! ネットワーク・鍵生成なしに単体テストできる。

use crate::domain::error::AppError;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// 記録済みホスト鍵と提示鍵の照合結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    /// 未知のホスト（初回接続）。TOFU 対象。
    New,
    /// 記録済みと一致。
    Match,
    /// 記録済みと**不一致**（改竄・鍵入れ替えの疑い）。`stored` は記録済みの
    /// フィンガープリント。
    Mismatch { stored: String },
}

/// ホスト鍵検証中に捕捉した、サーバー提示鍵とその評価結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedHostKey {
    /// サーバーが提示した公開鍵の SHA256 フィンガープリント（`SHA256:...` 形式）。
    pub fingerprint: String,
    /// 記録済みとの照合結果。
    pub status: HostKeyStatus,
}

/// `host:port` をキーにホスト鍵フィンガープリントを永続化する known_hosts ストア。
///
/// スレッド横断で共有するため内部を [`Mutex`] で保護する。1 プロセス内で
/// [`std::sync::Arc`] 共有し、接続ハンドラー（検証）と UI（TOFU 受理での更新）が使う。
pub struct KnownHostsStore {
    file_path: PathBuf,
    /// `host:port` → `SHA256:...` の対応。ロード済みキャッシュ兼、保存元。
    entries: Mutex<BTreeMap<String, String>>,
}

/// `host` と `port` から known_hosts のキー（`host:port`）を作る。
fn endpoint_key(host: &str, port: u16) -> String {
    format!("{}:{}", host, port)
}

impl KnownHostsStore {
    /// 既定の保存先 `<data_dir>/nextfiler/known_hosts.json` を使うストアを構築し、
    /// 既存の内容をロードする。
    pub fn new() -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push("known_hosts.json");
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
                log::warn!("Failed to read known_hosts {:?}: {}", path, e);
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
    pub fn evaluate(&self, host: &str, port: u16, presented: &str) -> HostKeyStatus {
        match self.get(host, port) {
            None => HostKeyStatus::New,
            Some(stored) if stored == presented => HostKeyStatus::Match,
            Some(stored) => HostKeyStatus::Mismatch { stored },
        }
    }

    /// フィンガープリントを記録して永続化する（TOFU 受理・鍵更新の確定時に呼ぶ）。
    /// 既存エントリは上書きする。
    pub fn insert(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        {
            let mut guard = self.entries.lock().unwrap();
            guard.insert(endpoint_key(host, port), fingerprint.to_string());
        }
        self.persist()
    }

    /// ホストの記録を削除して永続化する（接続プロファイル削除時に呼ぶ）。存在しなければ何もしない。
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

impl Default for KnownHostsStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, KnownHostsStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = KnownHostsStore::with_path(dir.path().join("known_hosts.json"));
        (dir, store)
    }

    #[test]
    fn test_unknown_host_is_new() {
        let (_d, store) = temp_store();
        assert_eq!(
            store.evaluate("example.com", 22, "SHA256:abc"),
            HostKeyStatus::New
        );
    }

    #[test]
    fn test_insert_then_match() {
        let (_d, store) = temp_store();
        store.insert("example.com", 22, "SHA256:abc").unwrap();
        assert_eq!(
            store.evaluate("example.com", 22, "SHA256:abc"),
            HostKeyStatus::Match
        );
        assert_eq!(store.get("example.com", 22).as_deref(), Some("SHA256:abc"));
    }

    #[test]
    fn test_mismatch_reports_stored() {
        let (_d, store) = temp_store();
        store.insert("example.com", 22, "SHA256:abc").unwrap();
        assert_eq!(
            store.evaluate("example.com", 22, "SHA256:xyz"),
            HostKeyStatus::Mismatch {
                stored: "SHA256:abc".to_string()
            }
        );
    }

    #[test]
    fn test_port_disambiguates_host() {
        // 同一ホストでも別ポートは別サービス。鍵を共有しない。
        let (_d, store) = temp_store();
        store.insert("example.com", 22, "SHA256:aaa").unwrap();
        assert_eq!(
            store.evaluate("example.com", 2222, "SHA256:bbb"),
            HostKeyStatus::New
        );
        store.insert("example.com", 2222, "SHA256:bbb").unwrap();
        assert_eq!(
            store.evaluate("example.com", 22, "SHA256:aaa"),
            HostKeyStatus::Match
        );
        assert_eq!(
            store.evaluate("example.com", 2222, "SHA256:bbb"),
            HostKeyStatus::Match
        );
    }

    #[test]
    fn test_persistence_across_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts.json");
        {
            let store = KnownHostsStore::with_path(path.clone());
            store.insert("host", 22, "SHA256:persisted").unwrap();
        }
        // 別インスタンスで再ロードしても記録が残る。
        let reloaded = KnownHostsStore::with_path(path);
        assert_eq!(
            reloaded.get("host", 22).as_deref(),
            Some("SHA256:persisted")
        );
    }

    #[test]
    fn test_insert_overwrites_on_accepted_key_change() {
        let (_d, store) = temp_store();
        store.insert("host", 22, "SHA256:old").unwrap();
        // 明示的な鍵更新（UI が警告のうえ受理した場合）。
        store.insert("host", 22, "SHA256:new").unwrap();
        assert_eq!(
            store.evaluate("host", 22, "SHA256:new"),
            HostKeyStatus::Match
        );
    }

    #[test]
    fn test_remove_forgets_host() {
        let (_d, store) = temp_store();
        store.insert("host", 22, "SHA256:abc").unwrap();
        store.remove("host", 22).unwrap();
        assert_eq!(store.evaluate("host", 22, "SHA256:abc"), HostKeyStatus::New);
        // 存在しないホストの削除は何もしない（エラーにしない）。
        store.remove("host", 22).unwrap();
    }
}
