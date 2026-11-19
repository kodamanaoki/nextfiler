//! Wire protocol of the single-instance IPC.
//!
//! The commands that the second instance hands to the first instance are typed as [`IpcCommand`]
//! and serialized as JSON (`serde_json`). The first instance's own startup arguments are also
//! lowered to the same `IpcCommand` before being passed to the UI thread, so every entry point for
//! an external launch converges on this single type.
//!
//! It has three commands that correspond to Dolphin's `org.freedesktop.FileManager1`
//! (`ShowFolders` / `ShowItems` / `ShowItemProperties`), plus [`IpcCommand::Activate`], which
//! brings the existing window to the front when a second instance is started without arguments.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A request handed to the first instance from an external app, the command line, or a second
/// launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcCommand {
    /// Opens each folder in a new tab (equivalent to Dolphin's `ShowFolders`).
    ShowFolders(Vec<PathBuf>),
    /// Opens the parent folder and selects the target items (equivalent to Dolphin's `ShowItems`).
    ShowItems(Vec<PathBuf>),
    /// Opens the property sheet of each item (equivalent to Dolphin's `ShowItemProperties`).
    ShowItemProperties(Vec<PathBuf>),
    /// Brings the existing window to the front (when a second instance is started without
    /// arguments).
    Activate,
    /// Builds a new top-level window and opens each folder as a tab of it (#798).
    /// If empty, it opens according to the startup decision in the config (previous session /
    /// pinned folders / home). It is raised by the `--new-window` switch in argv. Even when files
    /// are mixed in, it does not "open the parent and select" (the switch branches before the
    /// directory check).
    NewWindow(Vec<PathBuf>),
}

impl IpcCommand {
    /// Serializes an `IpcCommand` into a JSON string.
    pub fn serialize(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Restores an `IpcCommand` from a JSON string.
    pub fn deserialize(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

/// A side-channel message that a second instance sends to the first instance **before** the
/// command (#3055).
///
/// The reachability cache is per process, so when the second instance has already spent the
/// `reachability_timeout_ms` budget deciding that a host is unreachable, the first instance would
/// spend the same budget again while handling the forwarded command. The hint hands over that
/// verdict so the first instance can seed its cache.
///
/// Compatibility: [`IpcCommand`]'s wire shape is unchanged and the hint travels on its own pipe
/// connection. An old receiver fails to parse it as an `IpcCommand` (logs a warning and drops it)
/// and then handles the following bare command normally; an old sender never sends a hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcHint {
    /// Hosts that the sender found unreachable while classifying its arguments.
    UnreachableHosts(Vec<String>),
}

impl IpcHint {
    /// Serializes an `IpcHint` into a JSON string.
    pub fn serialize(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Restores an `IpcHint` from a JSON string.
    pub fn deserialize(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An `IpcHint` round-trips through JSON, and the same JSON is rejected as an `IpcCommand`
    /// (which is why an old receiver drops it harmlessly, #3055).
    #[test]
    fn hint_round_trip_and_rejected_as_command() {
        let hint = IpcHint::UnreachableHosts(vec!["srv".to_string(), "192.0.2.1".to_string()]);
        let json = hint.serialize().expect("serialize");
        assert_eq!(IpcHint::deserialize(&json).expect("deserialize"), hint);
        assert!(IpcCommand::deserialize(&json).is_err());
    }

    /// Guarantees that every variant returns to an equal value through a JSON round trip.
    #[test]
    fn round_trip_all_variants() {
        let cases = vec![
            IpcCommand::ShowFolders(vec![
                PathBuf::from(r"C:\Users\foo\Downloads"),
                PathBuf::from(r"D:\work"),
            ]),
            IpcCommand::ShowItems(vec![PathBuf::from(r"C:\Users\foo\Downloads\bar.zip")]),
            IpcCommand::ShowItemProperties(vec![PathBuf::from(r"C:\a.txt")]),
            IpcCommand::Activate,
            IpcCommand::NewWindow(vec![PathBuf::from(r"C:\a")]),
            IpcCommand::NewWindow(vec![]),
        ];
        for cmd in cases {
            let json = cmd.serialize().expect("serialize");
            let back = IpcCommand::deserialize(&json).expect("deserialize");
            assert_eq!(cmd, back, "round trip mismatch for {cmd:?}");
        }
    }

    /// An empty path list also round-trips intact (the degenerate case of the arguments).
    #[test]
    fn round_trip_empty_paths() {
        let cmd = IpcCommand::ShowFolders(vec![]);
        let json = cmd.serialize().expect("serialize");
        assert_eq!(IpcCommand::deserialize(&json).expect("deserialize"), cmd);
    }

    /// A Windows path containing backslashes is preserved through JSON.
    #[test]
    fn preserves_windows_backslashes() {
        let p = PathBuf::from(r"C:\Program Files\App\data file.txt");
        let cmd = IpcCommand::ShowItems(vec![p.clone()]);
        let json = cmd.serialize().expect("serialize");
        match IpcCommand::deserialize(&json).expect("deserialize") {
            IpcCommand::ShowItems(paths) => assert_eq!(paths, vec![p]),
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// Invalid JSON becomes an Err (used by the receiving side to decide on a fallback).
    #[test]
    fn rejects_invalid_json() {
        assert!(IpcCommand::deserialize("not json at all").is_err());
    }
}
