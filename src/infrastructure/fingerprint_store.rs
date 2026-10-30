//! `host:port` をキーにフィンガープリントを保持する TOFU ストアの共通部分（#2876）。
//!
//! SFTP の known_hosts（[`crate::infrastructure::sftp_filesystem::host_key`]）と、FTPS / WebDAV の
//! 信頼済み証明書（[`crate::infrastructure::cert_tofu`]）は、キー形式・ロード・永続化が同一なので
//! ここへ集約する。
//!
//! - **保存済み（`saved`）**: ファイルにある記録。ファイルへの書き込みが**成功してから**メモリへ反映する。
//!   書き込みに失敗したとき、メモリだけ信頼済みになって再起動で消える、という食い違いを作らない。
//! - **このセッションだけ（`session_only`）**: 保存できない（または保存しない）信頼の別枠。
//!   ファイルへは決して書かず、プロセスを終えれば消える。照合（[`FingerprintStore::get`]）は
//!   こちらを先に見る。

use crate::domain::error::AppError;
use crate::infrastructure::json_file::{
    StoreLoadProblem, load_json_for_cache, write_json_atomically,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Debug, Default)]
struct State {
    /// ファイルにある記録（`host:port` → `SHA256:...`）。
    saved: BTreeMap<String, String>,
    /// このセッションだけ信頼する記録。ファイルへは出さない。
    session_only: BTreeMap<String, String>,
}

/// `host` と `port` からストアのキー（`host:port`）を作る。
fn endpoint_key(host: &str, port: u16) -> String {
    format!("{}:{}", host, port)
}

/// フィンガープリントの永続ストア（スレッド横断で共有するため内部を [`Mutex`] で保護する）。
#[derive(Debug)]
pub struct FingerprintStore {
    file_path: PathBuf,
    state: Mutex<State>,
    /// 読み込み時の問題（壊れた原本の退避済み／書き込み拒否）。無ければ `None`。
    load_problem: Option<StoreLoadProblem>,
}

impl FingerprintStore {
    /// 保存先ファイルを明示してストアを構築し、既存の内容をロードする。
    /// `label` はロード時のログに出す名前。
    pub fn with_path(file_path: PathBuf, label: &str) -> Self {
        let (saved, load_problem) =
            load_json_for_cache::<BTreeMap<String, String>>(&file_path, label);
        Self {
            file_path,
            state: Mutex::new(State {
                saved,
                session_only: BTreeMap::new(),
            }),
            load_problem,
        }
    }

    /// 保存先ファイルのパス（ラッパー側のテストが既定パスを確かめるため）。
    #[cfg(test)]
    pub(crate) fn file_path(&self) -> &std::path::Path {
        &self.file_path
    }

    /// 読み込み時に問題があったか。
    pub fn load_problem(&self) -> Option<StoreLoadProblem> {
        self.load_problem.clone()
    }

    /// 記録済みフィンガープリントを返す。このセッションだけの信頼を先に見る。
    pub fn get(&self, host: &str, port: u16) -> Option<String> {
        let key = endpoint_key(host, port);
        let state = self.state.lock().unwrap();
        state
            .session_only
            .get(&key)
            .or_else(|| state.saved.get(&key))
            .cloned()
    }

    /// フィンガープリントを記録してファイルへ書く。既存エントリは上書きする。
    ///
    /// 書き込みが成功してからメモリへ反映する。失敗したときはメモリ（保存済みも
    /// セッション限りも）を一切変えず `Err` を返す。成功時は同じキーのセッション限りの記録を除く。
    pub fn insert(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        self.refuse_if_not_writable()?;
        let key = endpoint_key(host, port);
        // ロックを握ったままディスクへ書く（並行する書き込みの順序が入れ替わらないようにするため）。
        let mut state = self.state.lock().unwrap();
        let mut next = state.saved.clone();
        next.insert(key.clone(), fingerprint.to_string());
        write_json_atomically(&self.file_path, &next)?;
        state.saved = next;
        state.session_only.remove(&key);
        Ok(())
    }

    /// このセッションだけ信頼する。ファイルには触れず、失敗しない。
    pub fn trust_for_session(&self, host: &str, port: u16, fingerprint: &str) {
        self.state
            .lock()
            .unwrap()
            .session_only
            .insert(endpoint_key(host, port), fingerprint.to_string());
    }

    /// 記録を削除する。存在しなければ何もしない。
    ///
    /// セッション限りの記録はファイル不要なので無条件に除く。保存済みの記録は、
    /// 書き込めない状態ならメモリを変える前に拒否し、書き込みが成功してからメモリへ反映する。
    pub fn remove(&self, host: &str, port: u16) -> Result<(), AppError> {
        let key = endpoint_key(host, port);
        self.state.lock().unwrap().session_only.remove(&key);
        // NotWritable ではメモリを変える前に拒否する（変えると 2 回目の削除が素通りする）。
        self.refuse_if_not_writable()?;
        let mut state = self.state.lock().unwrap();
        if !state.saved.contains_key(&key) {
            return Ok(());
        }
        let mut next = state.saved.clone();
        next.remove(&key);
        write_json_atomically(&self.file_path, &next)?;
        state.saved = next;
        Ok(())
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 保存先の親ディレクトリの位置に通常ファイルを置き、書き込みが必ず失敗するストアを作る。
    fn failing_store() -> (tempfile::TempDir, PathBuf, FingerprintStore) {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let path = blocker.join("store.json");
        let store = FingerprintStore::with_path(path.clone(), "test");
        (dir, path, store)
    }

    fn ok_store() -> (tempfile::TempDir, PathBuf, FingerprintStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        let store = FingerprintStore::with_path(path.clone(), "test");
        (dir, path, store)
    }

    fn set_readonly(path: &std::path::Path, readonly: bool) {
        let mut perm = std::fs::metadata(path).unwrap().permissions();
        perm.set_readonly(readonly);
        std::fs::set_permissions(path, perm).unwrap();
    }

    #[test]
    fn failed_insert_leaves_no_trust_in_memory() {
        let (_d, _p, store) = failing_store();
        assert!(store.insert("h", 22, "SHA256:a").is_err());
        assert_eq!(store.get("h", 22), None);
    }

    #[test]
    fn failed_insert_keeps_the_previous_record() {
        let (_d, path, store) = ok_store();
        store.insert("h", 22, "SHA256:old").unwrap();
        set_readonly(&path, true);
        let result = store.insert("h", 22, "SHA256:new");
        set_readonly(&path, false);
        assert!(result.is_err());
        assert_eq!(store.get("h", 22).as_deref(), Some("SHA256:old"));
        // ファイルも旧値のまま。
        let reloaded = FingerprintStore::with_path(path, "test");
        assert_eq!(reloaded.get("h", 22).as_deref(), Some("SHA256:old"));
    }

    #[test]
    fn session_only_trust_is_not_written_and_not_reloaded() {
        let (_d, path, store) = ok_store();
        store.trust_for_session("h", 22, "SHA256:s");
        assert_eq!(store.get("h", 22).as_deref(), Some("SHA256:s"));
        assert!(!path.exists());
        let reloaded = FingerprintStore::with_path(path, "test");
        assert_eq!(reloaded.get("h", 22), None);
    }

    #[test]
    fn later_successful_insert_does_not_persist_session_only_entries() {
        let (_d, path, store) = ok_store();
        store.trust_for_session("a", 22, "SHA256:a");
        store.insert("b", 22, "SHA256:b").unwrap();
        let reloaded = FingerprintStore::with_path(path, "test");
        assert_eq!(reloaded.get("a", 22), None);
        assert_eq!(reloaded.get("b", 22).as_deref(), Some("SHA256:b"));
        // 元のストアではセッション限りの a がまだ効く。
        assert_eq!(store.get("a", 22).as_deref(), Some("SHA256:a"));
    }

    #[test]
    fn successful_insert_replaces_session_only_entry() {
        let (_d, path, store) = ok_store();
        store.trust_for_session("h", 22, "SHA256:x");
        store.insert("h", 22, "SHA256:y").unwrap();
        assert_eq!(store.get("h", 22).as_deref(), Some("SHA256:y"));
        let reloaded = FingerprintStore::with_path(path, "test");
        assert_eq!(reloaded.get("h", 22).as_deref(), Some("SHA256:y"));
    }

    #[test]
    fn failed_remove_keeps_memory_in_step_with_file() {
        let (_d, path, store) = ok_store();
        store.insert("h", 22, "SHA256:a").unwrap();
        set_readonly(&path, true);
        let result = store.remove("h", 22);
        set_readonly(&path, false);
        assert!(result.is_err());
        assert_eq!(store.get("h", 22).as_deref(), Some("SHA256:a"));
        let reloaded = FingerprintStore::with_path(path, "test");
        assert_eq!(reloaded.get("h", 22).as_deref(), Some("SHA256:a"));
    }

    #[test]
    fn remove_clears_session_only_entry_without_writing() {
        let (_d, path, store) = ok_store();
        store.trust_for_session("h", 22, "SHA256:s");
        store.remove("h", 22).unwrap();
        assert_eq!(store.get("h", 22), None);
        assert!(!path.exists());
    }
}
