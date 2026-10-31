//! Provider interface for item-state overlays (#479). The counterpart of Dolphin's
//! `KVersionControlPlugin`.
//!
//! An extension point that collects **state for one directory that FS enumeration cannot give**
//! (such as the working-tree state of a VCS or file locks) and hands it to the view. Implement one
//! provider and register it in [`OverlayProviderRegistry`], and a badge appears in the corner of
//! the icon frame in the list.
//!
//! # Correspondence with Dolphin's three-method contract
//!
//! `KVersionControlPlugin` expresses, with its three methods `beginRetrieval(dir)` /
//! `itemVersion(item)` / `endRetrieval()`, "read the state for a whole directory once, and answer
//! each per-item query cheaply" in its API. This module has the same shape, but since Rust can
//! express **where the retrieved state lives** with a type, the third method is mapped onto the
//! lifetime of a type:
//!
//! | Dolphin | Here |
//! | --- | --- |
//! | `beginRetrieval(dir)` | [`OverlayProvider::begin`] |
//! | `itemVersion(item)` | [`OverlaySession::state`] |
//! | `endRetrieval()` | `Drop` of [`OverlaySession`] |
//!
//! Keeping `&self` and rewriting internal state in `begin` would need interior mutability, and it
//! breaks when one provider is used for several directories at the same time. Splitting out a
//! session type guarantees by type that "only what begin returned can answer state", and it also
//! rules out forgetting the cleanup (there is no room to forget to call `endRetrieval`).
//!
//! # Execution thread
//!
//! [`OverlayProviderRegistry::scan`] must **always be called off the UI thread** (the caller is a
//! background thread started by `OverlayController`). `begin` may launch external processes and do
//! network I/O -- for the same reason as #1198, where a single `Path::exists()` blocked SMB for 47
//! seconds, it must not be assumed to be called from the UI thread. This rule is easier to keep
//! because `scan` is a pure function (the side effects are confined to the provider).
//!
//! # How the result is used
//!
//! The [`OverlayStates`] that `scan` returns is placed in a shared store in the presentation layer,
//! and [`RowDecorator`](crate::application::item_model::RowDecorator) looks it up to fill
//! [`ItemRoles::overlays`](crate::application::item_model::ItemRoles::overlays). The decorator runs
//! **for each visible row and each repaint**, so what is built here is limited to a "table whose
//! answer comes out just by looking it up" (the trait documentation forbids synchronous I/O).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::application::item_model::OverlayCorner;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::overlay_state::OverlayState;
use crate::domain::virtual_path::VirtualPath;

/// One state badge placed on one item. Which corner it goes in is decided by the provider
/// ([`OverlayProvider::corner`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OverlayBadge {
    pub state: OverlayState,
    pub corner: OverlayCorner,
}

/// Scan result for one directory. The key is [`FileItem::path`].
///
/// The path is the key rather than a display index because the decorator receives only a
/// `&FileItem` and has no stable ID. Within one directory the path is unique, and even on a flat-ID
/// FS (`gdrive://{id}`) the opaque ID itself is a unique key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverlayStates {
    by_path: HashMap<PathBuf, Vec<OverlayBadge>>,
}

impl OverlayStates {
    /// The badges placed on `path`. An empty slice if there are none (so the caller does not need
    /// to write a branch).
    pub fn badges(&self, path: &Path) -> &[OverlayBadge] {
        self.by_path.get(path).map_or(&[], |v| v.as_slice())
    }

    /// Whether there are no badges at all. True when no provider is registered or the directory is
    /// out of scope.
    pub fn is_empty(&self) -> bool {
        self.by_path.is_empty()
    }

    /// The number of items that have a badge (not the total number of badges).
    pub fn len(&self) -> usize {
        self.by_path.len()
    }

    /// Places one badge on `path`. **Does nothing if the same corner is already taken**
    /// (the provider registered first wins).
    fn insert(&mut self, path: &Path, badge: OverlayBadge) {
        let slot = self.by_path.entry(path.to_path_buf()).or_default();
        if slot.iter().any(|b| b.corner == badge.corner) {
            return;
        }
        slot.push(badge);
    }
}

/// A session that holds the state for one directory and answers per-item queries
/// (the span from Dolphin's `beginRetrieval` to `endRetrieval`).
///
/// Created by [`OverlayProvider::begin`] and dropped when the scan ends. The point where it is
/// dropped corresponds to Dolphin's `endRetrieval`, so handles to external processes and temporary
/// files are released in `Drop`.
pub trait OverlaySession {
    /// The state to place on `item`. `None` if no badge is to be shown.
    ///
    /// **It must be synchronous and cheap.** Do the per-directory I/O in [`OverlayProvider::begin`]
    /// and only look up the built table here (it is called once per item).
    fn state(&self, item: &FileItem) -> Option<OverlayState>;
}

/// Provider of item-state overlays (#479). The counterpart of Dolphin's `KVersionControlPlugin`.
///
/// Implementations live in the infrastructure layer (because they connect to OS features, external
/// commands and the network). Example:
/// [`GitStatusProvider`](crate::infrastructure::overlay::git_status::GitStatusProvider).
pub trait OverlayProvider: Send + Sync {
    /// A stable identifier for logs and diagnostics (`"git"` etc.).
    fn id(&self) -> &'static str;

    /// The corner of the icon frame where this provider's badge goes.
    ///
    /// At most one provider per corner (a second one that requests the same corner is ignored).
    /// When adding a provider, choose a corner different from the existing ones. The default is
    /// bottom right (to avoid the shell-derived overlay #898 being composited at bottom left).
    fn corner(&self) -> OverlayCorner {
        OverlayCorner::BottomRight
    }

    /// Starts a scan of `dir`.
    ///
    /// - `Ok(Some(session))` -- this directory is in scope. From then on
    ///   [`OverlaySession::state`] is called for each item.
    /// - `Ok(None)` -- out of scope (not under VCS, non-local, or the feature is disabled). **Not
    ///   an error**.
    /// - `Err(_)` -- the scan failed. The badges of that provider do not appear, but other
    ///   providers and the list display itself are not affected.
    ///
    /// Not called from the UI thread (see "Execution thread" in the module documentation).
    fn begin(&self, dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError>;
}

/// A bundle of registered providers (#479). The view does not know the individual providers and
/// queries this.
#[derive(Clone, Default)]
pub struct OverlayProviderRegistry {
    providers: Vec<Arc<dyn OverlayProvider>>,
}

impl OverlayProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a provider. **Registration order is priority order**; when the same corner is
    /// requested, the one registered first wins.
    pub fn register(&mut self, provider: Arc<dyn OverlayProvider>) {
        self.providers.push(provider);
    }

    /// Whether nothing is registered. If true, there is no point in submitting a scan job.
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// Collects the state for the list `items` of `dir`. **Must not be called from the UI thread.**
    ///
    /// It has no cancellation hook because the heavy part is confined to the single call of
    /// [`OverlayProvider::begin`] (the per-item [`OverlaySession::state`] is only a table lookup),
    /// and that one call is inside an external process or the network, so it cannot be interrupted
    /// anyway. A result that returns after the user has moved on is discarded by the receiver as "a
    /// folder no tab is currently showing".
    pub fn scan(&self, dir: &VirtualPath, items: &[FileItem]) -> OverlayStates {
        let mut out = OverlayStates::default();
        for provider in &self.providers {
            let session = match provider.begin(dir) {
                Ok(Some(session)) => session,
                // Out of scope is normal. It is not logged either (if it appeared every time a
                // local non-Git folder is opened, real failures would be buried).
                Ok(None) => continue,
                Err(err) => {
                    log::warn!(
                        "[overlay] provider {} could not start scanning {}: {err}",
                        provider.id(),
                        dir.to_string_lossy()
                    );
                    continue;
                }
            };
            let corner = provider.corner();
            for item in items {
                // `..` is the entrance to the neighboring folder, not an item of this folder.
                // Excluding it from decoration is the same decision as #865 / #1274.
                if item.file_type == FileType::ParentDir {
                    continue;
                }
                if let Some(state) = session.state(item) {
                    out.insert(&item.path, OverlayBadge { state, corner });
                }
            }
            // The session is dropped here = Dolphin's endRetrieval.
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn file(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\repo\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn parent_dir() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    fn dir() -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from("C:\\repo"))
    }

    /// A spy that counts calls. It observes Dolphin's contract as it is: `begin` once, `state` as
    /// many times as there are items, and `end` (Drop) once.
    #[derive(Default)]
    struct Calls {
        begin: AtomicUsize,
        state: AtomicUsize,
        end: AtomicUsize,
    }

    struct SpyProvider {
        id: &'static str,
        corner: OverlayCorner,
        calls: Arc<Calls>,
        /// The return value of `begin`. `None` is out of scope, `Err` is failure.
        outcome: Mutex<Result<bool, ()>>,
        /// The state returned for each item (looked up by name).
        states: HashMap<&'static str, OverlayState>,
    }

    struct SpySession {
        calls: Arc<Calls>,
        states: HashMap<&'static str, OverlayState>,
    }

    impl OverlaySession for SpySession {
        fn state(&self, item: &FileItem) -> Option<OverlayState> {
            self.calls.state.fetch_add(1, Ordering::SeqCst);
            self.states.get(item.name.as_str()).copied()
        }
    }

    impl Drop for SpySession {
        fn drop(&mut self) {
            self.calls.end.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl OverlayProvider for SpyProvider {
        fn id(&self) -> &'static str {
            self.id
        }

        fn corner(&self) -> OverlayCorner {
            self.corner
        }

        fn begin(&self, _dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError> {
            self.calls.begin.fetch_add(1, Ordering::SeqCst);
            match *self.outcome.lock().unwrap() {
                Ok(true) => Ok(Some(Box::new(SpySession {
                    calls: self.calls.clone(),
                    states: self.states.clone(),
                }))),
                Ok(false) => Ok(None),
                Err(()) => Err(AppError::Unknown("boom".to_string().into())),
            }
        }
    }

    fn spy(
        id: &'static str,
        corner: OverlayCorner,
        outcome: Result<bool, ()>,
        states: &[(&'static str, OverlayState)],
    ) -> (Arc<SpyProvider>, Arc<Calls>) {
        let calls = Arc::new(Calls::default());
        let provider = Arc::new(SpyProvider {
            id,
            corner,
            calls: calls.clone(),
            outcome: Mutex::new(outcome),
            states: states.iter().copied().collect(),
        });
        (provider, calls)
    }

    #[test]
    fn empty_registry_produces_no_badges() {
        let registry = OverlayProviderRegistry::new();
        assert!(registry.is_empty());
        let states = registry.scan(&dir(), &[file("a.txt")]);
        assert!(states.is_empty());
        assert!(states.badges(Path::new("C:\\repo\\a.txt")).is_empty());
    }

    #[test]
    fn session_lifecycle_matches_the_three_method_contract() {
        // begin only once (it does not reopen per item), state as many times as there are items,
        // end (Drop) once when the scan finishes. If this breaks, the contract of doing the I/O
        // once per directory silently breaks (e.g. launching git 100 times).
        let (provider, calls) = spy(
            "spy",
            OverlayCorner::BottomRight,
            Ok(true),
            &[("a.txt", OverlayState::Modified)],
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(provider);
        let items = vec![file("a.txt"), file("b.txt"), file("c.txt")];

        let states = registry.scan(&dir(), &items);

        assert_eq!(calls.begin.load(Ordering::SeqCst), 1);
        assert_eq!(calls.state.load(Ordering::SeqCst), 3);
        assert_eq!(calls.end.load(Ordering::SeqCst), 1);
        assert_eq!(
            states.badges(Path::new("C:\\repo\\a.txt")),
            &[OverlayBadge {
                state: OverlayState::Modified,
                corner: OverlayCorner::BottomRight,
            }]
        );
        // An item that returned no state does not get a key at all.
        assert!(states.badges(Path::new("C:\\repo\\b.txt")).is_empty());
        assert_eq!(states.len(), 1);
    }

    #[test]
    fn parent_dir_is_never_asked() {
        // `..` is the item for the parent folder. Putting a badge here would show the state of the
        // neighboring folder as a row of this folder.
        let (provider, calls) = spy(
            "spy",
            OverlayCorner::BottomRight,
            Ok(true),
            &[("..", OverlayState::Modified)],
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(provider);

        let states = registry.scan(&dir(), &[parent_dir(), file("a.txt")]);

        assert_eq!(
            calls.state.load(Ordering::SeqCst),
            1,
            "`..` was queried as well"
        );
        assert!(states.is_empty());
    }

    #[test]
    fn unsupported_directory_is_not_an_error_and_yields_nothing() {
        let (provider, calls) = spy("spy", OverlayCorner::BottomRight, Ok(false), &[]);
        let mut registry = OverlayProviderRegistry::new();
        registry.register(provider);

        let states = registry.scan(&dir(), &[file("a.txt")]);

        assert_eq!(calls.begin.load(Ordering::SeqCst), 1);
        assert_eq!(calls.state.load(Ordering::SeqCst), 0);
        assert_eq!(
            calls.end.load(Ordering::SeqCst),
            0,
            "no session was created"
        );
        assert!(states.is_empty());
    }

    #[test]
    fn a_failing_provider_does_not_take_down_the_others() {
        // If one provider's failure made all list decorations disappear, the cause could not be
        // isolated.
        let (broken, broken_calls) = spy("broken", OverlayCorner::BottomRight, Err(()), &[]);
        let (working, _) = spy(
            "working",
            OverlayCorner::TopRight,
            Ok(true),
            &[("a.txt", OverlayState::Conflict)],
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(broken);
        registry.register(working);

        let states = registry.scan(&dir(), &[file("a.txt")]);

        assert_eq!(broken_calls.begin.load(Ordering::SeqCst), 1);
        assert_eq!(
            states.badges(Path::new("C:\\repo\\a.txt")),
            &[OverlayBadge {
                state: OverlayState::Conflict,
                corner: OverlayCorner::TopRight,
            }]
        );
    }

    #[test]
    fn providers_on_different_corners_stack_on_one_item() {
        let (first, _) = spy(
            "first",
            OverlayCorner::BottomRight,
            Ok(true),
            &[("a.txt", OverlayState::Modified)],
        );
        let (second, _) = spy(
            "second",
            OverlayCorner::TopLeft,
            Ok(true),
            &[("a.txt", OverlayState::Untracked)],
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(first);
        registry.register(second);

        let states = registry.scan(&dir(), &[file("a.txt")]);

        assert_eq!(
            states.badges(Path::new("C:\\repo\\a.txt")),
            &[
                OverlayBadge {
                    state: OverlayState::Modified,
                    corner: OverlayCorner::BottomRight,
                },
                OverlayBadge {
                    state: OverlayState::Untracked,
                    corner: OverlayCorner::TopLeft,
                },
            ]
        );
    }

    #[test]
    fn the_first_registered_provider_wins_a_contested_corner() {
        // When two request the same corner, last-wins would change the display just by changing the
        // registration order. Fixing "the one registered first wins" means adding a provider does
        // not move the existing display.
        let (first, _) = spy(
            "first",
            OverlayCorner::BottomRight,
            Ok(true),
            &[("a.txt", OverlayState::Modified)],
        );
        let (second, _) = spy(
            "second",
            OverlayCorner::BottomRight,
            Ok(true),
            &[("a.txt", OverlayState::Removed)],
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(first);
        registry.register(second);

        let states = registry.scan(&dir(), &[file("a.txt")]);

        assert_eq!(
            states.badges(Path::new("C:\\repo\\a.txt")),
            &[OverlayBadge {
                state: OverlayState::Modified,
                corner: OverlayCorner::BottomRight,
            }]
        );
    }
}
