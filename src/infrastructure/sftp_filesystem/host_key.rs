//! TOFU (Trust On First Use) verification of SFTP host keys and known_hosts persistence (#539).
//!
//! To prevent impersonation of an SSH connection (MITM), the fingerprint (SHA256) of the host
//! public key that the server presents is recorded the first time, and a match is required from
//! then on.
//!
//! - **Unknown (New)**: the first connection. The UI asks in the TOFU dialog whether to accept it,
//!   and if accepted, it is recorded with [`KnownHostsStore::insert`].
//! - **Match**: identical to the recorded one. It is fine to connect as is.
//! - **Mismatch**: a key different from the recorded one. Either a man-in-the-middle attack or a
//!   replaced server key. It is refused by default, and the UI allows an update only after an
//!   explicit warning.
//!
//! A fingerprint is not secret information, so known_hosts is stored as plain JSON (credentials
//! are DPAPI-encrypted separately; see [`crate::infrastructure::credential`]). This module does
//! not depend on russh types and handles **only the fingerprint as a string**, so it can be
//! unit-tested without a network or key generation.

use crate::domain::error::AppError;
use crate::infrastructure::fingerprint_store::FingerprintStore;
use crate::infrastructure::json_file::StoreLoadProblem;
use std::path::PathBuf;

/// The result of checking a presented key against the recorded host key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    /// An unknown host (the first connection). Subject to TOFU.
    New,
    /// Matches the recorded one.
    Match,
    /// **Does not match** the recorded one (suspected tampering or key replacement). `stored` is
    /// the recorded fingerprint.
    Mismatch { stored: String },
}

/// The server-presented key captured during host key verification, with its evaluation result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedHostKey {
    /// The SHA256 fingerprint of the public key the server presented (`SHA256:...` format).
    pub fingerprint: String,
    /// The result of checking it against the recorded one.
    pub status: HostKeyStatus,
}

/// The known_hosts store that persists host key fingerprints keyed by `host:port`.
///
/// It is shared across threads, so its inside is protected by a [`std::sync::Mutex`]. It is shared
/// as an [`std::sync::Arc`] within one process and used by the connection handler (verification)
/// and the UI (the update when a TOFU prompt is accepted).
///
/// The contents are a [`FingerprintStore`] (the store common to SFTP and certificate TOFU).
pub struct KnownHostsStore {
    inner: FingerprintStore,
}

impl KnownHostsStore {
    /// Builds a store that uses the default location `<data_dir>/nextfiler/known_hosts.json` and
    /// loads the existing contents.
    pub fn new() -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push("known_hosts.json");
        Self::with_path(path)
    }

    /// Builds a store with an explicit file location and loads the existing contents.
    pub fn with_path(file_path: PathBuf) -> Self {
        Self {
            inner: FingerprintStore::with_path(file_path, "known_hosts"),
        }
    }

    /// Whether there was a problem at load time. The connection flow uses it to tell the user in
    /// the TOFU dialog.
    pub fn load_problem(&self) -> Option<StoreLoadProblem> {
        self.inner.load_problem()
    }

    /// Returns the recorded fingerprint (`None` if none is recorded). It includes the
    /// session-only trust added with [`Self::trust_for_session`].
    pub fn get(&self, host: &str, port: u16) -> Option<String> {
        self.inner.get(host, port)
    }

    /// Checks the presented fingerprint against the recorded one (no side effects).
    pub fn evaluate(&self, host: &str, port: u16, presented: &str) -> HostKeyStatus {
        match self.get(host, port) {
            None => HostKeyStatus::New,
            Some(stored) if stored == presented => HostKeyStatus::Match,
            Some(stored) => HostKeyStatus::Mismatch { stored },
        }
    }

    /// Records the fingerprint and persists it (called when a TOFU acceptance or a key update is
    /// confirmed). An existing entry is overwritten.
    ///
    /// The memory is updated only after the write to the file succeeds. On failure (`Err`) the
    /// memory is not changed at all, so nothing counts as recorded. To keep the current connection
    /// going when it cannot be saved, use [`Self::trust_for_session`].
    pub fn insert(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), AppError> {
        self.inner.insert(host, port, fingerprint)
    }

    /// Trusts it for this session only (nothing is written to the file; it disappears on restart).
    pub fn trust_for_session(&self, host: &str, port: u16, fingerprint: &str) {
        self.inner.trust_for_session(host, port, fingerprint);
    }

    /// Deletes the host's record and persists that (called when a connection profile is deleted).
    /// Does nothing if it does not exist. Session-only trust is always dropped. A saved record is
    /// dropped only after the update of the file succeeds.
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
        // Even on the same host, a different port is a different service. The key is not shared.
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
        // The record remains even when reloaded by another instance.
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
        // An explicit key update (when the UI accepted it after a warning).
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
        // Deleting a nonexistent host does nothing (it is not an error).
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
        // The records could not be read, so b is treated as unknown.
        assert_eq!(store.evaluate("b", 22, "SHA256:bbb"), HostKeyStatus::New);

        store.insert("c", 22, "SHA256:ccc").unwrap();
        // The original that was set aside remains as the broken JSON containing a and b.
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
    }

    #[test]
    fn unpreservable_corrupt_file_refuses_insert_and_keeps_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        // Block every set-aside destination name with a directory, so that the set-aside fails.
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

        // The main file has been replaced by valid JSON, but while the set-aside copy remains it
        // keeps being reported as a problem.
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
        // A refused insert does not remain in memory either (#2876).
        assert!(store.insert("c", 22, "SHA256:ccc").is_err());
        assert!(store.get("c", 22).is_none());
        // Session-only trust gets in, and even though remove cannot write the file and returns
        // Err, that part is dropped.
        store.trust_for_session("c", 22, "SHA256:ccc");
        assert!(store.get("c", 22).is_some());
        assert!(store.remove("c", 22).is_err());
        assert!(store.get("c", 22).is_none());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not valid json");
    }
}
