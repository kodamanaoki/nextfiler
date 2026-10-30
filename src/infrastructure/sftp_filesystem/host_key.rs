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
use crate::infrastructure::fingerprint_store::FingerprintStore;
use crate::infrastructure::json_file::StoreLoadProblem;
use std::path::PathBuf;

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
/// スレッド横断で共有するため内部を [`std::sync::Mutex`] で保護する。1 プロセス内で
/// [`std::sync::Arc`] 共有し、接続ハンドラー（検証）と UI（TOFU 受理での更新）が使う。
///
/// 中身は [`FingerprintStore`]（SFTP と証明書 TOFU の共通ストア）。
pub struct KnownHostsStore {
    inner: FingerprintStore,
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
        Self {
            inner: FingerprintStore::with_path(file_path, "known_hosts"),
        }
    }

    /// 読み込み時に問題があったか。接続フローが TOFU ダイアログで利用者へ知らせるために使う。
    pub fn load_problem(&self) -> Option<StoreLoadProblem> {
        self.inner.load_problem()
    }

    /// 記録済みフィンガープリントを返す（未記録なら `None`）。
    /// [`Self::trust_for_session`] で入れたこのセッションだけの信頼も含む。
    pub fn get(&self, host: &str, port: u16) -> Option<String> {
        self.inner.get(host, port)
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
    ///
    /// ファイルへの書き込みが成功してからメモリへ反映する。失敗時（`Err`）はメモリを一切変えない
    /// ので、記録されたことにはならない。保存できないが今回の接続は続けたい場合は
    /// [`Self::trust_for_session`] を使う。
    pub fn insert(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        self.inner.insert(host, port, fingerprint)
    }

    /// このセッションだけ信頼する（ファイルへは書かない。再起動で消える）。
    pub fn trust_for_session(&self, host: &str, port: u16, fingerprint: &str) {
        self.inner.trust_for_session(host, port, fingerprint);
    }

    /// ホストの記録を削除して永続化する（接続プロファイル削除時に呼ぶ）。存在しなければ何もしない。
    /// セッション限りの信頼は常に消える。保存済みの記録はファイルの更新が成功してから消える。
    pub fn remove(&self, host: &str, port: u16) -> Result<(), AppError> {
        self.inner.remove(host, port)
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

    #[test]
    fn corrupt_file_is_kept_in_backup_across_insert() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts.json");
        {
            let store = KnownHostsStore::with_path(path.clone());
            store.insert("a", 22, "SHA256:aaa").unwrap();
            store.insert("b", 22, "SHA256:bbb").unwrap();
        }
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 3);
        std::fs::write(&path, &bytes).unwrap();

        let store = KnownHostsStore::with_path(path.clone());
        let backup = dir.path().join("known_hosts.json.invalid");
        assert_eq!(
            store.load_problem(),
            Some(StoreLoadProblem::Preserved(backup.clone()))
        );
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        // 記録が読めなかったので b は未知として扱われる。
        assert_eq!(store.evaluate("b", 22, "SHA256:bbb"), HostKeyStatus::New);

        store.insert("c", 22, "SHA256:ccc").unwrap();
        // 退避した原本は a と b を含む壊れた JSON のまま残る。
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
    }

    #[test]
    fn unpreservable_corrupt_file_refuses_insert_and_keeps_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        // 退避先の名前を全部ディレクトリで塞いで、退避を失敗させる。
        crate::infrastructure::json_file::block_all_backups(&path);

        let store = KnownHostsStore::with_path(path.clone());
        assert_eq!(store.load_problem(), Some(StoreLoadProblem::NotWritable));
        assert!(store.insert("c", 22, "SHA256:ccc").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not valid json");
    }

    #[test]
    fn missing_file_is_not_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts.json");
        let store = KnownHostsStore::with_path(path.clone());
        assert_eq!(store.load_problem(), None);
        store.insert("host", 22, "SHA256:abc").unwrap();
        let reloaded = KnownHostsStore::with_path(path);
        assert_eq!(
            reloaded.evaluate("host", 22, "SHA256:abc"),
            HostKeyStatus::Match
        );
    }

    #[test]
    fn backup_keeps_reporting_after_the_original_is_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        let backup = dir.path().join("known_hosts.json.invalid");

        let store = KnownHostsStore::with_path(path.clone());
        assert_eq!(
            store.load_problem(),
            Some(StoreLoadProblem::Preserved(backup.clone()))
        );
        store.insert("c", 22, "SHA256:ccc").unwrap();

        // 本体は正しい JSON に置き換わったが、退避が残る間は問題として報告し続ける。
        let reloaded = KnownHostsStore::with_path(path.clone());
        assert_eq!(
            reloaded.load_problem(),
            Some(StoreLoadProblem::Preserved(backup.clone()))
        );
        assert_eq!(
            reloaded.evaluate("c", 22, "SHA256:ccc"),
            HostKeyStatus::Match
        );

        std::fs::remove_file(&backup).unwrap();
        let cleared = KnownHostsStore::with_path(path);
        assert_eq!(cleared.load_problem(), None);
    }

    #[test]
    fn remove_is_refused_without_touching_memory_when_not_writable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        crate::infrastructure::json_file::block_all_backups(&path);

        let store = KnownHostsStore::with_path(path.clone());
        assert_eq!(store.load_problem(), Some(StoreLoadProblem::NotWritable));
        // 拒否された insert はメモリにも残らない（#2876）。
        assert!(store.insert("c", 22, "SHA256:ccc").is_err());
        assert!(store.get("c", 22).is_none());
        // セッション限りの信頼は入り、remove はファイルを書けず Err でも、その分は消える。
        store.trust_for_session("c", 22, "SHA256:ccc");
        assert!(store.get("c", 22).is_some());
        assert!(store.remove("c", 22).is_err());
        assert!(store.get("c", 22).is_none());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not valid json");
    }
}
