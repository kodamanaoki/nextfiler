//! The holding and load state of the migemo dictionary (#864).
//!
//! The dictionary is **read on a worker thread**. In measurement a dictionary of 2.6MB / 89,177
//! entries took 180ms (debug build), and it grows further if the user puts it on a network drive.
//! Waiting on the UI thread would freeze the first key input (the same type as #1198, where
//! `Path::exists()` blocked SMB for 47 seconds).
//!
//! Until the load finishes, incremental search works with the conventional ASCII prefix match, and
//! migemo takes effect from the moment it finishes. No screen is shown that waits for "still
//! loading" — the value of incremental search is that it reacts the instant a key is pressed, so
//! rather than making the user wait, it goes through with the conventional behavior.

use crate::application::migemo::MigemoDictionary;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// The load state of the dictionary. Also used for the display of the settings dialog.
#[derive(Debug, Clone)]
pub enum MigemoStatus {
    /// Disabled in the settings, or the dictionary path is unset.
    Disabled,
    /// Loading.
    Loading,
    /// Usable. The `usize` is the number of registered readings.
    Ready(usize),
    /// The load failed. Holds the reason, resolved when the settings dialog draws it.
    Failed(crate::domain::error::ErrorDetail),
}

/// A dictionary slot with a generation.
///
/// Changing the path in the settings dialog redoes the load. So that an old load that completes
/// later does not overwrite, the generation is advanced for every request and a write is made
/// **only when it is the latest**. Without a generation, with "the last writer wins", switching in
/// the order slow dictionary → fast dictionary would leave a mismatch where the display is the new
/// dictionary but the content is the old one.
#[derive(Debug)]
struct Slot {
    generation: u64,
    /// The path of the dictionary currently being loaded (about to be loaded). `None` for disabled
    /// or unset. The settings dialog is often OK'd without changing the content, so this avoids
    /// re-reading the same dictionary.
    source: Option<PathBuf>,
    status: MigemoStatus,
    dictionary: Option<Arc<MigemoDictionary>>,
}

impl Default for Slot {
    fn default() -> Self {
        Self {
            generation: 0,
            source: None,
            status: MigemoStatus::Disabled,
            dictionary: None,
        }
    }
}

/// The holder of the migemo dictionary. `UIState` holds exactly one.
#[derive(Debug, Clone, Default)]
pub struct MigemoState {
    slot: Arc<RwLock<Slot>>,
    /// The main window to tell when the load completes. `HWND` is not `Send`, so it is held as an
    /// `isize` and rebuilt right before posting (the same style as the IPC / update check of
    /// `main.rs`).
    ///
    /// `apply_config` at startup runs before the window is created, so the target is filled in
    /// later by [`set_notify_target`](Self::set_notify_target). If the load finishes before that,
    /// no notification is sent, but at that point nobody can have started a search yet.
    notify_target: Arc<RwLock<Option<isize>>>,
}

impl MigemoState {
    /// Applies the settings.
    ///
    /// If enabled and a path exists, it starts the load; otherwise it makes the status
    /// [`MigemoStatus::Disabled`]. Called at startup and when the settings are saved in the
    /// settings dialog (`AppMessage::SettingsChanged`).
    ///
    /// It does not re-read even if called while pointing at the same dictionary — the settings
    /// dialog is OK'd even for changes unrelated to migemo, so re-reading several MB each time
    /// would be wasteful. However, **it re-reads if the last attempt failed** (a user who put the
    /// dictionary back and pressed OK must be able to retry without changing the settings).
    pub fn apply_config(&self, enabled: bool, dict_path: Option<&Path>) {
        let requested = match (enabled, dict_path) {
            (true, Some(path)) if !path.as_os_str().is_empty() => Some(path.to_path_buf()),
            _ => None,
        };

        let Some(path) = requested else {
            self.replace(|slot| {
                slot.generation += 1;
                slot.source = None;
                slot.status = MigemoStatus::Disabled;
                slot.dictionary = None;
            });
            return;
        };

        let generation = self.replace(|slot| {
            let unchanged = slot.source.as_deref() == Some(path.as_path())
                && !matches!(slot.status, MigemoStatus::Failed(_));
            if unchanged {
                return None;
            }
            slot.generation += 1;
            slot.source = Some(path.clone());
            slot.status = MigemoStatus::Loading;
            slot.dictionary = None;
            Some(slot.generation)
        });

        if let Some(generation) = generation {
            self.spawn_load(path, generation);
        }
    }

    /// Settles the notification target for the load completion (`WM_CREATE`).
    pub fn set_notify_target(&self, hwnd: windows::Win32::Foundation::HWND) {
        if let Ok(mut target) = self.notify_target.write() {
            *target = Some(hwnd.0 as isize);
        }
    }

    /// The usable dictionary. `None` before loading, on failure, and when disabled.
    ///
    /// It returns a clone of the `Arc`, so the caller can mutably borrow the other fields of
    /// `UIState` at the same time (updating the search query and looking up the dictionary happen
    /// inside the same `state.ui`).
    pub fn dictionary(&self) -> Option<Arc<MigemoDictionary>> {
        self.slot.read().ok()?.dictionary.clone()
    }

    /// The load state.
    pub fn status(&self) -> MigemoStatus {
        self.slot
            .read()
            .map(|slot| slot.status.clone())
            .unwrap_or(MigemoStatus::Disabled)
    }

    /// Reads the dictionary file on a worker thread.
    ///
    /// `thread::spawn` panics if creation fails. This is called from the UI thread (applying the
    /// settings), so the whole process would go down, hence it is received with a `Builder`. If
    /// the thread cannot be started, migemo is given up (incremental search itself keeps working
    /// with the conventional behavior).
    fn spawn_load(&self, path: PathBuf, generation: u64) {
        let slot = Arc::clone(&self.slot);
        let notify_target = Arc::clone(&self.notify_target);
        let spawned = std::thread::Builder::new()
            .name("nf-migemo-dict".to_string())
            .spawn(move || {
                let loaded = crate::infrastructure::migemo_dict_loader::load(&path);

                let ready = {
                    let Ok(mut slot) = slot.write() else {
                        return;
                    };
                    if slot.generation != generation {
                        // A newer load was requested afterwards. This result is discarded.
                        return;
                    }
                    match loaded {
                        Ok(dict) => {
                            slot.status = MigemoStatus::Ready(dict.len());
                            slot.dictionary = Some(Arc::new(dict));
                            true
                        }
                        Err(err) => {
                            log::warn!("migemo dictionary load failed: {err}");
                            slot.status = MigemoStatus::Failed(err.as_detail());
                            slot.dictionary = None;
                            false
                        }
                    }
                };

                // If the dictionary arrives during a search, have the search redone on the spot
                // (#864). The load can take several hundred ms, and a user who finished typing
                // during that time would be left waiting with "I typed but nothing happens". Post
                // **after releasing the lock**.
                if ready
                    && let Ok(target) = notify_target.read()
                    && let Some(hwnd_val) = *target
                {
                    let hwnd =
                        windows::Win32::Foundation::HWND(hwnd_val as *mut std::ffi::c_void);
                    crate::presentation::windows::main_window::app_message::post_app_message(
                        hwnd,
                        crate::presentation::windows::main_window::app_message::AppMessage::MigemoDictionaryLoaded,
                    );
                }
            })
            .is_ok();

        if !spawned {
            self.replace(|slot| {
                if slot.generation == generation {
                    slot.status = MigemoStatus::Failed(crate::domain::error::ErrorDetail::key(
                        "error-detail-migemo-loader-start-failed",
                    ));
                }
            });
        }
    }

    /// Sets an already-loaded dictionary directly (for tests).
    ///
    /// The load route itself is covered by the tests of [`apply_config`](Self::apply_config). The
    /// wiring tests on the incremental search side want to see only "what happens when there is a
    /// dictionary", so an entry is provided that can set it without going through a temporary
    /// file and waiting for the worker thread.
    #[cfg(test)]
    pub(crate) fn set_dictionary_for_test(&self, dict: MigemoDictionary) {
        if let Ok(mut slot) = self.slot.write() {
            slot.generation += 1;
            slot.status = MigemoStatus::Ready(dict.len());
            slot.dictionary = Some(Arc::new(dict));
        }
    }

    /// Creates the loading state (for tests).
    ///
    /// The real [`apply_config`](Self::apply_config) wakes the worker and settles right away, so
    /// reproducing the route "start typing while loading" needs an entry that can place only the
    /// state.
    #[cfg(test)]
    pub(crate) fn set_loading_for_test(&self) {
        if let Ok(mut slot) = self.slot.write() {
            slot.generation += 1;
            slot.status = MigemoStatus::Loading;
            slot.dictionary = None;
        }
    }

    /// The path of the dictionary being loaded (for tests).
    #[cfg(test)]
    fn source(&self) -> Option<PathBuf> {
        self.slot.read().ok()?.source.clone()
    }

    fn replace<R>(&self, f: impl FnOnce(&mut Slot) -> R) -> R
    where
        R: Default,
    {
        match self.slot.write() {
            Ok(mut slot) => f(&mut slot),
            Err(_) => R::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::temp_files::TempFile;

    fn write_dict(contents: &str) -> TempFile {
        TempFile::with_contents("migemo-dict.txt", contents)
    }

    /// The load runs on a worker thread, so the observation point is the state itself rather than
    /// a fixed sleep (the pattern of #1076 / #1143).
    fn wait_until_settled(state: &MigemoState) -> MigemoStatus {
        for _ in 0..600 {
            match state.status() {
                MigemoStatus::Loading => std::thread::sleep(std::time::Duration::from_millis(5)),
                settled => return settled,
            }
        }
        panic!("the load does not finish");
    }

    #[test]
    fn loads_dictionary_in_the_background() {
        let file = write_dict("けっさん\t決算\n");
        let state = MigemoState::default();
        assert!(matches!(state.status(), MigemoStatus::Disabled));
        assert!(state.dictionary().is_none());

        state.apply_config(true, Some(file.path()));

        assert!(
            matches!(wait_until_settled(&state), MigemoStatus::Ready(1)),
            "it is loaded as a dictionary with 1 reading"
        );
        assert!(state.dictionary().is_some());
    }

    #[test]
    fn disabled_config_clears_the_dictionary() {
        let file = write_dict("けっさん\t決算\n");
        let state = MigemoState::default();
        state.apply_config(true, Some(file.path()));
        wait_until_settled(&state);
        assert!(state.dictionary().is_some(), "premise: it is loaded");

        state.apply_config(false, Some(file.path()));

        assert!(matches!(state.status(), MigemoStatus::Disabled));
        assert!(
            state.dictionary().is_none(),
            "disabling releases the dictionary (it must not keep hitting while looking disabled)"
        );
    }

    #[test]
    fn empty_path_is_disabled() {
        let state = MigemoState::default();
        state.apply_config(true, Some(Path::new("")));
        assert!(matches!(state.status(), MigemoStatus::Disabled));
    }

    #[test]
    fn missing_path_is_disabled() {
        let state = MigemoState::default();
        state.apply_config(true, None);
        assert!(matches!(state.status(), MigemoStatus::Disabled));
    }

    #[test]
    fn reports_failure_for_unreadable_dictionary() {
        let state = MigemoState::default();
        state.apply_config(true, Some(Path::new("C:\\nonexistent\\migemo-dict")));

        assert!(
            matches!(wait_until_settled(&state), MigemoStatus::Failed(_)),
            "an unreadable dictionary stays a failure (silently disabling it would hide the cause)"
        );
        assert!(state.dictionary().is_none());
    }

    #[test]
    fn unchanged_path_is_not_reloaded() {
        // The settings dialog is OK'd even for changes unrelated to migemo. It does not re-read
        // even if called with the same dictionary (re-reading would go back to `Loading`, and
        // migemo would not work in the meantime).
        let file = write_dict("けっさん\t決算\n");
        let state = MigemoState::default();
        state.apply_config(true, Some(file.path()));
        wait_until_settled(&state);
        let dict = state.dictionary().expect("premise: it is loaded");

        state.apply_config(true, Some(file.path()));

        assert!(
            matches!(state.status(), MigemoStatus::Ready(_)),
            "it did not go back to `Loading`"
        );
        assert!(
            Arc::ptr_eq(&dict, &state.dictionary().unwrap()),
            "it keeps using the same dictionary entity (it did not re-read)"
        );
    }

    #[test]
    fn failed_load_is_retried_on_the_same_path() {
        // A user who put the dictionary back and pressed OK in the settings dialog must be able
        // to retry without changing the path.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("migemo-dict");

        let state = MigemoState::default();
        state.apply_config(true, Some(&path));
        assert!(
            matches!(wait_until_settled(&state), MigemoStatus::Failed(_)),
            "premise: it failed because there is no dictionary yet"
        );

        std::fs::write(&path, "けっさん\t決算\n").expect("write");
        state.apply_config(true, Some(&path));

        assert!(
            matches!(wait_until_settled(&state), MigemoStatus::Ready(1)),
            "even with the same path, it re-reads after a failure"
        );
    }

    #[test]
    fn disabling_clears_the_source_so_reenabling_reloads() {
        let file = write_dict("けっさん\t決算\n");
        let state = MigemoState::default();
        state.apply_config(true, Some(file.path()));
        wait_until_settled(&state);

        state.apply_config(false, Some(file.path()));
        assert_eq!(state.source(), None, "disabling releases the load source");

        state.apply_config(true, Some(file.path()));
        assert!(
            matches!(wait_until_settled(&state), MigemoStatus::Ready(1)),
            "enabling it again re-reads"
        );
    }

    #[test]
    fn newer_request_wins_over_older_one() {
        // Even if an old load completes later, it does not overwrite the result of the newer
        // request.
        let old = write_dict("あ\t亜\nい\t以\n");
        let new = write_dict("けっさん\t決算\n");

        let state = MigemoState::default();
        state.apply_config(true, Some(old.path()));
        state.apply_config(true, Some(new.path()));

        let settled = wait_until_settled(&state);
        assert!(
            matches!(settled, MigemoStatus::Ready(1)),
            "the dictionary with 1 reading, requested later, remains: {settled:?}"
        );
    }
}
