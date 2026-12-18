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
//!
//! # Two folders
//!
//! NextFiler keeps its data in **two** places, and this module is the single source of both:
//!
//! - [`data_dir`] — next to the executable. Settings, tags, logs and caches. Every build output
//!   folder has its own copy.
//! - [`user_data_dir`] — per Windows user, shared by every build (`%APPDATA%\nextfiler`): cloud
//!   sign-ins, saved connections and their passwords, trusted host keys and certificates. Kept out
//!   of the portable folder so that copying or exporting it does not carry secrets.
//!
//! The second one can be replaced for a launch with the environment variable
//! [`USER_DATA_DIR_ENV`] (#3418), so that a test or verification launch neither reads nor rotates
//! the user's real sign-ins. It is read by release builds too, and an overridden launch carries a
//! mark in its title and an identifier of the folder in its single-instance pipe and storage
//! locks, so two launches on different folders run side by side.
//! `tests/user_data_dir_scan_test.rs` pins that nothing else reads `dirs::data_dir`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The environment variable that replaces [`user_data_dir`] for a launch (#3418). Not a
/// `config.toml` key: an imported settings file must not be able to move where secrets are kept.
pub const USER_DATA_DIR_ENV: &str = "NEXTFILER_USER_DATA_DIR";

/// The folder name under `%APPDATA%`.
const USER_DATA_FOLDER_NAME: &str = "nextfiler";

/// The resolved per-user data folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDataDir {
    path: PathBuf,
    /// A short, stable identifier of the folder, only when it is not the default one.
    instance_id: Option<String>,
}

impl UserDataDir {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `Some` only for an overridden folder; the default launch keeps today's pipe and lock names.
    pub fn instance_id(&self) -> Option<&str> {
        self.instance_id.as_deref()
    }

    pub fn is_overridden(&self) -> bool {
        self.instance_id.is_some()
    }
}

/// Why an override was refused. None of these falls back to the default folder: that would put a
/// launch that was meant to be isolated on the user's real sign-ins.
#[derive(Debug)]
pub enum UserDataDirError {
    Empty,
    Relative(PathBuf),
    Create(PathBuf, std::io::Error),
}

impl std::fmt::Display for UserDataDirError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "{USER_DATA_DIR_ENV} is set but empty"),
            Self::Relative(p) => write!(
                f,
                "{USER_DATA_DIR_ENV} must be an absolute path: {}",
                p.display()
            ),
            Self::Create(p, e) => write!(
                f,
                "the folder of {USER_DATA_DIR_ENV} cannot be created: {}: {e}",
                p.display()
            ),
        }
    }
}

impl std::error::Error for UserDataDirError {}

/// Decides the per-user data folder from the override value and the base of the default
/// (`dirs::data_dir()`; `None` falls back to the current directory, as before #3418).
///
/// An override must be an absolute path; its folder is created when missing. An override that
/// names the default folder itself (compared after `canonicalize`, so case and `..` do not count)
/// is the default: it gets no identifier, so it shares the default's pipe and locks instead of
/// writing the same files under other lock names.
pub fn resolve_user_data_dir(
    override_value: Option<&OsStr>,
    default_base: Option<&Path>,
) -> Result<UserDataDir, UserDataDirError> {
    let default = default_base
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(USER_DATA_FOLDER_NAME);
    let default_dir = || UserDataDir {
        path: default.clone(),
        instance_id: None,
    };
    let Some(value) = override_value else {
        return Ok(default_dir());
    };
    if value.is_empty() {
        return Err(UserDataDirError::Empty);
    }
    let path = PathBuf::from(value);
    // `C:foo` and `\foo` are not absolute: they depend on the current drive or directory.
    if !path.is_absolute() {
        return Err(UserDataDirError::Relative(path));
    }
    let created = std::fs::create_dir_all(&path).and_then(|()| std::fs::canonicalize(&path));
    let canonical = created.map_err(|e| UserDataDirError::Create(path.clone(), e))?;
    if std::fs::canonicalize(&default).is_ok_and(|d| d == canonical) {
        return Ok(default_dir());
    }
    Ok(UserDataDir {
        instance_id: Some(folder_id(&canonical)),
        path,
    })
}

/// FNV-1a (64 bits) of the path's UTF-16, as 16 hex digits. Fixed by this code rather than by a
/// standard hasher, so every build and process derives the same pipe and lock names.
fn folder_id(canonical: &Path) -> String {
    use std::os::windows::ffi::OsStrExt;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for unit in canonical.as_os_str().encode_wide() {
        for byte in unit.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

static USER_DATA_DIR: OnceLock<UserDataDir> = OnceLock::new();

/// Resolves the per-user data folder from [`USER_DATA_DIR_ENV`] once. `main` calls it first thing
/// and stops on an error; later calls return the same folder.
pub fn init_user_data_dir() -> Result<&'static UserDataDir, UserDataDirError> {
    if let Some(dir) = USER_DATA_DIR.get() {
        return Ok(dir);
    }
    let resolved = resolve_user_data_dir(
        std::env::var_os(USER_DATA_DIR_ENV).as_deref(),
        dirs::data_dir().as_deref(),
    )?;
    Ok(USER_DATA_DIR.get_or_init(|| resolved))
}

/// The resolved per-user data folder. Outside `main` (tests) it is resolved on first use; an
/// invalid override panics rather than falling back to the user's folder.
pub fn user_data() -> &'static UserDataDir {
    init_user_data_dir().unwrap_or_else(|e| panic!("{e}"))
}

/// The per-user data folder (`%APPDATA%\nextfiler` unless overridden, #3418).
pub fn user_data_dir() -> PathBuf {
    user_data().path().to_path_buf()
}

/// The identifier of an overridden per-user data folder (see [`UserDataDir::instance_id`]).
pub fn user_data_instance_id() -> Option<&'static str> {
    user_data().instance_id()
}

/// The identifier of the executable's folder ([`data_dir`], canonicalized when possible), in the
/// same form as [`UserDataDir::instance_id`]. Two primary instances of one folder would save the
/// same `config.toml` and tags over each other, so the single-instance arrangement holds one lock
/// per folder (#3418).
pub fn exe_folder_id() -> String {
    let dir = data_dir();
    folder_id(&std::fs::canonicalize(&dir).unwrap_or(dir))
}

/// The directory where the app's data files are kept (where the executable is). Not to be
/// confused with [`user_data_dir`], the per-user folder of sign-ins and connections.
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

    /// Without the override the folder is `<APPDATA>\nextfiler`, with no identifier — the path
    /// and names every build used before #3418.
    #[test]
    fn user_data_dir_defaults_to_the_roaming_app_data_folder() {
        let base = Path::new(r"C:\Users\u\AppData\Roaming");
        let dir = resolve_user_data_dir(None, Some(base)).unwrap();
        assert_eq!(dir.path(), base.join("nextfiler"));
        assert_eq!(dir.instance_id(), None);
        assert!(!dir.is_overridden());

        let fallback = resolve_user_data_dir(None, None).unwrap();
        assert_eq!(fallback.path(), Path::new(".").join("nextfiler"));
    }

    /// An absolute override is used as given, created when missing, and gets an identifier.
    #[test]
    fn user_data_dir_override_is_used_as_given_and_created() {
        let temp = tempfile::tempdir().unwrap();
        let wanted = temp.path().join("a").join("b");
        let dir = resolve_user_data_dir(Some(wanted.as_os_str()), Some(temp.path())).unwrap();
        assert_eq!(dir.path(), wanted);
        assert!(wanted.is_dir());
        assert!(dir.is_overridden());
        assert_eq!(dir.instance_id().unwrap().len(), 16);
    }

    /// A relative or empty value is refused and does **not** fall back to the default folder.
    #[test]
    fn user_data_dir_rejects_relative_and_empty_values() {
        let base = Path::new(r"C:\Users\u\AppData\Roaming");
        for relative in ["rel\\x", r"C:rel", r"\rooted-without-drive", "   "] {
            let got = resolve_user_data_dir(Some(OsStr::new(relative)), Some(base));
            assert!(
                matches!(got, Err(UserDataDirError::Relative(_))),
                "{relative:?}: {got:?}"
            );
        }
        let got = resolve_user_data_dir(Some(OsStr::new("")), Some(base));
        assert!(matches!(got, Err(UserDataDirError::Empty)), "{got:?}");
    }

    /// A folder that cannot be created (under a file) is refused.
    #[test]
    fn user_data_dir_rejects_a_folder_that_cannot_be_created() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file.txt");
        std::fs::write(&file, b"x").unwrap();
        let under_file = file.join("sub");
        let got = resolve_user_data_dir(Some(under_file.as_os_str()), Some(temp.path()));
        assert!(matches!(got, Err(UserDataDirError::Create(..))), "{got:?}");
    }

    /// An override that names the default folder (in another case, or through `..`) is the
    /// default: with an identifier, it would write the same files under other lock names than a
    /// default launch running beside it.
    #[test]
    fn user_data_dir_override_equal_to_the_default_is_the_default() {
        let temp = tempfile::tempdir().unwrap();
        let default = temp.path().join("nextfiler");
        std::fs::create_dir(&default).unwrap();
        let spellings = [
            temp.path().join("NEXTFILER"),
            temp.path().join("x").join("..").join("nextfiler"),
        ];
        std::fs::create_dir(temp.path().join("x")).unwrap();
        for spelling in spellings {
            let dir = resolve_user_data_dir(Some(spelling.as_os_str()), Some(temp.path())).unwrap();
            assert_eq!(dir.path(), default, "{}", spelling.display());
            assert!(!dir.is_overridden(), "{}", spelling.display());
        }
    }

    /// The default folder does not exist yet (before the first launch): an override that names it
    /// in another case is still the default. The comparison runs after the override's folder is
    /// created, so the default resolves to that same folder.
    #[test]
    fn user_data_dir_override_naming_a_missing_default_is_the_default() {
        let temp = tempfile::tempdir().unwrap();
        let spelling = temp.path().join("NextFiler");
        let dir = resolve_user_data_dir(Some(spelling.as_os_str()), Some(temp.path())).unwrap();
        assert_eq!(dir.path(), temp.path().join("nextfiler"));
        assert!(!dir.is_overridden());
    }

    /// The identifier is the same for the same folder in every process and build (a fixed hash,
    /// pinned here by value), and differs between folders.
    #[test]
    fn user_data_instance_id_is_stable_and_differs_per_folder() {
        assert_eq!(
            folder_id(Path::new(r"\\?\C:\tmp\a")),
            folder_id(Path::new(r"\\?\C:\tmp\a"))
        );
        assert_ne!(
            folder_id(Path::new(r"\\?\C:\tmp\a")),
            folder_id(Path::new(r"\\?\C:\tmp\b"))
        );
        // FNV-1a 64 of the empty input is its offset basis.
        assert_eq!(folder_id(Path::new("")), "cbf29ce484222325");

        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a");
        let first = resolve_user_data_dir(Some(a.as_os_str()), None).unwrap();
        let again = resolve_user_data_dir(Some(a.as_os_str()), None).unwrap();
        assert_eq!(first.instance_id(), again.instance_id());
    }
}
