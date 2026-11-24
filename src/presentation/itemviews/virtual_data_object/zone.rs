//! The zone a virtual data object answers for `CFSTR_ZONEIDENTIFIER` (#3259).
//!
//! The receiving shell asks for it once per transfer and marks **only the first descriptor, and
//! only when it is a file** (measured in #3236), so the zone is that of the first entry.
//!
//! [`FileSystem::fetched_copy_zone`] does file I/O (an archive reads the mark of the physical
//! file, which can be on a slow share), and `GetData` / `QueryGetData` / `EnumFormatEtc` may be
//! called on the UI thread (`OleSetClipboard` enumerates the formats there, `WM_RENDERFORMAT`
//! renders there). So [`ZoneSlot`] resolves it on a background thread: once when the data object is
//! built, for whether the format is offered, and again for each `GetData`.

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use super::collect::EntrySet;
use crate::domain::FileSystem;
use crate::domain::zone_identifier::ZoneId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ZoneState {
    Pending,
    /// `None` puts no mark.
    Resolved(Option<ZoneId>),
}

/// A shared handle to the zone, resolved or being resolved.
pub(super) struct ZoneSlot {
    state: Mutex<ZoneState>,
    ready: Condvar,
}

impl ZoneSlot {
    /// Resolves the zone of the first entry on a background thread. **The call returns
    /// immediately.**
    ///
    /// An entry list that is empty or could not be collected has nothing to mark. A resolution
    /// that could not run (no thread, a panic) is Internet: an origin that cannot be told is not
    /// trusted.
    pub(super) fn spawn(fs: Arc<dyn FileSystem>, entries: Arc<EntrySet>) -> Arc<Self> {
        Self::spawn_with(entries, move |path| fs.fetched_copy_zone(path))
    }

    /// [`spawn`](Self::spawn) with the query given by the caller (for tests).
    pub(super) fn spawn_with(
        entries: Arc<EntrySet>,
        query: impl FnOnce(&Path) -> Option<ZoneId> + Send + 'static,
    ) -> Arc<Self> {
        let slot = Arc::new(Self {
            state: Mutex::new(ZoneState::Pending),
            ready: Condvar::new(),
        });
        let worker = slot.clone();
        let spawned = std::thread::Builder::new()
            .name("virtual-entry-zone".into())
            .spawn(move || {
                let guard = FinishGuard(worker);
                let zone = entries
                    .wait()
                    .and_then(|c| c.entries.first().map(|e| e.path.clone()))
                    .and_then(|path| query(&path));
                guard.0.finish(zone);
            });
        if let Err(e) = spawned {
            log::warn!("#3259: could not start the zone thread: {e}");
            slot.finish(Some(ZoneId::Internet));
        }
        slot
    }

    /// The current state (does not wait).
    pub(super) fn peek(&self) -> ZoneState {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for the zone. **Do not call from the UI thread.**
    pub(super) fn wait(&self) -> Option<ZoneId> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            match *state {
                ZoneState::Resolved(zone) => return zone,
                ZoneState::Pending => {
                    state = self
                        .ready
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }

    /// [`wait`](Self::wait) for at most `timeout`. `None` when it is not resolved by then.
    pub(super) fn wait_timeout(&self, timeout: Duration) -> Option<Option<ZoneId>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (state, _) = self
            .ready
            .wait_timeout_while(state, timeout, |s| *s == ZoneState::Pending)
            .unwrap_or_else(PoisonError::into_inner);
        match *state {
            ZoneState::Resolved(zone) => Some(zone),
            ZoneState::Pending => None,
        }
    }

    /// Settles the zone and wakes the waiters. The second and later calls are ignored.
    fn finish(&self, zone: Option<ZoneId>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if *state == ZoneState::Pending {
            *state = ZoneState::Resolved(zone);
            drop(state);
            self.ready.notify_all();
        }
    }
}

/// Settles a worker that exits by panic, so that no waiter is left behind.
struct FinishGuard(Arc<ZoneSlot>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.finish(Some(ZoneId::Internet));
    }
}

#[cfg(test)]
mod tests {
    use super::super::VirtualEntry;
    use super::*;
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;

    fn files(paths: &[&str]) -> Arc<EntrySet> {
        EntrySet::ready(
            paths
                .iter()
                .map(|p| VirtualEntry {
                    path: PathBuf::from(p),
                    rel_name: "f".to_string(),
                    size: Some(1),
                    is_dir: false,
                    export: None,
                })
                .collect(),
        )
    }

    /// The shell marks only the first descriptor, so in a mixed tag view the zone must be the
    /// first row's, and it is asked off the calling thread. Fails when another entry is asked or
    /// the query runs inline.
    #[test]
    fn asks_the_first_entry_on_another_thread() {
        let caller = std::thread::current().id();
        let slot = ZoneSlot::spawn_with(files(&["first", "second"]), move |path| {
            assert_ne!(std::thread::current().id(), caller);
            (path == Path::new("first")).then_some(ZoneId::Trusted)
        });
        assert_eq!(slot.wait(), Some(ZoneId::Trusted));
    }

    /// Fails when a panicking query leaves the waiters behind or reads as "no mark".
    #[test]
    fn a_panicking_query_is_internet() {
        let slot = ZoneSlot::spawn_with(files(&["a"]), |_| panic!("test"));
        assert_eq!(slot.wait(), Some(ZoneId::Internet));
    }

    /// A failed collection hands nothing over. Fails when it waits forever or makes up a zone.
    #[test]
    fn a_failed_collection_has_no_zone() {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let top = super::super::collect::SourceItem {
            path: PathBuf::from("x://missing"),
            rel_dir: String::new(),
            name: "d".to_string(),
            size: 0,
            file_type: crate::domain::FileType::Directory,
            subkind: None,
        };
        let entries = EntrySet::spawn(fs.clone(), vec![top], None);
        assert_eq!(ZoneSlot::spawn(fs, entries).wait(), None);
    }
}
