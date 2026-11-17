//! Where the app's data files (`config.toml` / `tags.toml` / `tab_sets.toml` /
//! `folder_sizes.toml` / `operation_log.jsonl`) are kept (#1317).
//!
//! NextFiler assumes portable use and puts its settings **next to the executable** (not in
//! `%APPDATA%`). If the derivation were written separately for each file, the place where `main`
//! reads `config.toml` and the place where another module reads `tags.toml` could drift apart —
//! everything that points at the same "app data location" is derived from this one place.
//!
//! In an environment where the executable's path cannot be obtained, it falls back to the current
//! directory. This is the same behavior that `ConfigRepository` has always had, and is a last
//! resort so as not to prevent startup.

use std::path::PathBuf;

/// The directory where the app's data files are kept (where the executable is).
pub fn data_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The path of the settings file (`config.toml`).
pub fn config_file() -> PathBuf {
    data_dir().join("config.toml")
}

/// The path of the tag file (`tags.toml`, #1317).
pub fn tags_file() -> PathBuf {
    data_dir().join("tags.toml")
}

/// The path of the tab set file (`tab_sets.toml`, #1396).
pub fn tab_sets_file() -> PathBuf {
    data_dir().join("tab_sets.toml")
}

/// The path of the folder size cache file (`folder_sizes.toml`, #1415).
pub fn folder_sizes_file() -> PathBuf {
    data_dir().join("folder_sizes.toml")
}

/// The path of the persistent operation log (`operation_log.jsonl`, #1449).
pub fn operation_log_file() -> PathBuf {
    data_dir().join("operation_log.jsonl")
}

/// The path of the set-aside folder (`virtual-trash`) of the Virtual Trash (#1434).
pub fn virtual_trash_dir() -> PathBuf {
    data_dir().join("virtual-trash")
}

/// The disk copy of the kind icons of Google-native files taken from Drive (`cache\gdrive-icons`,
/// #3067). Created only on a machine without Google Drive for desktop; deleting it only makes the
/// next run fetch the icons again.
pub fn gdrive_icon_cache_dir() -> PathBuf {
    data_dir().join("cache").join("gdrive-icons")
}

/// The folder of the log file (`logs`).
///
/// **Not relative to the current directory** (#1398): Explorer starts a verb on a drive with
/// `System32` as the current directory, where `logs` cannot be created, and a relative path there
/// stopped the app before it opened a window.
pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The settings, tags, tab sets and folder size cache go in the **same directory**. If they
    /// were derived separately, then when only one fell back to a relative path they would read
    /// and write distant places.
    #[test]
    fn config_and_tags_live_side_by_side() {
        assert_eq!(config_file().parent(), tags_file().parent());
        assert_eq!(config_file().parent(), tab_sets_file().parent());
        assert_eq!(config_file().parent(), folder_sizes_file().parent());
        assert_eq!(config_file().parent(), operation_log_file().parent());
        assert_eq!(config_file().parent(), Some(data_dir().as_path()));
    }

    /// The log folder is next to the executable, whatever the current directory is (#1398). A
    /// relative `logs` resolved against `System32` when Explorer started a drive's verb, and the
    /// app exited with "access denied" before showing a window.
    #[test]
    fn log_dir_is_next_to_the_executable_not_the_current_directory() {
        assert!(log_dir().is_absolute(), "{}", log_dir().display());
        assert_eq!(log_dir().parent(), Some(data_dir().as_path()));
        assert_eq!(log_dir().file_name().unwrap(), "logs");
    }

    #[test]
    fn file_names_are_what_the_docs_say() {
        assert_eq!(config_file().file_name().unwrap(), "config.toml");
        assert_eq!(tags_file().file_name().unwrap(), "tags.toml");
        assert_eq!(tab_sets_file().file_name().unwrap(), "tab_sets.toml");
        assert_eq!(
            folder_sizes_file().file_name().unwrap(),
            "folder_sizes.toml"
        );
        assert_eq!(virtual_trash_dir().file_name().unwrap(), "virtual-trash");
        assert_eq!(virtual_trash_dir().parent(), Some(data_dir().as_path()));
    }
}
