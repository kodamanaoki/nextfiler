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

#[cfg(test)]
mod tests {
    use super::*;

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
