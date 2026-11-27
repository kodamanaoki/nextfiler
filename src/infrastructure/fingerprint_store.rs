//! The shared part of the TOFU stores that keep a fingerprint per `host:port` (#2876).
//!
//! The SFTP known_hosts ([`crate::infrastructure::sftp_filesystem::host_key`]) and the FTPS / WebDAV
//! trusted certificates ([`crate::infrastructure::cert_tofu`]) use the same key format, loading and
//! persistence, so they share this store.
//!
//! - **Saved (`saved`)**: the records in the file. A record reaches memory only **after** the file
//!   write succeeded, so a failed write never leaves a host trusted in memory that is gone after a
//!   restart.
//! - **This session only (`session_only`)**: a separate slot for a trust that could not (or should
//!   not) be saved. It is never written to the file and ends with the process. Lookups
//!   ([`FingerprintStore::get`]) check it first.

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::json_file::{
    StoreLoadProblem, load_json_for_cache, write_json_atomically,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Debug, Default)]
struct State {
    /// The records in the file (`host:port` → `SHA256:...`).
    saved: BTreeMap<String, String>,
    /// Records trusted for this session only. Never written to the file.
    session_only: BTreeMap<String, String>,
}

/// Builds the store key (`host:port`) from `host` and `port`.
fn endpoint_key(host: &str, port: u16) -> String {
    format!("{}:{}", host, port)
}

/// A persistent fingerprint store (guarded by a [`Mutex`] because it is shared across threads).
#[derive(Debug)]
pub struct FingerprintStore {
    file_path: PathBuf,
    state: Mutex<State>,
    /// A problem found while loading (a corrupt original set aside / writes refused). `None` if there was none.
    load_problem: Option<StoreLoadProblem>,
}

impl FingerprintStore {
    /// Builds a store on the given file and loads what is already there.
    /// `label` is the name used in the load log.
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

    /// The file path (for the wrappers' tests that check the default path).
    #[cfg(test)]
    pub(crate) fn file_path(&self) -> &std::path::Path {
        &self.file_path
    }

    /// Whether loading ran into a problem.
    pub fn load_problem(&self) -> Option<StoreLoadProblem> {
        self.load_problem.clone()
    }

    /// Returns the recorded fingerprint, checking the session-only trust first.
    pub fn get(&self, host: &str, port: u16) -> Option<String> {
        let key = endpoint_key(host, port);
        let state = self.state.lock().unwrap();
        state
            .session_only
            .get(&key)
            .or_else(|| state.saved.get(&key))
            .cloned()
    }

    /// Records the fingerprint and writes the file, replacing an existing entry.
    ///
    /// Memory is updated only after the write succeeded. On failure nothing in memory (saved or
    /// session-only) changes and `Err` is returned. On success the session-only record for the
    /// same key is dropped.
    pub fn insert(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        self.refuse_if_not_writable()?;
        let key = endpoint_key(host, port);
        // Write while holding the lock so that concurrent writes cannot land out of order.
        let mut state = self.state.lock().unwrap();
        let mut next = state.saved.clone();
        next.insert(key.clone(), fingerprint.to_string());
        write_json_atomically(&self.file_path, &next)?;
        state.saved = next;
        state.session_only.remove(&key);
        Ok(())
    }

    /// Trusts for this session only. Does not touch the file and cannot fail.
    pub fn trust_for_session(&self, host: &str, port: u16, fingerprint: &str) {
        self.state
            .lock()
            .unwrap()
            .session_only
            .insert(endpoint_key(host, port), fingerprint.to_string());
    }

    /// Whether a session-only trust exists for the server (it is the one `get` returns, and it is
    /// not in the file). A successful `insert` or `remove` clears it.
    pub fn is_session_only(&self, host: &str, port: u16) -> bool {
        self.state
            .lock()
            .unwrap()
            .session_only
            .contains_key(&endpoint_key(host, port))
    }

    /// Removes the record. Does nothing if there is none.
    ///
    /// A session-only record needs no file, so it is always dropped. A saved record is refused
    /// before memory changes when the store is not writable, and leaves memory only after the
    /// write succeeded.
    pub fn remove(&self, host: &str, port: u16) -> Result<(), AppError> {
        let key = endpoint_key(host, port);
        // One lock for the whole removal, so a concurrent `trust_for_session` cannot slip in
        // between dropping the session-only record and updating the saved one.
        let mut state = self.state.lock().unwrap();
        state.session_only.remove(&key);
        // Refuse before touching the saved records when NotWritable (otherwise a second removal
        // would pass silently).
        self.refuse_if_not_writable()?;
        if !state.saved.contains_key(&key) {
            return Ok(());
        }
        let mut next = state.saved.clone();
        next.remove(&key);
        write_json_atomically(&self.file_path, &next)?;
        state.saved = next;
        Ok(())
    }

    /// An original that could not be read or preserved is not overwritten in this session.
    fn refuse_if_not_writable(&self) -> Result<(), AppError> {
        if matches!(self.load_problem, Some(StoreLoadProblem::NotWritable)) {
            return Err(AppError::Io(
                ErrorDetail::key_with(
                    "error-detail-refuse-overwrite",
                    vec![("path", self.file_path.display().to_string())],
                )
                .into_io(std::io::ErrorKind::Other),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Puts a regular file where the parent directory should be, so every write fails.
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
        // The write itself must fail, not the NotWritable refusal.
        assert_eq!(store.load_problem(), None);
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
        // The file keeps the old value too.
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
        // In the original store the session-only `a` still applies.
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
    fn is_session_only_follows_the_session_only_slot() {
        let (_d, _path, store) = ok_store();
        assert!(!store.is_session_only("h", 22), "no record");
        store.trust_for_session("h", 22, "SHA256:s");
        assert!(store.is_session_only("h", 22));
        assert!(!store.is_session_only("h", 23), "another port");
        store.insert("h", 22, "SHA256:y").unwrap();
        assert!(
            !store.is_session_only("h", 22),
            "saved by a successful insert"
        );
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
