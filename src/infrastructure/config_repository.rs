use crate::domain::config::{AppConfig, CURRENT_CONFIG_VERSION, ConfigLoadFailure, ConfigStore};
use crate::infrastructure::config_migration::{migrate, read_version};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use tempfile;

pub struct ConfigRepository {
    file_path: PathBuf,
    /// The unreadable original could not be set aside (#1290). While true,
    /// [`ConfigStore::save`] refuses to write.
    ///
    /// If save were allowed even when setting aside failed, saving an `AppConfig` that had fallen
    /// back to defaults would **overwrite and erase the only remaining original**. Stopping the
    /// save only means the settings are not saved once; the settings that were written stay at
    /// hand.
    save_blocked: AtomicBool,
    /// This session's `.bak` has been settled (#1446). Once true, later [`ConfigStore::save`]
    /// calls do not touch `config.toml.bak`.
    ///
    /// **The one-generation backup is pinned to "the content before startup".** If it rotated at
    /// every save, then on a startup where the settings fell back to defaults — exactly when the
    /// accident happens — the second save of the same session (such as the window position at
    /// exit) would **overwrite the original that could have been rescued with defaults**. Saves
    /// run frequently, so only a few seconds would be left in which to rescue it.
    backup_taken: AtomicBool,
}

impl ConfigStore for ConfigRepository {
    /// Loads the settings file.
    ///
    /// # Error handling policy
    /// If reading the settings file or parsing the TOML fails, it continues with default values
    /// so as not to block the startup of the application. This is an intentional design, giving
    /// priority to keeping the application operable for the user even if the settings file is
    /// corrupted. The failure is recorded in a warn log.
    ///
    /// # migration
    /// The settings file is first read as a raw TOML value, the top-level `version` is checked,
    /// it is converted step by step to the current schema (`CURRENT_CONFIG_VERSION`) with
    /// `migrate`, and only then deserialized into `AppConfig`. An old file without a version
    /// field is regarded as v0.
    ///
    /// # Reporting failure
    /// Only the one time at startup, when the fact that it fell back to defaults needs to be
    /// known, uses [`ConfigRepository::load_reporting`] (#1290). Here the failure is discarded as
    /// before — re-reading also runs every time the selection moves, so it is not something to
    /// report each time.
    fn load(&self) -> AppConfig {
        self.load_reporting().0
    }

    /// Writes to the settings file.
    ///
    /// While the unreadable original has not been set aside (`save_blocked`), writing is
    /// refused. Writing in this state would make an `AppConfig` that fell back to defaults
    /// overwrite and erase the only remaining original (#1290).
    ///
    /// Before overwriting, the pre-startup content is kept in `config.toml.bak` for exactly one
    /// generation
    /// ([`back_up_before_overwrite`](ConfigRepository::back_up_before_overwrite), #1446).
    ///
    /// If the content to write matches the current file, **the write itself is not performed**.
    /// `fs::write` truncates the existing file first, so even a save that merely rewrites the
    /// same content breaks the original if it fails midway. Skipping the backup is acceptable
    /// because "the original remains on disk", and that premise holds only once the write is
    /// skipped.
    fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
        if self.save_blocked.load(Ordering::Relaxed) {
            return Err(format!(
                "refusing to overwrite {} with defaults: the unreadable original could not be preserved",
                self.file_path.display()
            )
            .into());
        }
        // On save, always write the current version.
        let mut config = config.clone();
        config.version = CURRENT_CONFIG_VERSION;
        let content = serialize_config(&config)?;
        if !self.back_up_before_overwrite(content.as_bytes()) {
            return Ok(());
        }
        fs::write(&self.file_path, content)?;
        Ok(())
    }
}

/// Serializes `AppConfig` to a TOML string.
///
/// `toml::to_string` writes a `Vec<RegisteredFolder>` as an array of tables
/// (`[[registered_folders]]`), one block per entry, so the settings file becomes verbose as the
/// number of entries grows. So only on save, `toml_edit` is used to shape `registered_folders`
/// into an array of inline tables and write them together. The format of the other sections
/// (such as `[window]`) is not changed.
///
/// The loading side handles both formats without distinction through serde deserialization, so
/// an existing settings file in the array-of-tables form can be read as it is.
fn serialize_config(config: &AppConfig) -> Result<String, Box<dyn std::error::Error>> {
    let base = toml::to_string(config)?;
    let mut doc: toml_edit::DocumentMut = base.parse()?;

    let inline = doc
        .get("registered_folders")
        .and_then(|item| item.as_array_of_tables())
        .map(|aot| {
            let mut arr = toml_edit::Array::new();
            for table in aot {
                let mut it = toml_edit::InlineTable::new();
                for (key, value) in table.iter() {
                    if let Ok(v) = value.clone().into_value() {
                        it.insert(key, v);
                    }
                }
                // Put a space before the closing brace to shape it as `{ ... }`.
                it.set_trailing(" ");
                arr.push(it);
            }
            // Break the line and indent per entry to shape it over multiple lines.
            for elem in arr.iter_mut() {
                elem.decor_mut().set_prefix("\n    ");
            }
            if !arr.is_empty() {
                arr.set_trailing_comma(true);
                arr.set_trailing("\n");
            }
            arr
        });

    if let Some(arr) = inline {
        doc["registered_folders"] = toml_edit::value(arr);
        // Put a space between the key name and `=` (`registered_folders = [`).
        if let Some(mut key) = doc.key_mut("registered_folders") {
            key.leaf_decor_mut().set_suffix(" ");
        }
    }

    Ok(doc.to_string())
}

impl ConfigRepository {
    /// Creates a repository for the given settings file path.
    ///
    /// It takes a path rather than `&str` so that **a non-UTF-8 path is not missed**. With a
    /// design that goes through `to_str()`, in an environment where the exe's path is not UTF-8
    /// the caller falls back to a relative name, and the file to read turns into a different
    /// file (the `config.toml` in the CWD).
    pub fn new(file_path: impl AsRef<Path>) -> Self {
        Self {
            file_path: file_path.as_ref().to_path_buf(),
            save_blocked: AtomicBool::new(false),
            backup_taken: AtomicBool::new(false),
        }
    }

    /// Builds `<original name><suffix>` in the same place as the settings file.
    ///
    /// It uses [`OsString::push`] rather than `set_extension` to append at the end without
    /// dropping the `.toml` of `config.toml` (it is `config.toml.bak`, not `config.bak`). It is
    /// handled as an `OsString` throughout so that a non-UTF-8 path does not break.
    fn sibling_with_suffix(&self, suffix: &str) -> PathBuf {
        let mut name = self.file_path.clone().into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    }

    /// Loads the settings and also returns whether **the whole settings fell back to defaults**
    /// (#1290).
    ///
    /// The procedure is identical to [`ConfigStore::load`]; the only difference is that the
    /// failure is handed to the caller (`load` delegates to this function). The details of the
    /// failure are left in a warn log here as before.
    ///
    /// The **only** non-failure is a missing file (the normal case on first launch).
    /// `Path::exists()` is not used for the check — it also collapses a metadata failure into
    /// `false`, so an existing file that merely cannot be read because of an ACL or a transient
    /// I/O error would turn into "does not exist" and be overwritten with defaults without any
    /// notification or set-aside. Only `ErrorKind::NotFound` is treated as missing.
    ///
    /// On failure it also settles the `.bak` generation (#1446) — the unreadable original is
    /// held by `.invalid`, so we want `.bak` to keep **the previous generation's readable
    /// content**. If the same corrupted content went into both, there would be no set-aside
    /// destination left that holds the healthy settings.
    pub fn load_reporting(&self) -> (AppConfig, Option<ConfigLoadFailure>) {
        let outcome = self.load_outcome();
        if outcome.1.is_some() {
            self.backup_taken.store(true, Ordering::Relaxed);
        }
        outcome
    }

    /// The body of [`load_reporting`](Self::load_reporting) (loading and migration).
    fn load_outcome(&self) -> (AppConfig, Option<ConfigLoadFailure>) {
        let content = match fs::read_to_string(&self.file_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // If the file does not exist, return the default values (the normal case on
                // first launch)
                return (AppConfig::default(), None);
            }
            Err(e) => {
                log::warn!(
                    "Failed to read config file, falling back to defaults: {:?}",
                    e
                );
                return (AppConfig::default(), Some(ConfigLoadFailure::Read));
            }
        };

        let mut value = match toml::from_str::<toml::Value>(&content) {
            Ok(value) => value,
            Err(e) => {
                log::warn!(
                    "Failed to parse config TOML, falling back to defaults: {:?}",
                    e
                );
                return (AppConfig::default(), Some(ConfigLoadFailure::Parse));
            }
        };

        let from = read_version(&value);
        migrate(&mut value, from);
        match value.try_into::<AppConfig>() {
            Ok(config) => (config, None),
            Err(e) => {
                log::warn!(
                    "Failed to deserialize migrated config, falling back to defaults: {:?}",
                    e
                );
                (AppConfig::default(), Some(ConfigLoadFailure::Deserialize))
            }
        }
    }

    /// Sets the unreadable settings file aside as `<original name>.invalid` and returns where it
    /// went (#1290).
    ///
    /// An `AppConfig` that fell back to defaults is **saved as is partway through this
    /// startup** — `main` calls `save` early, for example when initializing
    /// `zip_filename_encoding`, so by the time the user sees the notification the original is
    /// gone from the file too. A notification alone cannot recover the settings that were
    /// written, so this must be run **before the first `save`**.
    ///
    /// It is `copy` rather than `rename` so that the original stays in place even if setting it
    /// aside fails. If the set-aside destination already exists, it is overwritten — when the
    /// same kind of corruption repeats, the newer one is closer to the current state.
    ///
    /// **When it could not be set aside, later [`ConfigStore::save`] calls are stopped.**
    /// Leaving the original in place does not help if the very next save overwrites it, and the
    /// "keep it" contract would not hold (for example when the set-aside destination is
    /// read-only or a directory).
    ///
    /// The argument is the failure returned by [`load_reporting`](Self::load_reporting); for
    /// `None` (read fine, or the file is missing) nothing is done. If the decision were left to
    /// the caller, even a healthy settings file might be copied at every startup, so it is taken
    /// here.
    pub fn preserve_if_unreadable(&self, failure: Option<ConfigLoadFailure>) -> Option<PathBuf> {
        failure?;
        let backup = self.preserve_unreadable();
        if backup.is_none() {
            // If saving were allowed, an AppConfig that fell back to defaults would erase the
            // only remaining original.
            self.save_blocked.store(true, Ordering::Relaxed);
            log::error!(
                "Config saving is disabled for this session to keep the unreadable {} intact",
                self.file_path.display()
            );
        }
        backup
    }

    /// Before overwriting, keeps the settings file currently in place as `<original name>.bak`
    /// for exactly one generation (#1446).
    ///
    /// # Division of roles with `.invalid` (#1290)
    ///
    /// `.invalid` sets aside, once at startup, an original that **could not be read**. What
    /// `.bak` protects is the opposite: routes where **load succeeds but content is lost** —
    /// hand-written comments and keys that `AppConfig` does not know are replaced at every save
    /// by output derived from the struct and vanish, and an entry of `registered_folders` that
    /// lacks `path` is silently dropped and the loss becomes final. Content edited by hand while
    /// the app is running is also overwritten by the save at exit.
    ///
    /// # One generation per startup
    ///
    /// It is settled at the first save and not touched by later saves (`backup_taken`). Saves
    /// run frequently, so if it rotated at every save, an original that could have been rescued
    /// would soon be flushed out.
    ///
    /// If the content to write is the same as the current file, the generation is not consumed
    /// — so that a no-change save does not degrade `.bak` into a duplicate of `config.toml`.
    /// Both the comparison and the preservation are done on bytes (using strings would miss a
    /// hand-written non-UTF-8 file). **In that case the return value `false` stops the write of
    /// [`ConfigStore::save`] itself** — `fs::write` truncates the existing file first, so even
    /// rewriting the same content breaks the original if it fails midway. The premise "the
    /// original remains on disk" holds only once the write is skipped.
    ///
    /// When the file does not exist there is no original to keep, so the generation is settled
    /// as it is (first launch). `Path::exists()` is not used for the missing check, for the same
    /// reason as [`load_outcome`](Self::load_outcome); only `ErrorKind::NotFound` is treated as
    /// missing.
    ///
    /// # Do not stop save on failure
    ///
    /// A failure to set `.invalid` aside raises `save_blocked` because that is **the only
    /// remaining original**; the situation here is different. The content about to be
    /// overwritten was healthily readable, and if saving were stopped because a backup cannot be
    /// made, the settings could never be saved again merely because `.bak` is read-only. It is
    /// left in a warn log and the save continues.
    ///
    /// However, **even if the backup is missed, later saves do not retry**. Since that save
    /// overwrites the original, the only thing that could next be written to `.bak` is the
    /// content the app itself wrote, which could crush the previous session's healthy `.bak`
    /// with defaults (the very accident to be prevented). The generation is settled at the first
    /// save regardless of the result.
    ///
    /// **Being one generation, if the app is restarted without noticing the accident, `.bak` is
    /// lost too** (the first save of the new session rotates it). Multi-generation management is
    /// not done by policy (#1446).
    ///
    /// The return value is "whether [`ConfigStore::save`] should write the original". It returns
    /// `false` only when the content matches.
    fn back_up_before_overwrite(&self, next_content: &[u8]) -> bool {
        if self.backup_taken.load(Ordering::Relaxed) {
            return true;
        }
        let current = match fs::read(&self.file_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // First launch. From here on, what is written in this session is the content the
                // app itself wrote, so there is no point in keeping it as a generation.
                self.backup_taken.store(true, Ordering::Relaxed);
                return true;
            }
            Err(e) => {
                // The backup was missed but the save continues. Give up from here on (see
                // below).
                self.backup_taken.store(true, Ordering::Relaxed);
                log::warn!(
                    "Failed to read {} for backup; saving without one: {:?}",
                    self.file_path.display(),
                    e
                );
                return true;
            }
        };
        if current == next_content {
            // A save whose content does not change. The write is skipped altogether, so the
            // original stays as it is and the generation can be kept for the next real change.
            return false;
        }
        self.write_backup(&current);
        // Settle the generation here regardless of the result. Since this save overwrites the
        // original, the only thing that could be written to `.bak` at the next save is **the
        // content the app itself wrote**. Retrying with that could overwrite the previous
        // session's healthy `.bak` with defaults — the very accident to be prevented.
        self.backup_taken.store(true, Ordering::Relaxed);
        true
    }

    /// Writes `current` to `<original name>.bak`. Even on failure, **the existing `.bak` is left
    /// as it is**.
    ///
    /// Writing directly to the set-aside destination with `fs::write` truncates the existing file
    /// first and then writes, so on insufficient space or an I/O error midway it **breaks the
    /// previous session's healthy `.bak` and then fails**. A failure of this function does not
    /// stop the save, so `config.toml` is overwritten as well, and neither generation can be
    /// recovered. So it writes to a temporary file in full and then replaces with `rename`, and
    /// if it fails midway only the temporary file is discarded.
    fn write_backup(&self, current: &[u8]) {
        let backup = self.sibling_with_suffix(".bak");
        let staging = self.sibling_with_suffix(".bak.tmp");
        match fs::write(&staging, current).and_then(|()| fs::rename(&staging, &backup)) {
            Ok(()) => log::info!("Backed up the previous config to {}", backup.display()),
            Err(e) => {
                // The save is not stopped (see the doc comment of `back_up_before_overwrite`).
                log::warn!("Failed to back up config to {}: {:?}", backup.display(), e);
                // Do not leave the half-written temporary file (no real harm if it cannot be
                // removed, so the result is not examined).
                let _ = fs::remove_file(&staging);
            }
        }
    }

    fn preserve_unreadable(&self) -> Option<PathBuf> {
        let backup = self.sibling_with_suffix(".invalid");
        match fs::copy(&self.file_path, &backup) {
            Ok(_) => {
                log::warn!(
                    "Preserved unreadable config as {} before it gets overwritten by defaults",
                    backup.display()
                );
                Some(backup)
            }
            Err(e) => {
                log::warn!(
                    "Failed to preserve unreadable config to {}: {:?}",
                    backup.display(),
                    e
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::temp_files::TempConfig;

    /// A helper that creates a temporary settings file for tests and a ConfigRepository.
    ///
    /// What it returns is a [`TempConfig`] that owns the settings file **together with its
    /// temporary directory**, so at the end of the scope even the `<path>.bak` that `save`
    /// created is removed too (#1708). The former `NamedTempFile` removed only its own single
    /// file, so its siblings kept lingering directly under `%TEMP%`.
    fn setup_temp_config() -> (TempConfig, ConfigRepository) {
        let temp_file = TempConfig::new();
        let repo = temp_file.repository();
        (temp_file, repo)
    }

    #[test]
    fn test_save_and_load() {
        let (_temp_file, repo) = setup_temp_config();

        // setup_temp_config creates an empty file, so it exists but is empty.
        // An empty file fails TOML parsing → default values are returned
        let default_config = repo.load();
        assert_eq!(default_config.window.width, 1024); // Default

        let mut new_config = default_config.clone();
        new_config.window.width = 1280;
        new_config.window.splitter_pos = Some(0.7);

        repo.save(&new_config).expect("failed to save the settings");

        let loaded_config = repo.load();
        assert_eq!(loaded_config.window.width, 1280);
        assert_eq!(loaded_config.window.splitter_pos, Some(0.7));
    }

    /// A config written before #3059 carries `[history] history` / `current_index` (the back /
    /// forward stack of the active tab, written at exit and never read back). Loading must skip
    /// them without falling back to the defaults, and the next save must not write them again.
    ///
    /// Failure condition: the fields come back to `HistoryConfig` (the save writes them again),
    /// or `deny_unknown_fields` is added (the whole file falls back to the defaults and the
    /// input history is lost).
    #[test]
    fn legacy_navigation_history_keys_are_ignored() {
        let (temp_file, repo) = setup_temp_config();
        fs::write(
            temp_file.path(),
            "\
[window]
width = 1280

[history]
current_index = 2
history = [\"file:///C:/a\", \"file:///C:/b\", \"file:///C:/c\"]
input_history = [\"file:///C:/typed\"]
",
        )
        .expect("failed to write the test TOML");

        let config = repo.load();
        assert_eq!(config.window.width, 1280, "fell back to the defaults");
        let history = config.history.as_ref().expect("history should be present");
        assert_eq!(history.input_history, vec!["file:///C:/typed"]);

        repo.save(&config).expect("failed to save the settings");
        let saved = fs::read_to_string(temp_file.path()).expect("cannot read the saved config");
        assert!(
            !saved.contains("current_index"),
            "the unread key was written again:\n{saved}"
        );
        assert!(
            !saved
                .lines()
                .any(|line| line.trim_start().starts_with("history =")),
            "the unread key was written again:\n{saved}"
        );
        assert!(saved.contains("input_history"), "{saved}");
    }

    #[test]
    fn test_load_nonexistent_file_returns_default() {
        let temp_dir = tempfile::tempdir().expect("failed to create the test temp directory");
        let file_path = temp_dir.path().join("nonexistent_config.toml");
        let repo = ConfigRepository::new(
            file_path
                .to_str()
                .expect("failed to convert the temp file path to a string"),
        );

        // If the file does not exist, continue with the default values (the normal case on
        // first launch)
        let config = repo.load();
        assert_eq!(config.window.width, 1024);
    }

    #[test]
    fn test_load_invalid_toml_returns_default() {
        let (_temp_file, repo) = setup_temp_config();
        fs::write(_temp_file.path(), "invalid_toml_content = [")
            .expect("failed to write the test TOML");

        // When TOML parsing fails, continue with the default values (a warn log is recorded)
        let config = repo.load();
        assert_eq!(config.window.width, 1024);
    }

    /// A migration regression test that guarantees a fixed settings file from before the
    /// version field was introduced (v0) can still be loaded by the new code with its setting
    /// values preserved.
    ///
    /// Do not change this sample string in the future. Its role is to detect the regression
    /// where old files become unreadable when the schema is changed destructively.
    #[test]
    fn test_load_v0_config_without_version_field() {
        let (_temp_file, repo) = setup_temp_config();
        // A settings file in the v0 format, which has no version field.
        let v0_toml = "\
language = \"ja\"

[window]
x = 200
y = 150
width = 1440
height = 900
is_maximized = true
is_dual_pane = true
show_tree_view = false
splitter_pos = 0.6

[theme]
mode = \"dark\"
font_size = 14
";
        fs::write(_temp_file.path(), v0_toml).expect("failed to write the test TOML");

        let config = repo.load();
        // The setting values of the old file have not been lost.
        assert_eq!(config.window.width, 1440);
        assert_eq!(config.window.height, 900);
        assert!(config.window.is_maximized);
        assert!(config.window.is_dual_pane);
        assert!(!config.window.show_tree_view);
        assert_eq!(config.window.splitter_pos, Some(0.6));
        // #1505: Fields added later are filled with the default (shown). If they fell to
        // `bool::default()` = false, the bars would silently vanish for a user who merely
        // updated.
        assert!(config.window.show_toolbar);
        assert!(config.window.show_status_bar);
        assert_eq!(config.language, Some("ja".to_string()));
        let theme = config.theme.expect("theme should be present");
        assert_eq!(theme.mode, "dark");
        assert_eq!(theme.font_size, Some(14));
        // It has been lifted to the current version by migration.
        assert_eq!(
            config.version,
            crate::domain::config::CURRENT_CONFIG_VERSION
        );
    }

    /// A migration regression test (#1232) that guarantees a fixed v1 settings file can be
    /// loaded after the canonical URL of an empty-user SFTP location has been moved to the new
    /// spelling (without `@`).
    ///
    /// Do not change this sample string in the future. Its role is to detect the regression
    /// where old files become unreadable when the schema is changed destructively.
    #[test]
    fn test_load_v1_config_with_empty_user_sftp_keys() {
        let (_temp_file, repo) = setup_temp_config();
        // A settings file in the v1 format (an empty-user SFTP location is
        // `sftp://@host:port/path`).
        let v1_toml = "\
version = 1
registered_folders = [
    { path = \"sftp://@example.com:22/srv\", label = \"配布\" },
]

[window]
x = 100
y = 100
width = 1280
height = 800
is_maximized = false
is_dual_pane = true
show_tree_view = true

[history]
current_index = 0
history = [\"sftp://@example.com:22/home\"]
input_history = [\"sftp://@example.com:22/home\", \"file:///C:/work\"]

[folder_views.\"sftp://@example.com:22/home\"]
sort_role = \"size\"
sort_descending = true
";
        fs::write(_temp_file.path(), v1_toml).expect("failed to write the test TOML");

        let config = repo.load();
        // The per-folder view settings have moved to the key in the new spelling, and the value
        // is preserved.
        assert_eq!(
            config.resolved_sort("sftp://example.com:22/home"),
            Some(("size".to_string(), true, Vec::new()))
        );
        assert!(
            config.folder_view("sftp://@example.com:22/home").is_none(),
            "the key in the old spelling remains"
        );
        // The path of the registered folder is also in the new spelling, and the label is
        // preserved.
        let folders = config
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders[0].path, "sftp://example.com:22/srv");
        assert_eq!(folders[0].label, Some("配布".to_string()));
        // The input history is also aligned to the new spelling (if the old spelling remained,
        // the same place would be pushed twice).
        let history = config.history.expect("history should be present");
        assert_eq!(
            history.input_history,
            vec!["sftp://example.com:22/home", "file:///C:/work"]
        );
        // It has been lifted to the current version by migration.
        assert_eq!(
            config.version,
            crate::domain::config::CURRENT_CONFIG_VERSION
        );
    }

    /// One case of a settings file that is only partially written.
    struct PartialCase {
        /// The description shown on failure.
        name: &'static str,
        /// The content of `config.toml` (sections and keys that are not written should become
        /// the defaults).
        toml: &'static str,
        /// The verification against the `AppConfig` that was read.
        check: fn(&AppConfig),
    }

    /// Checks that a partial `config.toml` can be read **with the written values preserved**
    /// (#1289).
    ///
    /// If even one required field (a field that is neither an `Option` nor
    /// `#[serde(default)]`) is missing, `try_into::<AppConfig>()` fails and `load` throws away
    /// the whole settings file and returns `AppConfig::default()`. This kind of breakage is not
    /// caught by a test that only checks "deserialization succeeds" (an `AppConfig` that fell
    /// back to defaults is also normal as a type), so each case asserts **that the written
    /// values are actually reflected**.
    ///
    /// It also checks that "values that are not written become the defaults". These are the
    /// values of `WindowConfig::default()` (x=100 / width=1024 …), pinning that they are not the
    /// default of the field **type** (0 for `i32`) — because putting `#[serde(default)]` on the
    /// field instead of the container would restore a window of width 0.
    const PARTIAL_CASES: &[PartialCase] = &[
        PartialCase {
            name: "only [[user_commands]] (the reproduction steps of Issue #1289)",
            toml: "\
[[user_commands]]
name = \"PowerShell\"
program = \"powershell.exe\"
",
            check: |config| {
                let commands = config
                    .user_commands
                    .as_ref()
                    .expect("user_commands could not be read");
                assert_eq!(commands.len(), 1);
                assert_eq!(commands[0].display_name(), Some("PowerShell"));
                assert_eq!(commands[0].program(), Some("powershell.exe"));
                // The [window] that is not written is the default. It is not the type's default
                // (0).
                assert_eq!(config.window.width, 1024);
                assert_eq!(config.window.x, 100);
            },
        },
        PartialCase {
            // Exposure in the right-click menu (#1440). The main point of this case is that **the
            // settings survive even when a misspelled value is mixed in** — if it were made a
            // `Vec<ContextMenuScope>` and serde decided, `try_into` would fail here, the
            // settings would fall to the defaults as a whole, and the next save would erase the
            // user's `config.toml` (#1446).
            name: "an unknown spelling is mixed into context_menus of [[user_commands]] (#1440)",
            toml: "\
[[user_commands]]
name = \"差分\"
program = \"diff.exe\"
context_menus = [\"background\", \"tabs\", \"item\"]
",
            check: |config| {
                use crate::domain::user_command::ContextMenuScope;
                let commands = config
                    .user_commands
                    .as_ref()
                    .expect("user_commands could not be read");
                // Only the unknown spelling ("tabs") is dropped and the rest survive. The order is
                // the declaration order. **`"tab"` became known in #1734**, so it cannot be used
                // as an example (once it becomes known, this line would stop measuring "drops
                // the unknown"). As long as the spelling convention is singular, a plural does
                // not become a key, and this also measures whether the matching has loosened to
                // a prefix match.
                assert_eq!(
                    commands[0].context_menus(),
                    vec![ContextMenuScope::Item, ContextMenuScope::Background]
                );
                // The other fields have not been caught up in it.
                assert_eq!(commands[0].program(), Some("diff.exe"));
                assert_eq!(config.window.width, 1024);
            },
        },
        PartialCase {
            name: "only the top-level language",
            toml: "language = \"ja\"\n",
            check: |config| {
                assert_eq!(config.language, Some("ja".to_string()));
                assert_eq!(config.window.height, 768);
            },
        },
        PartialCase {
            name: "only font_size in [theme] (mode omitted)",
            toml: "\
[theme]
font_size = 14
",
            check: |config| {
                let theme = config.theme.as_ref().expect("theme could not be read");
                assert_eq!(theme.font_size, Some(14));
                // The default of mode is an empty string, but what matters is that the resolved
                // result is the same System as when the whole [theme] section is absent.
                assert_eq!(
                    crate::presentation::theme::ThemeMode::from(theme.mode.as_str()),
                    crate::presentation::theme::ThemeMode::System
                );
            },
        },
        PartialCase {
            name: "only width in [window]",
            toml: "\
[window]
width = 1600
",
            check: |config| {
                assert_eq!(config.window.width, 1600);
                // The rest is WindowConfig::default(). It is not the type's default (0 / false).
                assert_eq!(config.window.height, 768);
                assert_eq!(config.window.x, 100);
                assert_eq!(config.window.y, 100);
                assert!(config.window.show_tree_view);
                assert!(!config.window.is_maximized);
            },
        },
        PartialCase {
            name: "only input_history in [history] (the other keys omitted)",
            toml: "\
[history]
input_history = [\"C:\\\\typed\"]
",
            check: |config| {
                let history = config.history.as_ref().expect("history could not be read");
                assert_eq!(history.input_history, vec!["C:\\typed"]);
                assert!(history.drive_last_dirs.is_empty());
                assert!(
                    history.exclude_patterns.is_empty(),
                    "settings that omit exclude_patterns can still be read, with the default empty array (#1406)"
                );
            },
        },
        PartialCase {
            name: "other keys are kept even without exclude_patterns in [history] (#1406)",
            toml: "\
[history]
input_history = [\"C:\\\\typed\"]
drive_last_dirs = { C = \"C:\\\\Windows\" }
",
            check: |config| {
                let history = config.history.as_ref().expect("history could not be read");
                assert_eq!(history.input_history, vec!["C:\\typed"]);
                assert_eq!(history.drive_last_dirs["C"], "C:\\Windows");
                assert!(history.exclude_patterns.is_empty());
            },
        },
        PartialCase {
            name: "one entry of registered_folders lacks path (only that entry is dropped)",
            toml: "\
language = \"ja\"
registered_folders = [
    { label = \"path のない壊れたエントリ\" },
    { path = 'D:\\Archive', label = \"書庫\" },
]
",
            check: |config| {
                let folders = config
                    .registered_folders
                    .as_ref()
                    .expect("registered_folders could not be read");
                assert_eq!(folders.len(), 1, "only the entry lacking path is dropped");
                assert_eq!(folders[0].path, "D:\\Archive");
                assert_eq!(folders[0].label, Some("書庫".to_string()));
                // The broken entry does not drag other settings with it.
                assert_eq!(config.language, Some("ja".to_string()));
            },
        },
        PartialCase {
            name: "path is only whitespace in the [[registered_folders]] array of tables",
            toml: "\
[[registered_folders]]
path = \"   \"
label = \"空白\"

[[registered_folders]]
path = 'C:\\Projects'
",
            check: |config| {
                let folders = config
                    .registered_folders
                    .as_ref()
                    .expect("registered_folders could not be read");
                assert_eq!(folders.len(), 1, "a path of only whitespace is dropped");
                assert_eq!(folders[0].path, "C:\\Projects");
            },
        },
    ];

    #[test]
    fn test_partial_config_keeps_written_values() {
        for case in PARTIAL_CASES {
            let (_temp_file, repo) = setup_temp_config();
            fs::write(_temp_file.path(), case.toml).expect("failed to write the test TOML");

            let config = repo.load();
            (case.check)(&config);

            // Incidentally: even a partial config advances through migration to the current
            // version.
            assert_eq!(
                config.version,
                crate::domain::config::CURRENT_CONFIG_VERSION,
                "case \"{}\"",
                case.name
            );
        }
    }

    /// One case of a load result (#1290).
    struct LoadOutcomeCase {
        /// The description shown on failure.
        name: &'static str,
        /// The content of the settings file. `None` means no file is placed (the normal case on
        /// first launch).
        toml: Option<&'static str>,
        /// The expected kind of failure.
        expected: Option<ConfigLoadFailure>,
    }

    /// `load_reporting` returns, with its kind, the fact that "the whole settings fell back to
    /// defaults" (#1290).
    ///
    /// The point of this table is that **a missing file is not counted as a failure** — first
    /// launch is the normal case, and making it a failure would show a toast on every user's
    /// first launch.
    const LOAD_OUTCOME_CASES: &[LoadOutcomeCase] = &[
        LoadOutcomeCase {
            name: "broken as TOML",
            toml: Some("invalid_toml_content = ["),
            expected: Some(ConfigLoadFailure::Parse),
        },
        LoadOutcomeCase {
            name: "the type of a key does not match (width is a string)",
            toml: Some("[window]\nwidth = \"wide\"\n"),
            expected: Some(ConfigLoadFailure::Deserialize),
        },
        LoadOutcomeCase {
            name: "empty file (valid as TOML)",
            toml: Some(""),
            expected: None,
        },
        LoadOutcomeCase {
            name: "partial settings (already allowed by #1289)",
            toml: Some("language = \"ja\"\n"),
            expected: None,
        },
        LoadOutcomeCase {
            name: "no file (the normal case on first launch)",
            toml: None,
            expected: None,
        },
    ];

    #[test]
    fn load_reporting_returns_failure_kind() {
        for case in LOAD_OUTCOME_CASES {
            let temp_dir = tempfile::tempdir().expect("failed to create the test temp directory");
            let file_path = temp_dir.path().join("config.toml");
            if let Some(toml) = case.toml {
                fs::write(&file_path, toml).expect("failed to write the test TOML");
            }
            let repo = ConfigRepository::new(
                file_path
                    .to_str()
                    .expect("failed to convert the temp file path to a string"),
            );

            let (config, failure) = repo.load_reporting();
            assert_eq!(failure, case.expected, "case \"{}\"", case.name);
            // In a failing case it has fallen back to defaults (the return value and the kind
            // do not disagree).
            if case.expected.is_some() {
                assert_eq!(config.window.width, 1024, "case \"{}\"", case.name);
            }
        }
    }

    /// When the file exists but cannot be read, it is reported as `Read` (#1290).
    ///
    /// Tampering with permissions to make it unreadable would be environment-dependent, so a
    /// **directory** is placed at the location of the settings file (`exists()` is true and
    /// `read_to_string` fails).
    #[test]
    fn load_reporting_reports_read_failure() {
        let temp_dir = tempfile::tempdir().expect("failed to create the test temp directory");
        let dir_as_config = temp_dir.path().join("config.toml");
        fs::create_dir(&dir_as_config).expect("failed to create the directory");
        let repo = ConfigRepository::new(
            dir_as_config
                .to_str()
                .expect("failed to convert the temp file path to a string"),
        );

        let (_, failure) = repo.load_reporting();
        assert_eq!(failure, Some(ConfigLoadFailure::Read));
    }

    /// An unreadable settings file is set aside to `.invalid` before it is overwritten with the
    /// defaults (#1290).
    #[test]
    fn preserve_if_unreadable_copies_original_before_overwrite() {
        let temp_dir = tempfile::tempdir().expect("failed to create the test temp directory");
        let file_path = temp_dir.path().join("config.toml");
        let broken = "language = \"ja\"\ninvalid_toml_content = [";
        fs::write(&file_path, broken).expect("failed to write the test TOML");
        let repo = ConfigRepository::new(
            file_path
                .to_str()
                .expect("failed to convert the temp file path to a string"),
        );

        let (config, failure) = repo.load_reporting();
        let backup = repo
            .preserve_if_unreadable(failure)
            .expect("the set-aside destination should be returned");

        // The set-aside destination is the original name + `.invalid`, and the content is the
        // original as it is.
        assert_eq!(backup, temp_dir.path().join("config.toml.invalid"));
        assert_eq!(
            fs::read_to_string(&backup).expect("cannot read the set-aside destination"),
            broken
        );
        // It is a `copy`, so the original also remains at this point (it is overwritten by the
        // following save).
        assert_eq!(
            fs::read_to_string(&file_path).expect("cannot read the original"),
            broken
        );

        // Even if the defaults are saved after setting aside, the set-aside destination keeps
        // the content that was written (reproducing the real harm).
        repo.save(&config).expect("failed to save the settings");
        assert_ne!(
            fs::read_to_string(&file_path).expect("cannot read the original"),
            broken,
            "setting aside is meaningful precisely because it gets overwritten with defaults"
        );
        assert_eq!(
            fs::read_to_string(&backup).expect("cannot read the set-aside destination"),
            broken
        );
    }

    /// A settings file that was read fine is not set aside (#1290).
    ///
    /// If the decision were left to the caller, even a healthy settings file might be copied at
    /// every startup, so this pins that `preserve_if_unreadable` branches on whether there was
    /// a failure.
    #[test]
    fn preserve_if_unreadable_does_nothing_without_failure() {
        let temp_dir = tempfile::tempdir().expect("failed to create the test temp directory");
        let file_path = temp_dir.path().join("config.toml");
        fs::write(&file_path, "language = \"ja\"\n").expect("failed to write the test TOML");
        let repo = ConfigRepository::new(
            file_path
                .to_str()
                .expect("failed to convert the temp file path to a string"),
        );

        let (_, failure) = repo.load_reporting();
        assert_eq!(failure, None);
        assert!(repo.preserve_if_unreadable(failure).is_none());
        assert!(
            !temp_dir.path().join("config.toml.invalid").exists(),
            "a copy of a settings file that was read fine must not be made"
        );
    }

    /// If setting aside fails, later `save` calls are stopped and the original is kept (#1290).
    ///
    /// "The original remains because it is a `copy`, not a `rename`" does not hold if the very
    /// next `save` overwrites it. The set-aside destination is made a directory so that
    /// `fs::copy` fails, and this also checks that **the original is not broken with the
    /// defaults**.
    #[test]
    fn save_is_refused_when_the_original_could_not_be_preserved() {
        let temp_dir = tempfile::tempdir().expect("failed to create the test temp directory");
        let file_path = temp_dir.path().join("config.toml");
        let broken = "language = \"ja\"\nbroken = [";
        fs::write(&file_path, broken).expect("failed to write the test TOML");
        // Making the set-aside destination a directory makes fs::copy fail.
        fs::create_dir(temp_dir.path().join("config.toml.invalid"))
            .expect("failed to create the set-aside destination directory");
        let repo = ConfigRepository::new(&file_path);

        let (config, failure) = repo.load_reporting();
        assert_eq!(failure, Some(ConfigLoadFailure::Parse));
        assert!(
            repo.preserve_if_unreadable(failure).is_none(),
            "setting aside should fail"
        );

        // It was not set aside, so the save is refused and the original remains as written.
        assert!(
            repo.save(&config).is_err(),
            "it must not be overwritten with defaults when it was not set aside"
        );
        assert_eq!(
            fs::read_to_string(&file_path).expect("cannot read the original"),
            broken
        );
    }

    /// When it was set aside, saving is not stopped (a control showing that the guard above is
    /// not permanently ON).
    #[test]
    fn save_still_works_after_a_successful_preserve() {
        let temp_dir = tempfile::tempdir().expect("failed to create the test temp directory");
        let file_path = temp_dir.path().join("config.toml");
        fs::write(&file_path, "broken = [").expect("failed to write the test TOML");
        let repo = ConfigRepository::new(&file_path);

        let (config, failure) = repo.load_reporting();
        assert!(repo.preserve_if_unreadable(failure).is_some());
        assert!(repo.save(&config).is_ok());
    }

    /// "The file is missing" and "cannot be read" are not decided with `Path::exists()` (#1290).
    ///
    /// `exists()` also collapses a metadata failure into `false`, so using it for the decision
    /// would turn an existing file that is merely unreadable into the normal first-launch case.
    /// Here we pin, paired with the unreadable case (`load_reporting_reports_read_failure`),
    /// that only a missing file (`NotFound`) gives `None`.
    #[test]
    fn missing_file_is_the_only_non_failure() {
        let temp_dir = tempfile::tempdir().expect("failed to create the test temp directory");
        let missing = temp_dir.path().join("nonexistent_config.toml");
        let repo = ConfigRepository::new(&missing);

        let (config, failure) = repo.load_reporting();
        assert_eq!(failure, None);
        assert_eq!(config.window.width, 1024);
        // A missing file is not set aside either (there is no original to copy).
        assert!(repo.preserve_if_unreadable(failure).is_none());
        assert!(
            !temp_dir
                .path()
                .join("nonexistent_config.toml.invalid")
                .exists()
        );
    }

    /// If the set-aside destination already exists, it is overwritten with the newer one
    /// (#1290).
    #[test]
    fn preserve_if_unreadable_overwrites_existing_backup() {
        let temp_dir = tempfile::tempdir().expect("failed to create the test temp directory");
        let file_path = temp_dir.path().join("config.toml");
        let backup_path = temp_dir.path().join("config.toml.invalid");
        fs::write(&backup_path, "# 前回の退避\n").expect("failed to create the set-aside file");
        fs::write(&file_path, "broken = [").expect("failed to write the test TOML");
        let repo = ConfigRepository::new(
            file_path
                .to_str()
                .expect("failed to convert the temp file path to a string"),
        );

        let (_, failure) = repo.load_reporting();
        repo.preserve_if_unreadable(failure)
            .expect("the set-aside destination should be returned");

        assert_eq!(
            fs::read_to_string(&backup_path).expect("cannot read the set-aside destination"),
            "broken = ["
        );
    }

    /// Creates a temporary directory and a `ConfigRepository` for the pre-save backup (#1446).
    /// If `initial` is `None`, no file is placed (first launch).
    fn setup_config_dir(initial: Option<&str>) -> (tempfile::TempDir, PathBuf, ConfigRepository) {
        let temp_dir = tempfile::tempdir().expect("failed to create the test temp directory");
        let file_path = temp_dir.path().join("config.toml");
        if let Some(content) = initial {
            fs::write(&file_path, content).expect("failed to write the test TOML");
        }
        let repo = ConfigRepository::new(&file_path);
        (temp_dir, file_path, repo)
    }

    /// The first save keeps the content from before the overwrite in `config.toml.bak` (#1446).
    ///
    /// What is to be protected is the route where "load succeeds but content is lost", so the
    /// original is given **things that `AppConfig` does not carry along** (a comment, an unknown
    /// key) to serve as the observation point.
    #[test]
    fn backup_keeps_the_content_from_before_the_first_save() {
        let original = "\
# 手書きのコメント
language = 'ja'
unknown_key_kept_by_hand = 42
";
        let (temp_dir, file_path, repo) = setup_config_dir(Some(original));

        let config = repo.load();
        assert_eq!(config.language, Some("ja".to_string()));
        repo.save(&config).expect("failed to save the settings");

        // Both the comment and the unknown key are gone from the original (the save rewrites
        // from the struct).
        let saved = fs::read_to_string(&file_path).expect("cannot read the original");
        assert!(
            !saved.contains("手書きのコメント"),
            "content after saving: {saved}"
        );
        assert!(!saved.contains("unknown_key_kept_by_hand"));
        // They remain in `.bak` for exactly one generation.
        assert_eq!(
            fs::read_to_string(temp_dir.path().join("config.toml.bak"))
                .expect("cannot read the set-aside destination"),
            original
        );
    }

    /// The second and later saves do not rotate `.bak` (one generation per startup, #1446).
    ///
    /// With an implementation that rotates at every save, on a startup where the settings fell
    /// back to defaults, the original rescued by the first save would be overwritten with
    /// defaults by the next save of the same session (such as the window position at exit).
    #[test]
    fn backup_is_not_rotated_by_later_saves() {
        let original = "language = 'ja'\n";
        let (temp_dir, _file_path, repo) = setup_config_dir(Some(original));
        let backup_path = temp_dir.path().join("config.toml.bak");

        let mut config = repo.load();
        config.window.width = 1280;
        repo.save(&config).expect("first save failed");
        assert_eq!(
            fs::read_to_string(&backup_path).expect("cannot read the set-aside destination"),
            original
        );

        // From the second save on, even if the content changes, `.bak` stays as it was before
        // startup.
        config.window.width = 1600;
        repo.save(&config).expect("second save failed");
        config.window.height = 900;
        repo.save(&config).expect("third save failed");
        assert_eq!(
            fs::read_to_string(&backup_path).expect("cannot read the set-aside destination"),
            original,
            "a later save must not flush out the generation"
        );
    }

    /// A save whose content does not change does not spend the generation (#1446).
    ///
    /// If it were spent, `.bak` would degrade into a duplicate of `config.toml` and in effect
    /// there would be no backup for that startup. The generation is received by **the first
    /// save whose content changes**.
    #[test]
    fn unchanged_save_does_not_spend_the_backup_generation() {
        let mut config = AppConfig::default();
        config.window.width = 1280;
        // Place the same bytes as would be saved as the original (save overwrites version).
        let mut as_saved = config.clone();
        as_saved.version = CURRENT_CONFIG_VERSION;
        let identical = serialize_config(&as_saved).expect("serialization failed");

        let (temp_dir, _file_path, repo) = setup_config_dir(Some(&identical));
        let backup_path = temp_dir.path().join("config.toml.bak");

        repo.save(&config).expect("the unchanged save failed");
        assert!(
            !backup_path.exists(),
            "there is no need to create `.bak` when the content is the same"
        );

        // The next save whose content changes receives the generation.
        config.window.width = 1600;
        repo.save(&config).expect("save failed");
        assert_eq!(
            fs::read_to_string(&backup_path).expect("cannot read the set-aside destination"),
            identical
        );
    }

    /// A save whose content does not change does not write the original at all (PR#1584 review
    /// P2).
    ///
    /// `fs::write` truncates the existing file first, so even a save that merely rewrites the
    /// same content breaks the original if it fails midway. This case gets by without creating
    /// `.bak`, which presupposes "the original remains on disk", and that premise holds only
    /// once the write is skipped.
    ///
    /// The original is made read-only, and this is observed as `save` returning `Err` if a write
    /// happens.
    #[test]
    fn unchanged_save_does_not_rewrite_the_original() {
        let mut config = AppConfig::default();
        config.window.width = 1280;
        let mut as_saved = config.clone();
        as_saved.version = CURRENT_CONFIG_VERSION;
        let identical = serialize_config(&as_saved).expect("serialization failed");

        let (_temp_dir, file_path, repo) = setup_config_dir(Some(&identical));
        let mut perms = fs::metadata(&file_path)
            .expect("cannot get the metadata")
            .permissions();
        perms.set_readonly(true);
        fs::set_permissions(&file_path, perms).expect("cannot make it read-only");

        let result = repo.save(&config);

        // Cleanup (the temporary directory cannot be removed while it stays read-only).
        let mut perms = fs::metadata(&file_path)
            .expect("cannot get the metadata")
            .permissions();
        // A lint about becoming world writable on Unix, but the target is a temporary test file
        // of a Windows-only app, and it is deleted right after this.
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(&file_path, perms).expect("cannot clear read-only");

        assert!(
            result.is_ok(),
            "if the content is the same no write is attempted, so it cannot fail: {result:?}"
        );
        assert_eq!(
            fs::read_to_string(&file_path).expect("cannot read the original"),
            identical
        );
    }

    /// Even if writing `.bak` fails, the existing `.bak` is not broken (PR#1584 review P2).
    ///
    /// Writing directly to the set-aside destination with `fs::write` truncates the existing
    /// file first, so if it fails midway it breaks the previous session's healthy `.bak` and
    /// then fails. A failure of this function does not stop the save, so `config.toml` is
    /// overwritten as well, and neither generation can be recovered.
    ///
    /// A directory is placed at the location of the temporary file, so that the write before the
    /// replacement fails.
    #[test]
    fn a_failed_backup_write_keeps_the_existing_backup() {
        let original = "language = 'ja'\n";
        let (temp_dir, file_path, repo) = setup_config_dir(Some(original));
        let backup_path = temp_dir.path().join("config.toml.bak");
        let previous_good = "language = 'ja'\n# 前セッションの健全な世代\n";
        fs::write(&backup_path, previous_good).expect("failed to create the set-aside file");
        // Block the location of the temporary file with a directory (fs::write fails).
        fs::create_dir(temp_dir.path().join("config.toml.bak.tmp"))
            .expect("failed to create the directory at the temp file location");

        let mut config = repo.load();
        config.window.width = 1600;
        repo.save(&config)
            .expect("the save must continue even if the backup fails");

        assert_eq!(
            fs::read_to_string(&backup_path).expect("cannot read `.bak`"),
            previous_good,
            "a `.bak` whose write failed must not be truncated"
        );
        // The save itself has been done.
        let saved = fs::read_to_string(&file_path).expect("cannot read the original");
        assert!(
            saved.contains("width = 1600"),
            "content after saving: {saved}"
        );
    }

    /// `.bak` is not created on first launch, when there is no settings file (#1446).
    ///
    /// There is no original to keep, and what is written in this session from here on is the
    /// content the app itself wrote, so the generation is settled as it is (the second save does
    /// not create `.bak` either).
    #[test]
    fn no_backup_is_created_on_the_first_run() {
        let (temp_dir, _file_path, repo) = setup_config_dir(None);
        let backup_path = temp_dir.path().join("config.toml.bak");

        let mut config = repo.load();
        repo.save(&config).expect("first save failed");
        assert!(!backup_path.exists(), "there is no original to keep");

        config.window.width = 1600;
        repo.save(&config).expect("second save failed");
        assert!(
            !backup_path.exists(),
            "there is no point in keeping the app's own content as a generation"
        );
    }

    /// `.bak` is not rotated on a startup where the file could not be read (division of roles
    /// with #1290, #1446).
    ///
    /// The corrupted original is handled by `.invalid`. If `.bak` also got the same content here,
    /// **there would be no set-aside destination left that holds the healthy settings**.
    #[test]
    fn unreadable_config_leaves_the_previous_backup_intact() {
        let broken = "language = 'ja'\nbroken = [";
        let (temp_dir, file_path, repo) = setup_config_dir(Some(broken));
        let backup_path = temp_dir.path().join("config.toml.bak");
        let previous_good = "language = 'ja'\n# 前世代の読めていた設定\n";
        fs::write(&backup_path, previous_good).expect("failed to create the set-aside file");

        let (config, failure) = repo.load_reporting();
        assert_eq!(failure, Some(ConfigLoadFailure::Parse));
        repo.preserve_if_unreadable(failure)
            .expect("setting aside to `.invalid` should succeed");
        repo.save(&config).expect("failed to save the settings");

        // The corrupted original goes to `.invalid`, and the readable previous generation
        // remains in `.bak`.
        assert_eq!(
            fs::read_to_string(temp_dir.path().join("config.toml.invalid"))
                .expect("cannot read `.invalid`"),
            broken
        );
        assert_eq!(
            fs::read_to_string(&backup_path).expect("cannot read `.bak`"),
            previous_good,
            "a healthy generation must not be flushed out by corrupted content"
        );
        // The original has been overwritten with the defaults (reproducing the situation in
        // which `.invalid` is meaningful).
        assert_ne!(
            fs::read_to_string(&file_path).expect("cannot read the original"),
            broken
        );
    }

    /// The save does not stop even if the backup cannot be made (a control against
    /// `save_blocked`, #1446).
    ///
    /// A failure to set `.invalid` aside stops saving because that is the only remaining
    /// original. Here the content to be overwritten was healthily readable, and stopping would
    /// make the settings impossible to ever save again merely because `.bak` cannot be written.
    #[test]
    fn save_succeeds_even_when_the_backup_cannot_be_written() {
        let original = "language = 'ja'\n";
        let (temp_dir, file_path, repo) = setup_config_dir(Some(original));
        // Making the set-aside destination a directory makes fs::write fail.
        fs::create_dir(temp_dir.path().join("config.toml.bak"))
            .expect("failed to create the set-aside destination directory");

        let mut config = repo.load();
        config.window.width = 1600;
        repo.save(&config)
            .expect("the save must continue even if the backup fails");

        let saved = fs::read_to_string(&file_path).expect("cannot read the original");
        assert!(
            saved.contains("width = 1600"),
            "content after saving: {saved}"
        );
    }

    /// After a save that missed the backup, later saves do not retry (#1446).
    ///
    /// If it retried, the original has by then been overwritten by the first save, so what goes
    /// into `.bak` would be **the content the app itself wrote**. If this happens on a startup
    /// where the settings fell back to defaults, it crushes the previous session's healthy `.bak`
    /// with defaults — the very accident to be prevented.
    ///
    /// The set-aside destination is temporarily made a directory so that the first save fails,
    /// and the second is saved after that obstacle is removed.
    #[test]
    fn a_failed_backup_is_not_retried_by_later_saves() {
        let original = "language = 'ja'\n";
        let (temp_dir, _file_path, repo) = setup_config_dir(Some(original));
        let backup_path = temp_dir.path().join("config.toml.bak");
        fs::create_dir(&backup_path).expect("failed to create the set-aside destination directory");

        let mut config = repo.load();
        config.window.width = 1600;
        repo.save(&config).expect("first save failed");

        // Even after the obstacle is removed, no backup is taken any more in this startup.
        fs::remove_dir(&backup_path).expect("failed to remove the set-aside destination directory");
        config.window.width = 1440;
        repo.save(&config).expect("second save failed");

        assert!(
            !backup_path.exists(),
            "content the app wrote itself after losing the original must not be written to `.bak`"
        );
    }

    /// In a `save_blocked` session `.bak` is not written either (#1290 + #1446).
    ///
    /// Since the save is refused, no overwrite happens and there is no reason to take a backup.
    /// Creating `.bak` here would write an `AppConfig` that fell back to defaults into the
    /// set-aside destination.
    #[test]
    fn blocked_save_writes_neither_the_config_nor_the_backup() {
        let broken = "language = 'ja'\nbroken = [";
        let (temp_dir, file_path, repo) = setup_config_dir(Some(broken));
        // Make `.invalid` a directory so that setting aside fails (→ save_blocked).
        fs::create_dir(temp_dir.path().join("config.toml.invalid"))
            .expect("failed to create the set-aside destination directory");

        let (config, failure) = repo.load_reporting();
        assert!(repo.preserve_if_unreadable(failure).is_none());
        assert!(repo.save(&config).is_err());

        assert!(
            !temp_dir.path().join("config.toml.bak").exists(),
            "a refused save must not create a backup"
        );
        assert_eq!(
            fs::read_to_string(&file_path).expect("cannot read the original"),
            broken
        );
    }

    /// Guarantees that a settings file copied straight from `config.toml.example` can actually be
    /// read (#1289). The example has no `[window]` and says "you may leave it empty", but back
    /// when `AppConfig.window` was required, **merely copying this file made the settings be
    /// ignored entirely** (even the `language = "ja"` it then had took no effect).
    ///
    /// The real file is pulled in with `include_str!`, so even if the example later drifts into
    /// a form that lacks a required field, this stops it.
    #[test]
    fn test_config_example_loads_as_written() {
        let example = include_str!("../../config.toml.example");
        assert!(
            !example.contains("\n[window]"),
            "if the example comes to have [window], revisit the premise of this test"
        );

        let (_temp_file, repo) = setup_temp_config();
        fs::write(_temp_file.path(), example).expect("failed to write the test TOML");

        let config = repo.load();
        // `language` is only a commented example (#3040): a copy used as it is must follow the
        // Windows language instead of pinning the UI to Japanese.
        assert_eq!(config.language, None);
        // The values written in the example are actually in effect.
        let theme = config.theme.expect("[theme] could not be read");
        assert_eq!(theme.mode, "system");
        // The [window] that is not written is the default.
        assert_eq!(config.window.width, 1024);
    }

    /// Loads the `[file_colors]` family of `config.toml.example` **with the comments removed**
    /// and checks that it takes effect as written.
    ///
    /// [`test_config_example_loads_as_written`] above reads the example with every line still
    /// commented, so it **lets through format errors inside the comments**. This section is
    /// almost entirely comments, and the elapsed-time coloring (#1416) is opt-in, so **the only
    /// way for a user to reach this feature is to uncomment this**.
    ///
    /// A pitfall that was actually stepped on (self-review high): if `age_colors = true` is put
    /// after `[file_colors.dark]`, by the TOML rules that line goes inside the `file_colors.dark`
    /// table. `dark` is a `BTreeMap<String, String>`, so the moment a bool enters it,
    /// **deserialization of the whole `AppConfig` fails and the settings return entirely to the
    /// defaults** (the route of #1290 / #1446). A test that only looks at the color table stayed
    /// green because the color values were right.
    #[test]
    fn test_config_example_file_colors_block_is_valid_when_uncommented() {
        let example = include_str!("../../config.toml.example");
        let mut uncommented = String::new();
        let mut inside = false;
        for line in example.lines() {
            let line = line.trim_end();
            if line == "# [file_colors]" {
                inside = true;
            }
            if !inside {
                continue;
            }
            // Leaving the comment block is the end of the section (a blank line separates it from
            // the next section).
            if !line.starts_with('#') {
                break;
            }
            let Some(body) = line.strip_prefix("# ") else {
                continue; // A separator line of only `#`.
            };
            // Prose is indented like `#   ・…` or has no `=`, so it does not match here.
            let is_table = body.starts_with('[');
            let is_key = body.split_once('=').is_some_and(|(key, _)| {
                let key = key.trim();
                !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            });
            if is_table || is_key {
                uncommented.push_str(body);
                uncommented.push('\n');
            }
        }
        assert!(
            uncommented.contains("age_colors"),
            "could not pick up the [file_colors] section from the example (did the heading's spelling change?):\n{uncommented}"
        );

        let (_temp_file, repo) = setup_temp_config();
        fs::write(_temp_file.path(), &uncommented).expect("failed to write the test TOML");
        let config = repo.load();

        // If deserialization fails, `load` returns **the whole defaults**. That failure cannot
        // be detected unless at least one value different from the default is looked at.
        assert!(
            config.modified_age_colors_enabled(),
            "age_colors of the example did not arrive (the default is false). \
             Check that it is placed outside the table:\n{uncommented}"
        );
        assert_eq!(
            config
                .file_color_overrides(false)
                .get("executable")
                .map(String::as_str),
            Some("#B3261E")
        );
        assert_eq!(
            config
                .modified_age_color_overrides(false)
                .get("day")
                .map(String::as_str),
            Some("#C43E00")
        );
        assert_eq!(
            config
                .modified_age_color_overrides(true)
                .get("older")
                .map(String::as_str),
            Some("#A8B0BE")
        );
        assert!(config.warn_suspicious_names());
        assert_eq!(config.suspicious_name_color(false), Some("#A3006E"));
        // The two of #1438 have the same pitfall. `created_age_colors` / `attribute_colors` are
        // scalars, so if placed after the `[file_colors.*]` tables they go inside that table, and
        // the settings return entirely to the defaults (the same route as above). The default is
        // false for both, so if they did not arrive this fails here.
        assert!(
            config.created_age_colors_enabled(),
            "created_age_colors of the example did not arrive (the default is false):\n{uncommented}"
        );
        assert!(
            config.attribute_colors_enabled(),
            "attribute_colors of the example did not arrive (the default is false):\n{uncommented}"
        );
        // The rules are an array of tables (`[[file_colors.attribute_rules]]`). The 3 written in
        // the example arrive in order (the first is readonly, the same as the default).
        let rules = config
            .attribute_color_rules()
            .expect("[[file_colors.attribute_rules]] of the example did not arrive");
        assert_eq!(
            rules
                .iter()
                .filter_map(|r| r.attr.as_deref())
                .collect::<Vec<_>>(),
            ["readonly", "system", "compressed"],
            "the order of the example's rules has changed:\n{uncommented}"
        );
    }

    /// One table of `config.toml.example` as it reads with every example uncommented in place
    /// (#3042): the top level, a `[name]` table, or one element of a `[[name]]` array.
    #[derive(Debug, Default)]
    struct ExampleTable {
        /// The header segments; empty for the top level.
        path: Vec<String>,
        /// For an element of `[[name]]`, which element it is.
        array_index: Option<usize>,
        /// 1-based line of the header (0 for the top level).
        header_line: usize,
        /// The key lines that land in this table, as (1-based line, key, TOML text). A value
        /// written over several lines is one entry.
        keys: Vec<(usize, String, String)>,
    }

    impl ExampleTable {
        fn name(&self) -> String {
            if self.path.is_empty() {
                "the top level".to_string()
            } else {
                format!("[{}]", self.path.join("."))
            }
        }

        /// The header line as TOML (empty for the top level).
        fn header(&self) -> String {
            match (self.path.is_empty(), self.array_index) {
                (true, _) => String::new(),
                (false, Some(_)) => format!("[[{}]]\n", self.path.join(".")),
                (false, None) => format!("[{}]\n", self.path.join(".")),
            }
        }
    }

    /// The result of [`uncomment_example`].
    #[derive(Debug, Default)]
    struct UncommentedExample {
        /// The tables in file order, each with the keys that land in it. Of a set of announced
        /// alternatives only the first is kept.
        tables: Vec<ExampleTable>,
        /// What makes the uncommented file wrong regardless of `AppConfig`.
        errors: Vec<String>,
        /// The commented lines that start like a key line (`# name =` / `# "name" =`).
        commented_key_lines: usize,
        /// Of those, the lines that were taken as a key (placed, or an announced alternative of
        /// one). Every other one is reported as an error, so with no errors the two are equal;
        /// the assertion on them keeps a skip added later from passing silently.
        commented_keys_taken: usize,
    }

    /// The key name when `body` starts like a TOML key line (`name =` or `"name" =`), whether or
    /// not the rest is valid TOML. Deliberately looser than TOML: the name may contain `.`, so
    /// that prose shaped like a key line
    /// (`tray = true stores the window ...`) and a dotted key (`light.txt = ...`, which this
    /// check cannot place) are reported instead of skipped.
    fn example_key_name(body: &str) -> Option<String> {
        let (name, rest) = if let Some(quoted) = body.strip_prefix('"') {
            quoted.split_once('"')?
        } else {
            let end = body
                .find(|c: char| c.is_whitespace() || c == '=')
                .unwrap_or(body.len());
            let (name, rest) = body.split_at(end);
            let key_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
            if !name.chars().all(key_char) {
                return None;
            }
            (name, rest)
        };
        let rest = rest.trim_start();
        (!name.is_empty() && rest.starts_with('=') && !rest.starts_with("=="))
            .then(|| name.to_string())
    }

    /// The table path and whether it is an array of tables, when `body` is exactly a header
    /// (`[a.b]` / `[[a]]`, optionally followed by a comment). Prose that merely starts with a
    /// header (`[[open_rules]] above. ...`) is not one.
    fn example_header(body: &str) -> Option<(Vec<String>, bool)> {
        let (inner, rest, is_array) = if let Some(after) = body.strip_prefix("[[") {
            let (inner, rest) = after.split_once("]]")?;
            (inner, rest, true)
        } else {
            let (inner, rest) = body.strip_prefix('[')?.split_once(']')?;
            (inner, rest, false)
        };
        let rest = rest.trim_start();
        if !(rest.is_empty() || rest.starts_with('#')) {
            return None;
        }
        let segments: Vec<String> = inner.split('.').map(str::to_string).collect();
        let bare = |s: &String| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        };
        segments.iter().all(bare).then_some((segments, is_array))
    }

    /// Reads `example` the way a user who removes the leading `#` of every example line would
    /// (#3042): each key line belongs to the nearest header above it, commented or not.
    ///
    /// Reported in `errors`: a table header that appears twice, a key written more than once in
    /// one table unless the lines are announced as alternatives ("The two command lines below
    /// are alternatives" between the section's `# ---` banner and its header), and a
    /// commented line that starts like a key line but is not valid TOML.
    fn uncomment_example(example: &str) -> UncommentedExample {
        let lines: Vec<&str> = example.lines().collect();
        // The text after the leading `#` and spaces, or `None` for an active line.
        fn comment_body(line: &str) -> Option<&str> {
            line.strip_prefix('#').map(str::trim_start)
        }
        let mut out = UncommentedExample::default();
        out.tables.push(ExampleTable::default());
        let mut headers: std::collections::HashMap<Vec<String>, usize> = Default::default();
        let mut array_counts: std::collections::HashMap<Vec<String>, usize> = Default::default();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i];
            let line_no = i + 1;
            i += 1;
            let commented = line.starts_with('#');
            let body = comment_body(line).unwrap_or(line.trim());
            if body.is_empty() || (commented && body.starts_with('#')) {
                continue;
            }
            if let Some((path, is_array)) = example_header(body) {
                let array_index = if is_array {
                    let count = array_counts.entry(path.clone()).or_insert(0);
                    *count += 1;
                    Some(*count - 1)
                } else {
                    if let Some(first) = headers.insert(path.clone(), line_no) {
                        out.errors.push(format!(
                            "L{line_no}: [{}] is opened a second time (first at L{first}); a \
                             table header may appear only once in a file",
                            path.join(".")
                        ));
                    }
                    None
                };
                out.tables.push(ExampleTable {
                    path,
                    array_index,
                    header_line: line_no,
                    keys: Vec::new(),
                });
                continue;
            }
            let Some(key) = example_key_name(body) else {
                if !commented {
                    out.errors.push(format!(
                        "L{line_no}: an active line that is neither a header nor a key line: {line}"
                    ));
                }
                continue;
            };
            if commented {
                out.commented_key_lines += 1;
            }
            // A value may go on over the following comment lines (an array written over several
            // lines). Take them while the text does not parse yet, but never a line that starts
            // a header or a key line of its own.
            let mut text = body.to_string();
            let parsed = loop {
                match toml::from_str::<toml::Table>(&text) {
                    Ok(parsed) => break Some(parsed),
                    Err(_) => {
                        let next = lines.get(i).copied().filter(|_| commented);
                        let Some(next_body) = next.and_then(comment_body) else {
                            break None;
                        };
                        if next_body.is_empty()
                            || next_body.starts_with('#')
                            || example_header(next_body).is_some()
                            || example_key_name(next_body).is_some()
                        {
                            break None;
                        }
                        text.push('\n');
                        text.push_str(next_body);
                        i += 1;
                    }
                }
            };
            if !parsed.is_some_and(|parsed| parsed.len() == 1 && parsed.contains_key(&key)) {
                out.errors.push(format!(
                    "L{line_no}: starts like a key line but is not valid TOML when uncommented \
                     (reword it if it is prose): {line}"
                ));
                continue;
            }
            if commented {
                out.commented_keys_taken += 1;
            }
            let table = out
                .tables
                .last_mut()
                .expect("the top level is always there");
            table.keys.push((line_no, key, text));
        }

        // A key written more than once in one table: allowed only as announced alternatives,
        // and then only the first goes on to the placement check.
        for table in &mut out.tables {
            let all = std::mem::take(&mut table.keys);
            let mut kept: Vec<(usize, String, String)> = Vec::new();
            for (line_no, key, text) in &all {
                let Some(first) = kept.iter().find(|(_, k, _)| k == key).map(|(l, _, _)| *l) else {
                    kept.push((*line_no, key.clone(), text.clone()));
                    continue;
                };
                let total = all.iter().filter(|(_, k, _)| k == key).count();
                // The announcement goes between the section's `# ---` banner and its header (for
                // the top level, the first of the lines).
                let end = if table.header_line > 0 {
                    table.header_line - 1
                } else {
                    first - 1
                };
                let banner = lines[..end]
                    .iter()
                    .rposition(|l| l.starts_with("# ---"))
                    .unwrap_or(0);
                let words = ["zero", "one", "two", "three", "four", "five"];
                let announced = words.get(total).is_some_and(|word| {
                    let announcement = format!("The {word} {key} lines below are alternatives");
                    lines[banner..end].iter().any(|l| l.contains(&announcement))
                });
                if !announced {
                    out.errors.push(format!(
                        "L{line_no}: {key} is written again in {} (first at L{first}); \
                         uncommented together, the file cannot be read. If they are \
                         alternatives, say \"The <n> {key} lines below are alternatives\" \
                         above the section header",
                        table.name()
                    ));
                }
            }
            table.keys = kept;
        }
        out
    }

    /// `text` read the way `ConfigRepository::load` reads a file, with the error kept instead of
    /// falling back to the defaults.
    fn read_like_load(text: &str) -> Result<AppConfig, String> {
        let mut value = toml::from_str::<toml::Value>(text).map_err(|e| e.to_string())?;
        let from = read_version(&value);
        migrate(&mut value, from);
        value.try_into::<AppConfig>().map_err(|e| e.to_string())
    }

    /// Uncomments every example of `example` in place and checks that each key lands where
    /// `AppConfig` keeps it (#3042). Returns the problems and the [`UncommentedExample`] counts.
    ///
    /// Each table is read on its own (with the active `version` line), so that one wrong table
    /// does not hide the others; then the whole file is read once more, which is what a user who
    /// uncomments everything gets.
    fn check_example_placement(example: &str) -> (Vec<String>, UncommentedExample) {
        let mut uncommented = uncomment_example(example);
        let mut errors = std::mem::take(&mut uncommented.errors);
        let version = format!(
            "version = {}\n",
            crate::domain::config::CURRENT_CONFIG_VERSION
        );
        for table in &uncommented.tables {
            if table.keys.is_empty() {
                continue;
            }
            let mut text = if table.path.is_empty() {
                String::new()
            } else {
                version.clone()
            };
            text.push_str(&table.header());
            for (_, _, key_text) in &table.keys {
                text.push_str(key_text);
                text.push('\n');
            }
            let config = match read_like_load(&text) {
                Ok(config) => config,
                Err(e) => {
                    errors.push(format!(
                        "L{}: {} does not fit AppConfig when uncommented (the whole file would \
                         fall back to the defaults): {e}",
                        table.header_line,
                        table.name()
                    ));
                    continue;
                }
            };
            // serde drops a key it does not know, so a key that landed in the wrong table is
            // missing from what AppConfig maps back to.
            let kept = toml::Value::try_from(&config).expect("AppConfig maps to TOML");
            let node = table
                .path
                .iter()
                .try_fold(&kept, |node, segment| node.get(segment.as_str()))
                .and_then(|node| match table.array_index {
                    Some(_) => node.get(0),
                    None => Some(node),
                });
            for (line_no, key, _) in &table.keys {
                if node.and_then(|node| node.get(key.as_str())).is_none() {
                    errors.push(format!(
                        "L{line_no}: {key} lands in {} when uncommented, and AppConfig does not \
                         keep it there (a top-level key must come before the first header)",
                        table.name()
                    ));
                }
            }
        }
        if errors.is_empty() {
            let mut whole = String::new();
            for table in &uncommented.tables {
                whole.push_str(&table.header());
                for (_, _, key_text) in &table.keys {
                    whole.push_str(key_text);
                    whole.push('\n');
                }
            }
            if let Err(e) = read_like_load(&whole) {
                errors.push(format!(
                    "the file with every example uncommented cannot be read: {e}"
                ));
            }
        }
        // In file order, so that a reader can walk the file with the list (a message without a
        // line number goes last).
        errors.sort_by_key(|e| {
            e.strip_prefix('L')
                .and_then(|rest| rest.split_once(':'))
                .and_then(|(n, _)| n.parse::<usize>().ok())
                .unwrap_or(usize::MAX)
        });
        (errors, uncommented)
    }

    /// Every commented example of `config.toml.example` keeps its meaning when it is uncommented
    /// where it stands (#3042).
    ///
    /// The file tells users to remove the leading `# ` of the lines they want, and a TOML line
    /// belongs to the header above it. Before #3040, a top-level key written after `[window]`
    /// landed in `[window]` and was dropped without a word, two `[file_operations]` headers and
    /// several `command =` alternatives made the file unreadable, and prose such as
    /// `tray = true stores the window ...` looked like a key line. The tests above read the file
    /// as shipped (every example still commented), so none of them saw any of this.
    ///
    /// What this cannot see: a table whose keys are free (`[keybindings]` and its subtables,
    /// `[mouse_gestures.bindings]`, `[file_colors.light]` and the like) keeps any key, so a key
    /// that lands there by mistake is not reported. The spelling of those keys is checked by
    /// `example_keybindings_resolve_to_real_commands` (keyboard/binding.rs) and the
    /// `[file_colors]` example tests (itemviews/file_colors.rs). Nor is a key that `AppConfig`
    /// reads but never writes back told apart from an unknown one: a value that
    /// `skip_serializing_if` leaves out (`cascade = false` in `registered_folders`) would be
    /// reported as misplaced, so an example of one of those needs a value that is written back, or
    /// a change here. (`client_secret` of `[google_drive]` / `[box]` is written back while it is
    /// `Some`, so it is not such a case.)
    ///
    /// No line is excluded (the rule of `tests/user_docs_test.rs`): every commented line that
    /// starts like a key line is either taken as a key or reported. The count of the two keeps
    /// that true when the code changes.
    #[test]
    fn test_config_example_examples_land_in_their_tables_when_uncommented() {
        let example = include_str!("../../config.toml.example");
        let (errors, uncommented) = check_example_placement(example);
        assert!(
            errors.is_empty(),
            "config.toml.example changes meaning when its examples are uncommented:\n{}",
            errors.join("\n")
        );
        assert_eq!(
            uncommented.commented_keys_taken, uncommented.commented_key_lines,
            "a commented key line was neither checked nor reported"
        );
        // 170 when this was written. A much smaller number means the detection stopped seeing
        // the examples (the comment style changed), and the assertions above pass vacuously.
        assert!(
            uncommented.commented_key_lines >= 150,
            "only {} commented key lines were found in config.toml.example",
            uncommented.commented_key_lines
        );
    }

    /// The detector of [`check_example_placement`] is measured on its own, so that a check that
    /// silently stopped reporting cannot keep the test above green (#3042).
    fn placement_errors(example: &str) -> Vec<String> {
        check_example_placement(example).0
    }

    #[test]
    fn placement_check_reports_top_level_key_after_header() {
        let errors = placement_errors(
            "version = 2\n[box]\n# registered_folders = [\n#     { path = 'D:\\x' },\n# ]\n",
        );
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with("L3: registered_folders lands in [box]")),
            "{errors:?}"
        );
        // Before the first header it is kept.
        let errors = placement_errors("version = 2\n# keyboard_layout = \"us\"\n[box]\n");
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn placement_check_reports_duplicate_header() {
        let errors = placement_errors(
            "version = 2\n# [file_operations]\n# verify_after_copy = true\n\n# [file_operations]\n# parallel_transfers = true\n",
        );
        assert!(
            errors
                .iter()
                .any(|e| e
                    .starts_with("L5: [file_operations] is opened a second time (first at L2)")),
            "{errors:?}"
        );
    }

    #[test]
    fn placement_check_requires_announced_alternatives() {
        let body = "# [viewer]\n# command = \"notepad.exe\"\n# command = \"wordpad.exe\"\n";
        let errors = placement_errors(&format!("version = 2\n# --- Viewer ---\n{body}"));
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with("L5: command is written again in [viewer] (first at L4)")),
            "{errors:?}"
        );
        let announced = format!(
            "version = 2\n# --- Viewer ---\n# The two command lines below are alternatives.\n{body}"
        );
        assert!(placement_errors(&announced).is_empty());
        // The number in the announcement has to match: a third line added later is reported.
        let three = format!("{announced}# command = \"code.exe\"\n");
        assert!(!placement_errors(&three).is_empty());
    }

    #[test]
    fn placement_check_reports_key_shaped_prose() {
        let example = "version = 2\n# [resident]\n# tray = true stores the window in the tray\n";
        let (errors, uncommented) = check_example_placement(example);
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with("L3: starts like a key line but is not valid TOML")),
            "{errors:?}"
        );
        // Reported, not taken: the count of the main test tells the two apart.
        assert_eq!(uncommented.commented_key_lines, 1);
        assert_eq!(uncommented.commented_keys_taken, 0);

        // A dotted key cannot be placed by this check, so it is reported rather than passed.
        let errors = placement_errors("version = 2\n# [file_colors]\n# light.txt = \"#000000\"\n");
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with("L3: starts like a key line")),
            "{errors:?}"
        );
    }

    #[test]
    fn placement_check_reports_key_in_wrong_array_element() {
        let errors = placement_errors(
            "version = 2\n# [[open_rules]]\n# patterns = \"*.md\"\n# command = \"x.exe\"\n# registered_folders = []\n",
        );
        assert_eq!(
            errors,
            [
                "L5: registered_folders lands in [open_rules] when uncommented, and AppConfig does \
              not keep it there (a top-level key must come before the first header)"
            ],
        );
    }

    #[test]
    fn placement_check_reads_the_whole_file_too() {
        // Each table reads on its own, but together `theme` is defined twice.
        let errors = placement_errors(
            "version = 2\n# theme = { mode = \"dark\" }\n# [theme]\n# mode = \"light\"\n",
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].starts_with("the file with every example uncommented cannot be read"),
            "{errors:?}"
        );
    }

    /// Checks that registered_folders is written out together as an array of inline tables and
    /// does not become an array of tables (`[[registered_folders]]`).
    #[test]
    fn test_registered_folders_serialized_as_inline_array() {
        use crate::domain::config::RegisteredFolder;

        let mut config = AppConfig::default();
        let mut labeled = RegisteredFolder::new("C:\\Users\\user\\Documents".to_string());
        labeled.label = Some("ドキュメント".to_string());
        config.registered_folders = Some(vec![
            labeled,
            RegisteredFolder::new("D:\\Archive".to_string()),
        ]);

        let content = serialize_config(&config).expect("serialization failed");

        // It does not take the array-of-tables form.
        assert!(
            !content.contains("[[registered_folders]]"),
            "it was output in the array-of-tables form: {content}"
        );
        // It is written together as an inline array.
        assert!(
            content.contains("registered_folders = ["),
            "it was not output as an inline array: {content}"
        );
        assert!(
            content.contains("{ path = 'C:\\Users\\user\\Documents', label = \"ドキュメント\" }")
        );
        assert!(content.contains("{ path = 'D:\\Archive' }"));
    }

    /// #1359: only the entry with cascade=true has `cascade = true` in its inline table, and the
    /// key does not appear for the entry with false.
    #[test]
    fn test_registered_folders_cascade_serialized_only_when_true() {
        use crate::domain::config::RegisteredFolder;

        let mut config = AppConfig::default();
        let mut cascading = RegisteredFolder::new("C:\\Cascade".to_string());
        cascading.cascade = true;
        config.registered_folders = Some(vec![
            cascading,
            RegisteredFolder::new("D:\\Plain".to_string()),
        ]);

        let content = serialize_config(&config).expect("serialization failed");

        assert!(
            content.contains("{ path = 'C:\\Cascade', cascade = true }"),
            "cascade = true did not appear: {content}"
        );
        assert!(content.contains("{ path = 'D:\\Plain' }"));
        assert_eq!(content.matches("cascade").count(), 1, "{content}");
    }

    /// Reloads a file saved in the new format (inline array) and checks that the content round-
    /// trips.
    #[test]
    fn test_registered_folders_inline_roundtrip() {
        use crate::domain::config::RegisteredFolder;

        let (_temp_file, repo) = setup_temp_config();
        let mut config = AppConfig::default();
        let mut labeled = RegisteredFolder::new("C:\\Projects".to_string());
        labeled.label = Some("Proj".to_string());
        config.registered_folders = Some(vec![
            labeled,
            RegisteredFolder::new("https://contoso.sharepoint.com/Shared%20Documents".to_string()),
        ]);
        repo.save(&config).expect("save failed");

        let loaded = repo.load();
        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].path, "C:\\Projects");
        assert_eq!(folders[0].label, Some("Proj".to_string()));
        assert_eq!(
            folders[1].path,
            "https://contoso.sharepoint.com/Shared%20Documents"
        );
        assert_eq!(folders[1].label, None);
    }

    /// Checks that a settings file in the old format (`[[registered_folders]]` array of tables)
    /// can also be loaded, for backward compatibility.
    #[test]
    fn test_load_legacy_table_array_format() {
        let (_temp_file, repo) = setup_temp_config();
        let legacy_toml = "\
version = 1

[window]
x = 100
y = 100
width = 1024
height = 768
is_maximized = false
is_dual_pane = false
show_tree_view = true

[[registered_folders]]
path = 'C:\\Old\\Path'
label = \"旧\"

[[registered_folders]]
path = 'D:\\Another'
";
        fs::write(_temp_file.path(), legacy_toml).expect("failed to write the test TOML");

        let config = repo.load();
        let folders = config
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].path, "C:\\Old\\Path");
        assert_eq!(folders[0].label, Some("旧".to_string()));
        assert_eq!(folders[1].path, "D:\\Another");
        assert_eq!(folders[1].label, None);
    }

    /// Checks that the current version is always written on save and that it round-trips through
    /// a reload.
    #[test]
    fn test_save_writes_current_version() {
        let (_temp_file, repo) = setup_temp_config();
        // Even if passed with version=0, it is updated to the current version on save.
        let config = AppConfig::default();
        assert_eq!(config.version, 0);
        repo.save(&config).expect("failed to save the settings");

        let content = fs::read_to_string(_temp_file.path()).expect("read failed");
        assert!(
            content.contains(&format!(
                "version = {}",
                crate::domain::config::CURRENT_CONFIG_VERSION
            )),
            "the saved content must include the current version: {content}"
        );

        let loaded = repo.load();
        assert_eq!(
            loaded.version,
            crate::domain::config::CURRENT_CONFIG_VERSION
        );
    }

    /// An integration test that reproduces the write path of the completion handler of the
    /// subtree bulk apply (#485) in full with the real `ConfigRepository` (the
    /// `load` = `toml::Value::try_into` route + `save`). Resolve the effective settings of the
    /// start folder → apply with full replacement to the group of descendant URLs → save →
    /// reload, guaranteeing that the descendant entries are restored correctly even after a
    /// round trip through the real file (it verifies a real route, separate from the domain-only
    /// `toml::to_string` round trip).
    #[test]
    fn test_apply_view_props_subtree_roundtrip_via_repository() {
        use crate::domain::config::ViewProperties;
        use std::collections::BTreeMap;

        let (_temp_file, repo) = setup_temp_config();

        // Set a sort (size descending) only on the start folder and save.
        let start = "file:///C:/tmp/vp485";
        let mut config = AppConfig::default();
        config.set_folder_sort(start.to_string(), "size".to_string(), true, Vec::new());
        repo.save(&config).expect("initial save failed");

        // Equivalent to the completion handler: real load → snapshot the effective settings of
        // the start folder.
        let loaded = repo.load();
        let snapshot = loaded.resolved_view_properties(start);
        assert_eq!(snapshot.sort_role, Some("size".to_string()));
        assert_eq!(snapshot.sort_descending, Some(true));

        // Apply with full replacement to the group of descendant URLs the scan collected (some
        // have their own existing settings).
        let descendants = [
            "file:///C:/tmp/vp485/sub1",
            "file:///C:/tmp/vp485/sub1/deep",
            "file:///C:/tmp/vp485/sub2",
        ];
        let mut config = loaded;
        // sub1 has other settings beforehand (name ascending + column width) → they disappear
        // with the full replacement.
        config
            .folder_views
            .get_or_insert_with(BTreeMap::new)
            .insert(
                "file:///C:/tmp/vp485/sub1".to_string(),
                ViewProperties {
                    sort_role: Some("name".to_string()),
                    sort_descending: Some(false),
                    column_widths: Some(BTreeMap::from([("name".to_string(), 250)])),
                    ..Default::default()
                },
            );
        for url in descendants {
            config.apply_view_properties_to(url.to_string(), &snapshot);
        }
        repo.save(&config).expect("save after applying failed");

        // After the reload, the descendants are aligned to the snapshot (size descending) and
        // the old sub1 settings are gone.
        let reloaded = repo.load();
        for url in descendants {
            assert_eq!(
                reloaded.resolved_sort(url),
                Some(("size".to_string(), true, Vec::new())),
                "descendant {url} should be aligned to size descending"
            );
            let entry = reloaded
                .folder_view(url)
                .expect("the descendant entry should exist");
            assert_eq!(entry, &snapshot, "the whole entry matches the snapshot");
        }
        // The old column width of sub1 is gone through the full replacement.
        assert_eq!(
            reloaded
                .folder_view("file:///C:/tmp/vp485/sub1")
                .and_then(|e| e.column_widths.as_ref()),
            None,
            "the old column_widths of the descendant disappear through the full replacement"
        );
        // The start folder itself has not been touched (applied to the descendants only).
        assert_eq!(
            reloaded.resolved_sort(start),
            Some(("size".to_string(), true, Vec::new()))
        );
    }
}
