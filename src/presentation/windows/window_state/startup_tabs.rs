//! Decides the place each pane opens first at startup (#1472).
//!
//! The job of this module is to reduce the 3 modes ([`StartupLocation`]) — "restore the previous
//! session / a fixed folder / Home" — to **one tab list**, and [`WindowState::new`] only hands
//! the result to the `Pane`. The decision is pulled out here because building the panes at
//! startup requires both an HWND and an FS (i.e. it cannot be run on its own), whereas "where to
//! open" is a pure decision made from the config alone — only on this side can a mutation check
//! break the mode branches.
//!
//! [`StartupLocation`]: crate::domain::config::StartupLocation
//! [`WindowState::new`]: super::WindowState::new

use std::path::{Path, PathBuf};

use crate::domain::config::{AppConfig, StartupLocation};
use crate::domain::virtual_path::{VirtualPath, is_pseudo_root_path};
use crate::presentation::windows::window_state::tab::TabAttributes;

/// Which tab list to start with when a window is built (#798).
///
/// The first window is decided from the config ([`startup_tabs`]), but for the second and later
/// ones, as with "one more window at the current location" or argv `--new-window <path>`, **the
/// place to open is decided beforehand**. If the latter were sent to the config's decision, in
/// restore mode the tab list of the previous session would be duplicated into the new window too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowOpen {
    /// Follows the config's startup decision ([`startup_tabs`]). The first window of the process.
    Startup,
    /// Opens the left pane with this tab list. The right pane is built by the config's decision
    /// (`Right` of [`startup_tabs`]) only when `config.window.is_dual_pane` is set.
    Tabs(StartupTabs),
}

/// The destination when the place to open is not decided. It is also the default when the
/// restored path does not exist (the behavior from before #1472, and a fixed folder that does not
/// exist falls back here too).
pub const FALLBACK_START_PATH: &str = "C:\\";

/// Which pane's tabs to decide. Only restore mode reads the material that differs between left
/// and right (`left_*` / `right_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneSide {
    Left,
    Right,
}

/// The startup tab list of one pane. `tabs` has **at least one entry, always**.
///
/// The tab sets of #1396 are read in the same form ([`saved_tabs`]; applying them at run time is
/// `TabSetController::apply`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupTabs {
    pub tabs: Vec<StartupTab>,
    pub active_index: usize,
}

/// One tab of [`StartupTabs`]. A pair of the place and the per-tab attributes (the lock of #1395,
/// etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupTab {
    pub path: VirtualPath,
    pub attrs: TabAttributes,
    /// The tab came from a `--new-window` argument whose kind is unknown (#3153); its first
    /// listing asks the FS whether it is a file and opens the parent with the file focused instead
    /// (`NavigationRequest::file_opens_parent`). Every other entry point (restore, tab sets, "new
    /// window here") leaves it false.
    pub file_opens_parent: bool,
}

impl StartupTab {
    /// A tab with no attributes (unlocked). The entry points other than restore ("New Window",
    /// argv, IPC) never carry a lock — it is a state specific to that tab and is not carried over
    /// when reopening. A `--new-window` argument goes through [`argument`](Self::argument), which
    /// is this plus the file mark (#3153).
    pub fn unlocked(path: VirtualPath) -> Self {
        Self {
            path,
            attrs: TabAttributes::default(),
            file_opens_parent: false,
        }
    }

    /// A tab for a `--new-window` argument (unlocked). `kind_unknown` is
    /// `single_instance::new_window_arg_kind_unknown` (#3153).
    pub fn argument(path: VirtualPath, kind_unknown: bool) -> Self {
        Self {
            file_opens_parent: kind_unknown,
            ..Self::unlocked(path)
        }
    }
}

impl StartupTabs {
    /// A single tab (unlocked). A fixed folder and Home take this form.
    pub fn single(path: VirtualPath) -> Self {
        Self {
            tabs: vec![StartupTab::unlocked(path)],
            active_index: 0,
        }
    }
}

/// Decides the tab list the pane `side` opens at startup.
///
/// `exists` is the existence probe for physical paths. Do not call `Path::exists()` directly —
/// if the last exit was on a network drive, `CreateFileW` does not return for tens of seconds and
/// the app hangs until the window appears (#1198; production uses
/// `presentation::utils::path_probably_exists`). The probe is passed as an argument also so that
/// this decision can be measured without touching the file system.
///
/// The archive resolution of a fixed folder is **not done** here. "Is it an archive file as a
/// real entity" can only be answered by the router, and the router is available only after the
/// panes are built, so it is separated as [`resolve_startup_folder`] (the same split as argv's
/// `classify_paths` and `virtual_path_from_arg`).
pub fn startup_tabs(
    config: &AppConfig,
    side: PaneSide,
    exists: &dyn Fn(&Path) -> bool,
) -> StartupTabs {
    match config.startup_location() {
        // The spelling is taken from [`HomeController::home_path`]. Switching to the Home view is
        // decided by a match in `HomeController::is_home`, so rebuilding the same form here would
        // diverge, on the day the representation changes, in a way where the file list shows
        // **only when starting at Home**.
        StartupLocation::Home => StartupTabs::single(super::HomeController::home_path()),
        // A fixed folder opens the same place in both panes. For a user who turned off restore
        // with dual pane, "the specified place in 2 tabs" is closer to the meaning of the
        // specification than only the right one becoming `C:\`.
        StartupLocation::Folder(folder) => StartupTabs::single(guarded_start_path(folder, exists)),
        StartupLocation::Restore => restore_tabs(config, side, exists),
    }
}

/// Reinterprets a fixed folder (free input by the user) with the "enter that place" rule (#1212).
///
/// It goes through [`VirtualPath::from_physical_entering_archives`], the same as Enter in the
/// address bar, so `C:\work\src.zip` becomes **the root of the archive contents**. It is not the
/// argv-oriented `from_physical_resolving_archives` (which does not split the end = "open the
/// parent and select that one item") because this is a specification of "the place to open".
///
/// The targets are only a [`VirtualPath::Physical`] that is not a pseudo root. Cloud, connection
/// file systems, `tag://` and the like have no physical path components to begin with.
/// `is_archive_file` applies a cut-off by extension before asking about the real entity
/// ([`VirtualPath::from_physical_entering_archives`]), so a plain folder specification adds no
/// I/O.
pub fn resolve_startup_folder(
    path: VirtualPath,
    is_archive_file: impl Fn(&VirtualPath) -> bool,
) -> VirtualPath {
    match path {
        VirtualPath::Physical(p) if !is_pseudo_root_path(&p) => {
            VirtualPath::from_physical_entering_archives(p, is_archive_file)
        }
        other => other,
    }
}

/// Restores the previous session (the default = the behavior from before #1472).
///
/// If `*_tabs` exists it opens that, otherwise `*_pane_path`, and if that is missing too,
/// [`FALLBACK_START_PATH`]. **The tab list is not checked for existence** — the saving side
/// (`layout_controller::filter_local_tabs`) writes only "places that can be opened as they are,
/// with no sign-in or connection", and probing every tab here would slow down startup.
fn restore_tabs(config: &AppConfig, side: PaneSide, exists: &dyn Fn(&Path) -> bool) -> StartupTabs {
    let window = &config.window;
    let (tabs, active_index, pane_path, locked_tabs) = match side {
        PaneSide::Left => (
            &window.left_tabs,
            window.left_active_tab_index,
            &window.left_pane_path,
            &window.left_locked_tabs,
        ),
        PaneSide::Right => (
            &window.right_tabs,
            window.right_active_tab_index,
            &window.right_pane_path,
            &window.right_locked_tabs,
        ),
    };

    if let Some(tabs) = tabs
        && let Some(saved) = saved_tabs(
            tabs,
            locked_tabs.as_deref().unwrap_or_default(),
            active_index,
        )
    {
        return saved;
    }

    StartupTabs::single(match pane_path {
        Some(path) => guarded_start_path(path, exists),
        None => VirtualPath::from_string(FALLBACK_START_PATH),
    })
}

/// Builds a saved tab list (path strings, lock indexes, active index) into [`StartupTabs`].
/// `None` if there is not a single tab.
///
/// The single place for the startup restore (the `left_tabs` family) and the tab sets (#1396,
/// `tab_sets.toml`) to read with **the same rules**. Both are files that can be hand-edited, so
/// a broken index must not panic:
///
/// - A lock index (#1395) that is out of range is ignored — even if a stale value remains from
///   when the number of tabs changed after saving, it does not spill over to other tabs.
/// - An active index that is out of range falls to 0 (both for hand edits and for the case where
///   tabs decreased because of the narrowing at save time).
///
/// **Existence is not checked** (the same reason as the doc of [`restore_tabs`]; the saving side
/// has narrowed by the criterion of `filter_local_tabs`).
pub fn saved_tabs(
    paths: &[String],
    locked: &[usize],
    active_index: Option<usize>,
) -> Option<StartupTabs> {
    if paths.is_empty() {
        return None;
    }
    let mut tabs: Vec<StartupTab> = paths
        .iter()
        .map(|p| StartupTab::unlocked(VirtualPath::from_string(p)))
        .collect();
    for &i in locked {
        if let Some(tab) = tabs.get_mut(i) {
            tab.attrs.locked = true;
        }
    }
    let active_index = active_index.filter(|&i| i < tabs.len()).unwrap_or(0);
    Some(StartupTabs { tabs, active_index })
}

/// Falls back from a physical path that does not exist to [`FALLBACK_START_PATH`].
///
/// The probe is applied to **physical paths that are not pseudo roots only**. `drives://` and
/// `tag://{id}` have no real entity on the file system, so probing them always answers "does not
/// exist" — unless they are passed through, a place that should be specifiable turns into `C:\`
/// on every startup.
fn guarded_start_path(raw: &str, exists: &dyn Fn(&Path) -> bool) -> VirtualPath {
    let path = VirtualPath::from_string(raw);
    match &path {
        VirtualPath::Physical(p) if !is_pseudo_root_path(p) && !exists(p) => {
            VirtualPath::Physical(PathBuf::from(FALLBACK_START_PATH))
        }
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{
        STARTUP_LOCATION_FOLDER, STARTUP_LOCATION_HOME, STARTUP_LOCATION_RESTORE, WindowConfig,
    };
    use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;

    /// A probe that answers "exists" whatever it is given. For cases where the existence cut-off
    /// is not the point.
    fn all_exist(_: &Path) -> bool {
        true
    }

    /// A probe that answers "does not exist" whatever it is given.
    fn none_exist(_: &Path) -> bool {
        false
    }

    fn config_with(window: WindowConfig) -> AppConfig {
        AppConfig {
            window,
            ..Default::default()
        }
    }

    /// A config in the state where the previous session remains (2 tabs on each of left and
    /// right).
    fn restored_session() -> WindowConfig {
        WindowConfig {
            left_tabs: Some(vec!["C:\\left-a".to_string(), "C:\\left-b".to_string()]),
            left_active_tab_index: Some(1),
            left_pane_path: Some("C:\\left-a".to_string()),
            right_tabs: Some(vec!["D:\\right-a".to_string()]),
            right_active_tab_index: Some(0),
            right_pane_path: Some("D:\\right-a".to_string()),
            is_dual_pane: true,
            ..Default::default()
        }
    }

    fn physical(path: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(path))
    }

    /// An unlocked `StartupTab`. Thinly wraps the existing `physical(...)` comparison into a
    /// `StartupTab`.
    fn unlocked_tab(path: &str) -> StartupTab {
        StartupTab::unlocked(physical(path))
    }

    /// The default (unset) restores the previous session = exactly the same destination as before
    /// #1472.
    #[test]
    fn restores_the_previous_session_by_default() {
        let config = config_with(restored_session());

        let left = startup_tabs(&config, PaneSide::Left, &all_exist);
        assert_eq!(
            left.tabs,
            vec![unlocked_tab("C:\\left-a"), unlocked_tab("C:\\left-b")]
        );
        assert_eq!(left.active_index, 1);

        let right = startup_tabs(&config, PaneSide::Right, &all_exist);
        assert_eq!(right.tabs, vec![unlocked_tab("D:\\right-a")]);
        assert_eq!(right.active_index, 0);
    }

    /// Without tabs it falls to `*_pane_path`, and without that to `C:\` (as before).
    #[test]
    fn restore_falls_back_to_the_pane_path_then_to_the_default_drive() {
        let config = config_with(WindowConfig {
            left_pane_path: Some("C:\\only-pane-path".to_string()),
            right_pane_path: None,
            ..Default::default()
        });

        assert_eq!(
            startup_tabs(&config, PaneSide::Left, &all_exist).tabs,
            vec![unlocked_tab("C:\\only-pane-path")]
        );
        assert_eq!(
            startup_tabs(&config, PaneSide::Right, &all_exist).tabs,
            vec![unlocked_tab(FALLBACK_START_PATH)]
        );
    }

    /// Saved locations nested far past any real one (a shared settings archive can carry them)
    /// open as unparsed locations instead of exhausting the stack at every start (#3247). The
    /// router then stops them as an unsupported scheme, like any other unusable location.
    #[test]
    fn deeply_nested_saved_locations_start_as_unparsed_locations() {
        let search = "search://".repeat(100_000) + r"C:\x";
        let archive = format!("archive:///C:/a.zip{}", "!/b.zip".repeat(100_000));
        let config = config_with(WindowConfig {
            left_tabs: Some(vec![search.clone(), archive.clone()]),
            right_pane_path: Some(search.clone()),
            ..Default::default()
        });

        assert_eq!(
            startup_tabs(&config, PaneSide::Left, &all_exist).tabs,
            vec![unlocked_tab(&search), unlocked_tab(&archive)]
        );
        assert_eq!(
            startup_tabs(&config, PaneSide::Right, &none_exist).tabs,
            vec![unlocked_tab(&search)]
        );
    }

    /// A restored path that does not exist falls back to `C:\` (via the probe of #1198). The tab
    /// list side is not probed.
    #[test]
    fn restore_replaces_a_missing_pane_path_but_never_probes_the_tab_list() {
        let missing_pane_path = config_with(WindowConfig {
            left_pane_path: Some("Z:\\gone".to_string()),
            ..Default::default()
        });
        assert_eq!(
            startup_tabs(&missing_pane_path, PaneSide::Left, &none_exist).tabs,
            vec![unlocked_tab(FALLBACK_START_PATH)]
        );

        // When there is a tab list, not one entry is probed and they are opened as they are. It
        // checks even that the probe was not called — that the result does not change with a
        // probe that answers "does not exist" cannot be told apart from an implementation that
        // probes and then ignores the answer (which slows down startup).
        let with_tabs = config_with(restored_session());
        let probed = std::cell::Cell::new(0usize);
        let recording = |_: &Path| {
            probed.set(probed.get() + 1);
            false
        };
        let left = startup_tabs(&with_tabs, PaneSide::Left, &recording);
        assert_eq!(left.tabs.len(), 2);
        assert_eq!(
            probed.get(),
            0,
            "the existence of restored tabs is not probed"
        );
    }

    /// When `*_locked_tabs` is absent (an old config / the lock was never used), all tabs are
    /// restored unlocked (#1395).
    #[test]
    fn config_without_locked_tabs_loads_unlocked() {
        let config = config_with(restored_session());
        let left = startup_tabs(&config, PaneSide::Left, &all_exist);
        assert!(
            left.tabs.iter().all(|t| !t.attrs.locked),
            "there is a locked tab although left_locked_tabs is absent"
        );
    }

    /// Only the index specified in `*_locked_tabs` is restored locked (#1395).
    #[test]
    fn startup_tabs_restore_lock_attrs() {
        let config = config_with(WindowConfig {
            left_locked_tabs: Some(vec![1]),
            ..restored_session()
        });
        let left = startup_tabs(&config, PaneSide::Left, &all_exist);
        assert!(!left.tabs[0].attrs.locked, "index 0 is not locked");
        assert!(left.tabs[1].attrs.locked, "index 1 is locked");
    }

    /// An out-of-range index remaining in `*_locked_tabs` does not panic and does not spill over
    /// to other tabs (#1395. Hand edits, and stale values left when the number of tabs decreased
    /// after saving, are assumed).
    #[test]
    fn out_of_range_locked_index_is_ignored() {
        let config = config_with(WindowConfig {
            left_locked_tabs: Some(vec![99]),
            ..restored_session()
        });
        let left = startup_tabs(&config, PaneSide::Left, &all_exist);
        assert!(
            left.tabs.iter().all(|t| !t.attrs.locked),
            "an out-of-range index spilled the lock over to other tabs"
        );
    }

    /// If the saved index is out of range, it falls to the first tab.
    #[test]
    fn restore_clamps_an_out_of_range_active_index() {
        let config = config_with(WindowConfig {
            left_tabs: Some(vec!["C:\\a".to_string()]),
            left_active_tab_index: Some(7),
            ..Default::default()
        });
        assert_eq!(
            startup_tabs(&config, PaneSide::Left, &all_exist).active_index,
            0
        );
    }

    /// In every mode **at least one tab is always** returned. `WindowState::new` builds the pane
    /// with `tabs[0]`, so the moment an empty list is returned, startup panics.
    #[test]
    fn every_mode_yields_at_least_one_tab() {
        let modes = [
            None,
            Some(STARTUP_LOCATION_RESTORE),
            Some(STARTUP_LOCATION_FOLDER),
            Some(STARTUP_LOCATION_HOME),
        ];
        for mode in modes {
            for folder in [None, Some("")] {
                // The config with the least material: no restore material and no existing path.
                let config = config_with(WindowConfig {
                    startup_location: mode.map(str::to_string),
                    startup_folder: folder.map(str::to_string),
                    ..Default::default()
                });
                for side in [PaneSide::Left, PaneSide::Right] {
                    let result = startup_tabs(&config, side, &none_exist);
                    assert!(!result.tabs.is_empty(), "{mode:?} / {folder:?} / {side:?}");
                    assert!(result.active_index < result.tabs.len());
                }
            }
        }
    }

    /// Home mode is a single `home://` tab in both left and right. **It ignores restore material
    /// even if it remains** — if this does not hold, the previous tabs stay open even after the
    /// mode is switched.
    ///
    /// The spelling is checked with `HomeController::is_home` (the predicate that decides the
    /// switch to the Home view).
    #[test]
    fn home_mode_opens_a_single_home_tab_in_both_panes() {
        let config = config_with(WindowConfig {
            startup_location: Some(STARTUP_LOCATION_HOME.to_string()),
            ..restored_session()
        });

        for side in [PaneSide::Left, PaneSide::Right] {
            let result = startup_tabs(&config, side, &all_exist);
            assert_eq!(result.tabs, vec![unlocked_tab(HOME_ROOT_PATH)], "{side:?}");
            assert_eq!(result.active_index, 0, "{side:?}");
            // It must be in a form where the predicate that switches the file list to the Home
            // view is true (#681).
            assert!(
                super::super::HomeController::is_home(&result.tabs[0].path),
                "{side:?}"
            );
        }
    }

    /// Fixed folder mode is also a single tab in both left and right, and ignores restore
    /// material.
    #[test]
    fn folder_mode_opens_the_fixed_folder_in_both_panes() {
        let config = config_with(WindowConfig {
            startup_location: Some(STARTUP_LOCATION_FOLDER.to_string()),
            startup_folder: Some("E:\\fixed".to_string()),
            ..restored_session()
        });

        for side in [PaneSide::Left, PaneSide::Right] {
            let result = startup_tabs(&config, side, &all_exist);
            assert_eq!(result.tabs, vec![unlocked_tab("E:\\fixed")], "{side:?}");
        }
    }

    /// A fixed folder that does not exist falls back to `C:\` (the same cut-off as the restored
    /// path).
    ///
    /// It is measured **with the previous session left in place**. Measured with a config that
    /// has no material, the fall into restore would also end up as the same `C:\`, and "the
    /// cut-off of the fixed folder" and "the whole mode fell into restore" could not be told
    /// apart.
    #[test]
    fn folder_mode_replaces_a_missing_folder_with_the_default_drive() {
        let config = config_with(WindowConfig {
            startup_location: Some(STARTUP_LOCATION_FOLDER.to_string()),
            startup_folder: Some("E:\\gone".to_string()),
            ..restored_session()
        });
        assert_eq!(
            startup_tabs(&config, PaneSide::Left, &none_exist).tabs,
            vec![unlocked_tab(FALLBACK_START_PATH)]
        );
    }

    /// When a pseudo root is made the fixed folder, it does not go through the existence probe.
    /// Probing always answers "does not exist", so unless it is passed through, a place that
    /// should be specifiable turns into `C:\` on every startup.
    #[test]
    fn folder_mode_keeps_pseudo_roots_that_have_no_filesystem_entry() {
        for pseudo in [
            crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
            HOME_ROOT_PATH,
        ] {
            let config = config_with(WindowConfig {
                startup_location: Some(STARTUP_LOCATION_FOLDER.to_string()),
                startup_folder: Some(pseudo.to_string()),
                ..Default::default()
            });
            assert_eq!(
                startup_tabs(&config, PaneSide::Left, &none_exist).tabs,
                vec![unlocked_tab(pseudo)],
                "{pseudo} should be opened as written"
            );
        }
    }

    /// An explicit `"restore"` is the same as the default (a config where the mode was switched
    /// once and switched back gives the same result as unset).
    #[test]
    fn explicit_restore_matches_the_default() {
        let explicit = config_with(WindowConfig {
            startup_location: Some(STARTUP_LOCATION_RESTORE.to_string()),
            ..restored_session()
        });
        let default = config_with(restored_session());
        assert_eq!(
            startup_tabs(&explicit, PaneSide::Left, &all_exist),
            startup_tabs(&default, PaneSide::Left, &all_exist)
        );
    }

    /// If the fixed folder points to an archive, the root of its contents is opened (the entry
    /// rule of #1212).
    #[test]
    fn resolve_startup_folder_enters_a_trailing_archive() {
        let archive = physical("C:\\work\\src.zip");
        let resolved = resolve_startup_folder(archive.clone(), |p| *p == archive);

        match resolved {
            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                assert_eq!(*archive_path, archive);
                assert_eq!(internal_path, PathBuf::new());
            }
            other => panic!("should enter the archive contents: {other:?}"),
        }
    }

    /// A **directory** named `foo.zip` is not made an archive (the decision is by the real entity,
    /// not the extension).
    #[test]
    fn resolve_startup_folder_keeps_a_directory_named_like_an_archive() {
        let path = physical("C:\\work\\src.zip");
        assert_eq!(resolve_startup_folder(path.clone(), |_| false), path);
    }

    /// Pseudo roots and non-physical paths are not reinterpreted (they have no archive component).
    #[test]
    fn resolve_startup_folder_leaves_non_physical_locations_alone() {
        for raw in [
            crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            HOME_ROOT_PATH,
        ] {
            let path = VirtualPath::from_string(raw);
            // Check that it is not touched even if the predicate is always true (it is cut off at
            // the pseudo root).
            assert_eq!(
                resolve_startup_folder(path.clone(), |_| true),
                path,
                "{raw}"
            );
        }
    }
}
