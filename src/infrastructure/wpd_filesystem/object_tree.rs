//! Resolution of an in-device path to a WPD object ID (#1401).
//!
//! A WPD object is **pointed to by ID, not by path** (an opaque string derived from an MTP object
//! handle). To look up `/内部共有ストレージ/DCIM` of `wpd://device/内部共有ストレージ/DCIM` to an
//! ID, the only way is to enumerate the children one level at a time from the root (`DEVICE`) and
//! check them by name. MTP enumeration needs a round trip to the device at every level, so the
//! looked-up results are accumulated in [`ObjectIdCache`] and skipped from then on.
//!
//! # How the cache goes stale
//!
//! When a file is deleted on the device side, or another app recreates it, the cached ID silently
//! becomes invalid. If, in the middle of a resolution, the children of a cache-derived ID cannot be
//! looked up, everything under that prefix is discarded and it is looked up again from the root
//! **exactly once** ([`ObjectIdCache::resolve`]). If the ID that the resolution finished with was
//! itself stale, the caller looks at [`Resolved::from_cache`] and looks it up again by the same
//! rule.
//!
//! A **rename** keeps the ID (an MTP object handle does not change), so no lookup fails and the
//! record above cannot notice it: when another PC-side client renames `x` to `x-old` and makes a
//! new `x`, `/S/x` still maps to the old folder and a write would go into `x-old` (#3350). So a
//! write confirms each recorded level, the storage included, with one property read
//! ([`ObjectIdCache::resolve_current`]): the object's name must equal the path segment and its
//! parent must be the recorded ID of the level above. From the first mismatch (or `PathNotFound`)
//! the level and everything below it is dropped and looked up again by enumeration; any other read
//! error is returned, so nothing is written on a device that cannot answer. An absence answered
//! from the record is rechecked once (the folder may have been renamed back): the recorded prefix
//! is enumerated again when the absent name is an intermediate folder, or the final name of a
//! folder creation (not of a file write, see below). A rename made on the
//! phone itself is not visible over MTP until the cable is replugged (measured on A208SH), and
//! after a replug the IDs are reassigned and the record is cleared in `WpdProvider::connect`.
//!
//! # Absence in an enumerated folder
//!
//! An enumerated folder knows all its children's names, so a name that is not there returns
//! [`AppError::PathNotFound`] without enumerating again. This is so that the destination folder
//! (thousands of items for DCIM, a round trip of property fetching for each) is not looked up again
//! every time a copy writes a new name. Items added on the device side are not visible until the
//! listing is reloaded (`list_dir` always enumerates without using the cache and replaces the
//! record). The same visibility as the other connection file systems, which have no file watching.
//!
//! # A root with no storage
//!
//! When the device root lists **no storage at all** (a phone whose USB use is "Charge only" stays
//! enumerated with the same PnP ID and shows 0 storages, without an error), a path below it is not
//! "absent" but "storage not visible": [`AppError::DeviceStorageUnavailable`] (#3341). Answering
//! `PathNotFound` would make the existence check (#1310) move the tab to the device root, where it
//! stays when "File transfer" comes back. An empty root is therefore never recorded as
//! "enumerated" (it is enumerated again every time). A name that is absent while a storage is
//! visible stays `PathNotFound`.
//!
//! It does not touch COM (enumeration goes through [`ObjectSource`]). Tests run on a fake tree.

use crate::domain::error::{AppError, ErrorDetail};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::SystemTime;

/// The ID of the device object (the root). The same value as WPD's `WPD_DEVICE_OBJECT_ID`.
pub(crate) const ROOT_ID: &str = "DEVICE";

/// The kind of an object. A storage (a functional object) is shown as a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WpdObjectKind {
    Storage,
    Folder,
    File,
    /// An object that appears in the enumeration but whose name cannot be read (the device is on
    /// its lock screen, etc.). It cannot be told apart whether it is a handle that really
    /// vanished or a real object that is just temporarily unreadable. It is not shown in listings,
    /// and an enumeration containing it is not used as evidence that "all items are known"
    /// ([`ObjectIdCache::record_children`]).
    Unreadable,
}

impl WpdObjectKind {
    /// Whether it can have children (can be descended into as a folder).
    pub(crate) fn is_container(self) -> bool {
        matches!(self, Self::Storage | Self::Folder)
    }
}

/// The metadata of one object obtained by enumeration.
#[derive(Clone, Debug)]
pub(crate) struct WpdObject {
    pub id: String,
    pub name: String,
    pub kind: WpdObjectKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// The ID of the object above it (`None` when the device does not report it).
    pub parent_id: Option<String>,
}

/// The enumeration source of child objects (implemented by a COM session; tests use a fake tree).
pub(crate) trait ObjectSource {
    /// The device name, for [`AppError::DeviceStorageUnavailable`].
    fn device_name(&self) -> String;
    fn children(&self, parent_id: &str) -> Result<Vec<WpdObject>, AppError>;
    /// The metadata of the one object `id` (`PathNotFound` when it is gone).
    fn object(&self, id: &str) -> Result<WpdObject, AppError>;
}

/// A sequence of names obtained by splitting an in-device path at separators. Both `/` and `\` are
/// accepted as separators, and empty elements are dropped (because the notation of a `Path` can
/// start with `/` or contain `\` depending on the calling route).
pub(crate) fn segments(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Builds a cache key (`/a/b`) from a sequence of names. The root is `/`.
fn key_of(segs: &[String]) -> String {
    let mut key = String::from("/");
    key.push_str(&segs.join("/"));
    key
}

/// The result of a resolution. `from_cache` says whether the final ID was taken from the cache
/// (i.e. whether it may be stale). `kind` is the final object's kind when the resolution knows it
/// (it enumerated the object, or [`ObjectIdCache::resolve_current`] read it); `None` for an ID
/// taken from the record without a read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub id: String,
    pub from_cache: bool,
    pub kind: Option<WpdObjectKind>,
}

/// The path → object ID cache. One is held per device.
#[derive(Default)]
pub(crate) struct ObjectIdCache {
    map: HashMap<String, String>,
    /// The keys of folders whose children were all enumerated and recorded.
    listed: HashSet<String>,
}

impl ObjectIdCache {
    /// Records the enumeration result directly under `parent` (accumulating the children's IDs as
    /// a by-product of the enumeration). Children that were in the previous enumeration but are
    /// absent now are discarded together with everything under them.
    ///
    /// If children whose names cannot be read ([`WpdObjectKind::Unreadable`]) are mixed in, the
    /// parent is not marked "enumerated" — if an unreadable child really exists, the decision
    /// "a name not in an enumerated folder = absent" would answer that a real object is "absent",
    /// skip the overwrite confirmation, and proceed to create under the same name.
    pub(crate) fn record_children(&mut self, parent: &Path, children: &[WpdObject]) {
        let mut segs = segments(parent);
        let parent_key = key_of(&segs);
        let child_prefix = if parent_key == "/" {
            "/".to_string()
        } else {
            format!("{parent_key}/")
        };
        let readable: Vec<&WpdObject> = children
            .iter()
            .filter(|c| c.kind != WpdObjectKind::Unreadable)
            .collect();
        let present: HashSet<&str> = readable.iter().map(|c| c.name.as_str()).collect();
        let vanished: Vec<String> = self
            .map
            .keys()
            .filter_map(|k| k.strip_prefix(&child_prefix))
            .filter(|rest| !rest.is_empty() && !rest.contains('/') && !present.contains(rest))
            .map(|rest| format!("{child_prefix}{rest}"))
            .collect();
        for key in vanished {
            self.invalidate(Path::new(&key));
        }
        // An empty root (no storage visible) is not "all children known": the storage may come
        // back (#3341), so it is enumerated again instead of answering absence from the record.
        if readable.len() == children.len() && !(parent_key == "/" && children.is_empty()) {
            self.listed.insert(parent_key);
        } else {
            self.listed.remove(&parent_key);
        }
        for child in readable {
            segs.push(child.name.clone());
            self.set(key_of(&segs), child.id.clone());
            segs.pop();
        }
    }

    /// The one place a path's ID is recorded. When the path already holds **another** ID (the
    /// phone renamed the folder and made a new one under the name), the records under it belonged
    /// to the old object and are dropped first: kept, they would pair the old folder's children
    /// with the new folder, and an overwrite would upload into one and delete in the other
    /// (PR #3349 review). The same ID keeps them (a plain re-listing costs nothing below).
    fn set(&mut self, key: String, id: String) {
        if self.map.get(&key).is_some_and(|old| *old != id) {
            self.invalidate(Path::new(&key));
        }
        self.map.insert(key, id);
    }

    /// Discards all records (when the device is reopened. IDs are not kept across sessions).
    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.listed.clear();
    }

    /// Records one entry (right after a creation or rename).
    pub(crate) fn insert(&mut self, path: &Path, id: String) {
        self.set(key_of(&segments(path)), id);
    }

    /// Makes the parent of `path` no longer "enumerated" (so that the next resolution enumerates
    /// the parent again). Used when nothing certain can be said about `path` any more (the
    /// set-aside copy could not be returned, etc.).
    pub(crate) fn forget_listing_of_parent(&mut self, path: &Path) {
        let mut segs = segments(path);
        segs.pop();
        self.listed.remove(&key_of(&segs));
    }

    /// Discards the records of `path` and everything under it (on deletion, rename, or hitting a
    /// stale ID).
    pub(crate) fn invalidate(&mut self, path: &Path) {
        let key = key_of(&segments(path));
        let prefix = format!("{key}/");
        let doomed = |k: &String| key == "/" || k == &key || k.starts_with(&prefix);
        self.map.retain(|k, _| !doomed(k));
        self.listed.retain(|k| !doomed(k));
    }

    /// Resolves `path` to an ID. Only what lies beyond the longest prefix in the cache is looked up
    /// by enumeration.
    ///
    /// When the children of a cache-derived ID could not be looked up (a stale ID was hit),
    /// everything under that prefix is discarded and it is looked up again from the root exactly
    /// once. When the name does not exist, [`AppError::PathNotFound`]; when the device root shows
    /// no storage at all, [`AppError::DeviceStorageUnavailable`] instead (#3341).
    pub(crate) fn resolve(
        &mut self,
        source: &dyn ObjectSource,
        path: &Path,
    ) -> Result<Resolved, AppError> {
        let segs = segments(path);
        match self.walk(source, &segs, true) {
            Err(WalkError::StaleCache(prefix_len)) => {
                self.invalidate(Path::new(&key_of(&segs[..prefix_len])));
                self.walk(source, &segs, false).map_err(WalkError::into_app)
            }
            other => other.map_err(WalkError::into_app),
        }
    }

    /// [`Self::resolve`] for a write: first confirms each recorded level of `path`, the storage
    /// included, with one property read (the name equals the segment, and the parent is the recorded
    /// ID of the level above), because an ID survives a rename and a recorded one can point to the
    /// folder the phone renamed away (#3350).
    ///
    /// From the first mismatch or `PathNotFound` that level and below are dropped (and the
    /// parent's "enumerated" mark with them, since its children changed) and the rest is looked up
    /// by enumeration. Any other read error is returned. The final level is not read twice: its
    /// kind comes from the confirming read or from the enumeration.
    ///
    /// An absence answered from the record is not trusted either: the folder may have been renamed
    /// back since it was recorded absent. When the result is `PathNotFound` and the longest
    /// recorded prefix is an enumerated folder, that folder's mark is dropped and the lookup is
    /// made once more (one enumeration of it) when the absent segment is an intermediate one, or
    /// the final one with `recheck_final`. File writes pass `false` for the final name (copying
    /// many new names into a large folder must not enumerate it per file, see the module doc);
    /// a folder creation passes `true` (rare, and MTP can hold two objects of one name).
    pub(crate) fn resolve_current(
        &mut self,
        source: &dyn ObjectSource,
        path: &Path,
        recheck_final: bool,
    ) -> Result<Resolved, AppError> {
        let segs = segments(path);
        let mut confirmed_kind = None;
        // The storage (index 0) is read too: it is not renamed, but its ID can change within a
        // session (a card taken out and put back), and a write with no other lookup on the way
        // would then create under a dead ID. Its parent (the device) is not recorded, so its
        // name alone is compared.
        for i in 0..segs.len() {
            let key = key_of(&segs[..=i]);
            let Some(id) = self.map.get(&key).cloned() else {
                break;
            };
            let above = self.map.get(&key_of(&segs[..i])).cloned();
            let confirmed = match source.object(&id) {
                Ok(o) => {
                    let same_parent = match (&o.parent_id, &above) {
                        (Some(actual), Some(recorded)) => actual == recorded,
                        _ => true,
                    };
                    (o.name == segs[i] && same_parent).then_some(o.kind)
                }
                Err(AppError::PathNotFound(_)) => None,
                Err(e) => return Err(e),
            };
            let Some(kind) = confirmed else {
                self.invalidate(Path::new(&key));
                self.forget_listing_of_parent(Path::new(&key));
                break;
            };
            confirmed_kind = (i + 1 == segs.len()).then_some(kind);
        }
        let mut resolved = match self.resolve(source, path) {
            Err(AppError::PathNotFound(missing)) => {
                let k = (1..segs.len())
                    .rev()
                    .find(|&len| self.map.contains_key(&key_of(&segs[..len])))
                    .unwrap_or(0);
                let recheck = k < segs.len() && (k + 1 < segs.len() || recheck_final);
                if recheck && self.listed.remove(&key_of(&segs[..k])) {
                    self.resolve(source, path)?
                } else {
                    return Err(AppError::PathNotFound(missing));
                }
            }
            other => other?,
        };
        if confirmed_kind.is_some() {
            resolved.kind = confirmed_kind;
            resolved.from_cache = false;
        }
        Ok(resolved)
    }

    /// Resolves again without using the cache (for looking up again when the final ID was stale).
    pub(crate) fn resolve_fresh(
        &mut self,
        source: &dyn ObjectSource,
        path: &Path,
    ) -> Result<Resolved, AppError> {
        self.invalidate(path);
        let segs = segments(path);
        self.walk(source, &segs, false).map_err(WalkError::into_app)
    }

    fn walk(
        &mut self,
        source: &dyn ObjectSource,
        segs: &[String],
        use_cache: bool,
    ) -> Result<Resolved, WalkError> {
        if segs.is_empty() {
            return Ok(Resolved {
                id: ROOT_ID.to_string(),
                from_cache: false,
                kind: None,
            });
        }
        // Look for the longest prefix in the cache (if the whole path hits, return it as it is).
        let mut start = 0usize;
        let mut current = ROOT_ID.to_string();
        if use_cache {
            for len in (1..=segs.len()).rev() {
                if let Some(id) = self.map.get(&key_of(&segs[..len])) {
                    if len == segs.len() {
                        return Ok(Resolved {
                            id: id.clone(),
                            from_cache: true,
                            kind: None,
                        });
                    }
                    start = len;
                    current = id.clone();
                    break;
                }
            }
        }
        // The name is not in an enumerated folder (the longest match stopped there) = absent.
        if use_cache && self.listed.contains(&key_of(&segs[..start])) {
            return Err(WalkError::App(AppError::PathNotFound(key_of(segs))));
        }
        let mut kind = None;
        for depth in start..segs.len() {
            let children = match source.children(&current) {
                Ok(children) => children,
                // The children of a cache-derived ID could not be looked up = a stale ID is
                // suspected.
                Err(_) if depth == start && start > 0 => {
                    return Err(WalkError::StaleCache(start));
                }
                Err(e) => return Err(WalkError::App(e)),
            };
            let parent_key = key_of(&segs[..depth]);
            self.record_children(Path::new(&parent_key), &children);
            // No storage at all below the device root: not "absent" but "not visible" (#3341).
            if depth == 0 && children.is_empty() {
                return Err(WalkError::App(AppError::DeviceStorageUnavailable(
                    source.device_name(),
                )));
            }
            let Some(next) = children
                .iter()
                .find(|c| c.kind != WpdObjectKind::Unreadable && c.name == segs[depth])
            else {
                // If unreadable children remain, one of them may be the name being looked for.
                // Asserting "absent" would make `try_exists` answer that a real object is absent,
                // skip the overwrite confirmation and proceed to a new creation (review of
                // PR #2753). It is made an I/O error meaning "cannot be decided".
                if children.iter().any(|c| c.kind == WpdObjectKind::Unreadable) {
                    return Err(WalkError::App(AppError::Io(
                        ErrorDetail::key_with(
                            "error-detail-existence-unconfirmed",
                            vec![("path", key_of(segs)), ("parent", key_of(&segs[..depth]))],
                        )
                        .into_io(std::io::ErrorKind::Other),
                    )));
                }
                return Err(WalkError::App(AppError::PathNotFound(key_of(segs))));
            };
            if depth + 1 < segs.len() && !next.kind.is_container() {
                return Err(WalkError::App(AppError::PathNotFound(key_of(segs))));
            }
            current = next.id.clone();
            kind = Some(next.kind);
        }
        Ok(Resolved {
            id: current,
            from_cache: false,
            kind,
        })
    }
}

enum WalkError {
    /// The cache-derived ID for the first `n` elements could not be used.
    StaleCache(usize),
    App(AppError),
}

impl WalkError {
    fn into_app(self) -> AppError {
        match self {
            // The lookup again does not use the cache either, so this normally does not come here.
            // If it does, it is treated as absent.
            Self::StaleCache(_) => AppError::PathNotFound(String::new()),
            Self::App(e) => e,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A fake object tree. It counts the calls of `children` and `object`.
    struct FakeTree {
        nodes: RefCell<HashMap<String, Vec<WpdObject>>>,
        calls: RefCell<Vec<String>>,
        /// The IDs asked of `object`.
        reads: RefCell<Vec<String>>,
        /// IDs whose `object` read fails with an I/O error (a locked screen).
        unreadable: RefCell<HashSet<String>>,
        /// A device that does not report the parent ID.
        hide_parent: std::cell::Cell<bool>,
    }

    fn obj(id: &str, name: &str, kind: WpdObjectKind) -> WpdObject {
        WpdObject {
            id: id.to_string(),
            name: name.to_string(),
            kind,
            size: 0,
            modified: None,
            parent_id: None,
        }
    }

    impl FakeTree {
        /// DEVICE → s1 (`内部共有ストレージ`) → f1 (`DCIM`) → f2 (`Camera`) → p1 (`a.jpg`)
        fn sample() -> Self {
            let mut nodes = HashMap::new();
            nodes.insert(
                ROOT_ID.to_string(),
                vec![obj("s1", "内部共有ストレージ", WpdObjectKind::Storage)],
            );
            nodes.insert(
                "s1".to_string(),
                vec![
                    obj("f1", "DCIM", WpdObjectKind::Folder),
                    obj("x1", "memo.txt", WpdObjectKind::File),
                ],
            );
            nodes.insert(
                "f1".to_string(),
                vec![obj("f2", "Camera", WpdObjectKind::Folder)],
            );
            nodes.insert(
                "f2".to_string(),
                vec![obj("p1", "a.jpg", WpdObjectKind::File)],
            );
            Self {
                nodes: RefCell::new(nodes),
                calls: RefCell::new(Vec::new()),
                reads: RefCell::new(Vec::new()),
                unreadable: RefCell::new(HashSet::new()),
                hide_parent: std::cell::Cell::new(false),
            }
        }
    }

    impl ObjectSource for FakeTree {
        fn device_name(&self) -> String {
            "Phone".to_string()
        }

        fn children(&self, parent_id: &str) -> Result<Vec<WpdObject>, AppError> {
            self.calls.borrow_mut().push(parent_id.to_string());
            self.nodes
                .borrow()
                .get(parent_id)
                .cloned()
                .ok_or_else(|| AppError::PathNotFound(parent_id.to_string()))
        }

        /// The object with its parent ID = the ID whose child list holds it.
        fn object(&self, id: &str) -> Result<WpdObject, AppError> {
            self.reads.borrow_mut().push(id.to_string());
            if self.unreadable.borrow().contains(id) {
                return Err(AppError::Io(std::io::Error::other("locked")));
            }
            self.nodes
                .borrow()
                .iter()
                .find_map(|(parent, list)| {
                    list.iter().find(|o| o.id == id).map(|o| WpdObject {
                        parent_id: (!self.hide_parent.get()).then(|| parent.clone()),
                        ..o.clone()
                    })
                })
                .ok_or_else(|| AppError::PathNotFound(id.to_string()))
        }
    }

    /// Names are checked one level at a time to reach the ID. Japanese names are compared as they
    /// are, passed straight through.
    #[test]
    fn resolves_by_name_from_root() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let got = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera/a.jpg"))
            .unwrap();
        assert_eq!(
            got,
            Resolved {
                id: "p1".into(),
                from_cache: false,
                kind: Some(WpdObjectKind::File)
            }
        );
    }

    /// The root is the device object itself (no enumeration).
    #[test]
    fn root_is_device_object() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        assert_eq!(cache.resolve(&tree, Path::new("/")).unwrap().id, ROOT_ID);
        assert!(tree.calls.borrow().is_empty());
    }

    /// The second time it returns from the cache without enumerating, and tells that it may be
    /// stale through `from_cache`.
    #[test]
    fn second_resolve_uses_cache() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let path = Path::new("/内部共有ストレージ/DCIM");
        cache.resolve(&tree, path).unwrap();
        let before = tree.calls.borrow().len();
        let got = cache.resolve(&tree, path).unwrap();
        assert_eq!(tree.calls.borrow().len(), before);
        assert!(got.from_cache);
        assert_eq!(got.id, "f1");
    }

    /// When an intermediate cached ID is stale (it was recreated on the device side), it is looked
    /// up again from the root exactly once.
    #[test]
    fn stale_prefix_is_refetched_once() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM"))
            .unwrap();
        // DCIM was recreated on the device side, from f1 to f9.
        {
            let mut nodes = tree.nodes.borrow_mut();
            let camera = nodes.remove("f1").unwrap();
            nodes.insert("f9".into(), camera);
            nodes.insert("s1".into(), vec![obj("f9", "DCIM", WpdObjectKind::Folder)]);
        }
        tree.calls.borrow_mut().clear();
        let got = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera"))
            .unwrap();
        assert_eq!(got.id, "f2");
        // It fails once with f1 (stale), and looks up again from the root as DEVICE → s1 → f9.
        assert_eq!(
            *tree.calls.borrow(),
            vec!["f1", ROOT_ID, "s1", "f9"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
    }

    /// A name that does not exist is `PathNotFound` (a kind with which `try_exists` can state
    /// "does not exist").
    #[test]
    fn missing_name_is_path_not_found() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let err = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/Music"))
            .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// A root with no storage (USB use "Charge only") is "storage not visible", not "absent".
    ///
    /// **Fails when**: the walk answers `PathNotFound` (the existence check would then move the
    /// tab to the device root) or loses the device name.
    #[test]
    fn root_without_storage_is_unavailable_not_missing() {
        let tree = FakeTree::sample();
        tree.nodes.borrow_mut().insert(ROOT_ID.into(), Vec::new());
        let mut cache = ObjectIdCache::default();
        let err = cache.resolve(&tree, Path::new("/S/Pictures")).unwrap_err();
        assert!(
            matches!(&err, AppError::DeviceStorageUnavailable(n) if n == "Phone"),
            "{err:?}"
        );
    }

    /// A root recorded as empty is not trusted: it is enumerated again, so the storage that comes
    /// back with "File transfer" is found with the same cache.
    ///
    /// **Fails when**: the listed-record shortcut answers `PathNotFound`, or the stale empty record
    /// is trusted after the storage returned.
    #[test]
    fn recorded_empty_root_is_enumerated_again() {
        let tree = FakeTree::sample();
        tree.nodes.borrow_mut().insert(ROOT_ID.into(), Vec::new());
        let mut cache = ObjectIdCache::default();
        cache.record_children(Path::new("/"), &[]);
        let err = cache.resolve(&tree, Path::new("/S/Pictures")).unwrap_err();
        assert!(
            matches!(err, AppError::DeviceStorageUnavailable(_)),
            "{err:?}"
        );

        {
            let mut nodes = tree.nodes.borrow_mut();
            nodes.insert(ROOT_ID.into(), vec![obj("s9", "S", WpdObjectKind::Storage)]);
            nodes.insert(
                "s9".into(),
                vec![obj("p9", "Pictures", WpdObjectKind::Folder)],
            );
        }
        let got = cache.resolve(&tree, Path::new("/S/Pictures")).unwrap();
        assert_eq!(got.id, "p9");
    }

    /// The measured case starts from a cache that already holds the open folder: when the root
    /// then shows no storage, both ways back to the device — a fresh lookup (`with_object` after a
    /// stale final ID) and the re-walk after a stale prefix (`StaleCache`) — end in "storage not
    /// visible", while the cached ID itself is still returned from the record.
    ///
    /// **Fails when**: `resolve_fresh` or the `StaleCache` re-walk answers `PathNotFound` (for
    /// example through `WalkError::into_app`), which would bring back the move to the device root.
    #[test]
    fn cached_folder_reaches_unavailable_through_fresh_and_stale_lookups() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let path = Path::new("/内部共有ストレージ/DCIM");
        assert_eq!(cache.resolve(&tree, path).unwrap().id, "f1");
        {
            let mut nodes = tree.nodes.borrow_mut();
            nodes.insert(ROOT_ID.into(), Vec::new());
            nodes.remove("s1");
            nodes.remove("f1");
        }
        // The full path is still answered from the record (no device round trip).
        let cached = cache.resolve(&tree, path).unwrap();
        assert!(cached.from_cache, "{cached:?}");
        // Below it, the cached prefix `f1` cannot be enumerated: the `StaleCache` re-walk.
        let err = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/x"))
            .unwrap_err();
        assert!(
            matches!(err, AppError::DeviceStorageUnavailable(_)),
            "{err:?}"
        );
        // The lookup again after the cached final ID failed (`with_object`).
        let err = cache.resolve_fresh(&tree, path).unwrap_err();
        assert!(
            matches!(err, AppError::DeviceStorageUnavailable(_)),
            "{err:?}"
        );
    }

    /// With a storage visible, an absent name stays `PathNotFound` (the folder is really gone).
    ///
    /// **Fails when**: "absent" is dropped wholesale in favour of the new error.
    #[test]
    fn missing_name_under_a_visible_storage_is_still_not_found() {
        let tree = FakeTree::sample();
        tree.nodes
            .borrow_mut()
            .insert(ROOT_ID.into(), vec![obj("s1", "S", WpdObjectKind::Storage)]);
        tree.nodes.borrow_mut().insert("s1".into(), Vec::new());
        let mut cache = ObjectIdCache::default();
        let err = cache.resolve(&tree, Path::new("/S/Pictures")).unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        // The storage name itself is absent while another storage is visible.
        let err = cache.resolve(&tree, Path::new("/T/x")).unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// It does not descend below a file (absent unless a folder of the same name exists).
    #[test]
    fn cannot_descend_into_file() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let err = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/memo.txt/x"))
            .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// Only the specified path and everything under it are discarded; siblings and parents remain.
    #[test]
    fn invalidate_drops_subtree_only() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera/a.jpg"))
            .unwrap();
        cache.invalidate(Path::new("/内部共有ストレージ/DCIM"));
        assert!(!cache.map.contains_key("/内部共有ストレージ/DCIM"));
        assert!(
            !cache
                .map
                .contains_key("/内部共有ストレージ/DCIM/Camera/a.jpg")
        );
        assert!(cache.map.contains_key("/内部共有ストレージ/memo.txt"));
        assert!(cache.map.contains_key("/内部共有ストレージ"));
    }

    /// A name not in an enumerated folder is answered as absent without enumerating again (the
    /// destination check of a copy does not look up a large folder again for every item).
    #[test]
    fn listed_folder_answers_absence_without_enumeration() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let dcim = Path::new("/内部共有ストレージ/DCIM");
        let id = cache.resolve(&tree, dcim).unwrap().id;
        let children = tree.children(&id).unwrap();
        cache.record_children(dcim, &children);
        tree.calls.borrow_mut().clear();
        let err = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/new.jpg"))
            .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        assert!(tree.calls.borrow().is_empty(), "{:?}", tree.calls.borrow());
    }

    /// A child found vanished on re-enumeration is discarded together with the records under it (a
    /// stale ID is not returned).
    #[test]
    fn relisting_drops_vanished_children() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera/a.jpg"))
            .unwrap();
        // DCIM vanished on the device side. Enumerate the storage again.
        cache.record_children(
            Path::new("/内部共有ストレージ"),
            &[obj("x1", "memo.txt", WpdObjectKind::File)],
        );
        assert!(!cache.map.contains_key("/内部共有ストレージ/DCIM"));
        assert!(
            !cache
                .map
                .contains_key("/内部共有ストレージ/DCIM/Camera/a.jpg")
        );
        assert!(!cache.listed.contains("/内部共有ストレージ/DCIM/Camera"));
        assert!(cache.map.contains_key("/内部共有ストレージ/memo.txt"));
    }

    /// A folder whose ID changed under the same name (renamed on the phone, a new one made under
    /// the name) loses the records under it, the "all children known" mark included; a re-listing
    /// that keeps the ID keeps them (PR #3349 review).
    ///
    /// **Fails when**: the old folder's children stay recorded under the new folder's path (an
    /// overwrite would pair them with the new folder), or every re-listing drops the subtree.
    #[test]
    fn changed_id_drops_the_old_subtree() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let photo = Path::new("/内部共有ストレージ/DCIM/Camera/a.jpg");
        cache.resolve(&tree, photo).unwrap();
        let storage = Path::new("/内部共有ストレージ");
        // The same IDs again: everything below stays.
        cache.record_children(
            storage,
            &[
                obj("f1", "DCIM", WpdObjectKind::Folder),
                obj("x1", "memo.txt", WpdObjectKind::File),
            ],
        );
        assert!(
            cache
                .map
                .contains_key("/内部共有ストレージ/DCIM/Camera/a.jpg")
        );
        assert!(cache.listed.contains("/内部共有ストレージ/DCIM"));
        // DCIM is now another folder.
        cache.record_children(
            storage,
            &[
                obj("f9", "DCIM", WpdObjectKind::Folder),
                obj("x1", "memo.txt", WpdObjectKind::File),
            ],
        );
        assert_eq!(cache.map["/内部共有ストレージ/DCIM"], "f9");
        assert!(!cache.map.contains_key("/内部共有ストレージ/DCIM/Camera"));
        assert!(
            !cache
                .map
                .contains_key("/内部共有ストレージ/DCIM/Camera/a.jpg")
        );
        assert!(!cache.listed.contains("/内部共有ストレージ/DCIM"));
        assert_eq!(cache.map["/内部共有ストレージ/memo.txt"], "x1");
    }

    /// `insert` (after a creation or a rename) follows the same rule: a new ID for the path drops
    /// the records under it.
    ///
    /// **Fails when**: `insert` writes the map directly, bypassing the rule.
    #[test]
    fn insert_with_a_new_id_drops_the_old_subtree() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera/a.jpg"))
            .unwrap();
        cache.insert(Path::new("/内部共有ストレージ/DCIM/Camera"), "f2".into());
        assert!(
            cache
                .map
                .contains_key("/内部共有ストレージ/DCIM/Camera/a.jpg")
        );
        cache.insert(Path::new("/内部共有ストレージ/DCIM/Camera"), "f7".into());
        assert_eq!(cache.map["/内部共有ストレージ/DCIM/Camera"], "f7");
        assert!(
            !cache
                .map
                .contains_key("/内部共有ストレージ/DCIM/Camera/a.jpg")
        );
    }

    /// In an enumeration with unreadable children mixed in, the parent is not marked "enumerated"
    /// (an unreadable child may really exist, so a missing name is not asserted "absent").
    #[test]
    fn unreadable_child_keeps_parent_unlisted() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        let dcim = Path::new("/内部共有ストレージ/DCIM");
        cache.resolve(&tree, dcim).unwrap();
        cache.record_children(
            dcim,
            &[
                obj("f2", "Camera", WpdObjectKind::Folder),
                obj("oB44", "oB44", WpdObjectKind::Unreadable),
            ],
        );
        assert!(!cache.listed.contains("/内部共有ストレージ/DCIM"));
        assert!(!cache.map.contains_key("/内部共有ストレージ/DCIM/oB44"));
        tree.calls.borrow_mut().clear();
        // It is not marked enumerated, so a missing name is confirmed by enumerating again.
        let _ = cache.resolve(&tree, Path::new("/内部共有ストレージ/DCIM/new.jpg"));
        assert!(!tree.calls.borrow().is_empty());
    }

    /// Even if the name is not found, in an enumeration where unreadable children remain, "absent"
    /// is not asserted (an I/O error meaning "cannot be decided"). Returning `PathNotFound` would
    /// make `try_exists` answer that a real object is absent.
    #[test]
    fn unreadable_sibling_makes_absence_undecidable() {
        let tree = FakeTree::sample();
        tree.nodes.borrow_mut().insert(
            "f1".into(),
            vec![
                obj("f2", "Camera", WpdObjectKind::Folder),
                obj("oB44", "oB44", WpdObjectKind::Unreadable),
            ],
        );
        let mut cache = ObjectIdCache::default();
        let err = cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/a.jpg"))
            .unwrap_err();
        assert!(matches!(err, AppError::Io(_)), "{err:?}");
        // A readable name can be resolved as it is.
        assert_eq!(
            cache
                .resolve(&tree, Path::new("/内部共有ストレージ/DCIM/Camera"))
                .unwrap()
                .id,
            "f2"
        );
    }

    /// `/S/x/a.txt` where `x` (ID `x9`) holds `a.txt` (`a9`); the sample's storage is `s1`.
    fn with_x() -> FakeTree {
        let tree = FakeTree::sample();
        {
            let mut nodes = tree.nodes.borrow_mut();
            nodes
                .get_mut("s1")
                .unwrap()
                .push(obj("x9", "x", WpdObjectKind::Folder));
            nodes.insert("x9".into(), vec![obj("a9", "a.txt", WpdObjectKind::File)]);
        }
        tree
    }

    const A_TXT: &str = "/内部共有ストレージ/x/a.txt";

    /// Another client renames `x` to `x-old` and makes a new `x` (new ID, as the device assigns).
    fn rename_x_and_make_new(tree: &FakeTree, new_children: Vec<WpdObject>) {
        let mut nodes = tree.nodes.borrow_mut();
        for o in nodes.get_mut("s1").unwrap().iter_mut() {
            if o.id == "x9" {
                o.name = "x-old".into();
            }
        }
        nodes
            .get_mut("s1")
            .unwrap()
            .push(obj("y9", "x", WpdObjectKind::Folder));
        nodes.insert("y9".into(), new_children);
    }

    /// A folder renamed away by another client and made again under the name is not the one
    /// written into (#3350): the ID survives a rename, so only a read of the object shows it.
    ///
    /// **Fails when**: the recorded ID of `x` is used without confirming its name (the old
    /// folder's `a.txt` is returned).
    #[test]
    fn renamed_folder_is_looked_up_again() {
        let tree = with_x();
        let mut cache = ObjectIdCache::default();
        assert_eq!(cache.resolve(&tree, Path::new(A_TXT)).unwrap().id, "a9");
        rename_x_and_make_new(&tree, vec![obj("b9", "a.txt", WpdObjectKind::File)]);
        let got = cache
            .resolve_current(&tree, Path::new(A_TXT), false)
            .unwrap();
        assert_eq!(got.id, "b9");
        assert_eq!(got.kind, Some(WpdObjectKind::File));
        assert_eq!(cache.map["/内部共有ストレージ/x"], "y9");
        // The new folder is empty: the name is absent (not the old folder's file).
        let tree = with_x();
        let mut cache = ObjectIdCache::default();
        cache.resolve(&tree, Path::new(A_TXT)).unwrap();
        rename_x_and_make_new(&tree, Vec::new());
        let err = cache
            .resolve_current(&tree, Path::new(A_TXT), false)
            .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// Only an ancestor of the destination was renamed.
    ///
    /// **Fails when**: only the last folder (`y`) is confirmed: its name and parent ID are still
    /// right while the folder above it is another one.
    #[test]
    fn renamed_ancestor_is_detected() {
        let tree = with_x();
        {
            let mut nodes = tree.nodes.borrow_mut();
            nodes.insert("x9".into(), vec![obj("yy", "y", WpdObjectKind::Folder)]);
            nodes.insert("yy".into(), vec![obj("a9", "a.txt", WpdObjectKind::File)]);
        }
        let path = Path::new("/内部共有ストレージ/x/y/a.txt");
        let mut cache = ObjectIdCache::default();
        assert_eq!(cache.resolve(&tree, path).unwrap().id, "a9");
        rename_x_and_make_new(&tree, vec![obj("y2", "y", WpdObjectKind::Folder)]);
        tree.nodes
            .borrow_mut()
            .insert("y2".into(), vec![obj("a2", "a.txt", WpdObjectKind::File)]);
        let got = cache.resolve_current(&tree, path, false).unwrap();
        assert_eq!(got.id, "a2");
        assert_eq!(cache.map["/内部共有ストレージ/x/y"], "y2");
    }

    /// A folder moved under another parent keeps its name.
    ///
    /// **Fails when**: the name alone is compared.
    #[test]
    fn folder_moved_under_another_parent_is_detected() {
        let tree = with_x();
        let mut cache = ObjectIdCache::default();
        cache.resolve(&tree, Path::new(A_TXT)).unwrap();
        {
            let mut nodes = tree.nodes.borrow_mut();
            // `x9` (still named `x`) now lives under DCIM; a new `x` is under the storage.
            nodes.get_mut("s1").unwrap().retain(|o| o.id != "x9");
            nodes
                .get_mut("f1")
                .unwrap()
                .push(obj("x9", "x", WpdObjectKind::Folder));
            nodes
                .get_mut("s1")
                .unwrap()
                .push(obj("y9", "x", WpdObjectKind::Folder));
            nodes.insert("y9".into(), Vec::new());
        }
        let err = cache
            .resolve_current(&tree, Path::new(A_TXT), false)
            .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        assert_eq!(cache.map["/内部共有ストレージ/x"], "y9");
    }

    /// Renamed with no new folder under the name.
    ///
    /// **Fails when**: the old folder's contents are answered, or the name is reported found.
    #[test]
    fn renamed_folder_without_a_new_one_is_not_found() {
        let tree = with_x();
        let mut cache = ObjectIdCache::default();
        cache.resolve(&tree, Path::new(A_TXT)).unwrap();
        for o in tree.nodes.borrow_mut().get_mut("s1").unwrap() {
            if o.id == "x9" {
                o.name = "x-old".into();
            }
        }
        let err = cache
            .resolve_current(&tree, Path::new(A_TXT), false)
            .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        assert!(!cache.map.contains_key("/内部共有ストレージ/x"));
        assert!(!cache.map.contains_key(A_TXT));
    }

    /// A level that cannot be read (locked screen) fails the lookup instead of passing on the
    /// recorded ID.
    ///
    /// **Fails when**: a read error is treated as "unchanged" (the write would go on unchecked)
    /// or as absence.
    #[test]
    fn unreadable_level_is_an_error() {
        let tree = with_x();
        let mut cache = ObjectIdCache::default();
        cache.resolve(&tree, Path::new(A_TXT)).unwrap();
        tree.unreadable.borrow_mut().insert("x9".into());
        let err = cache
            .resolve_current(&tree, Path::new(A_TXT), false)
            .unwrap_err();
        assert!(matches!(err, AppError::Io(_)), "{err:?}");
        // Nothing was dropped on the way: the record is as it was.
        assert_eq!(cache.map["/内部共有ストレージ/x"], "x9");
    }

    /// An intact record costs one read per level (the storage included) and no enumeration.
    ///
    /// **Fails when**: a level is read twice (the final one included), skipped, or enumerated.
    #[test]
    fn each_recorded_level_is_read_once() {
        let tree = FakeTree::sample();
        let path = Path::new("/内部共有ストレージ/DCIM/Camera/a.jpg");
        let mut cache = ObjectIdCache::default();
        cache.resolve(&tree, path).unwrap();
        tree.calls.borrow_mut().clear();
        let got = cache.resolve_current(&tree, path, false).unwrap();
        assert_eq!(got.id, "p1");
        assert_eq!(got.kind, Some(WpdObjectKind::File));
        assert_eq!(*tree.reads.borrow(), vec!["s1", "f1", "f2", "p1"]);
        assert!(tree.calls.borrow().is_empty(), "{:?}", tree.calls.borrow());
    }

    /// A storage whose ID changed within the session (a card taken out and put back) is looked
    /// up again: a write has no other lookup that would notice the dead ID.
    ///
    /// A new name right under the storage has no recorded level below it whose parent ID would
    /// show the change, so the storage itself must be read.
    ///
    /// **Fails when**: the storage level is not confirmed (the dead `s1` stays the recorded
    /// parent a new file would be created in).
    #[test]
    fn storage_with_a_new_id_is_looked_up_again() {
        let tree = FakeTree::sample();
        let mut cache = ObjectIdCache::default();
        cache
            .resolve(&tree, Path::new("/内部共有ストレージ/DCIM"))
            .unwrap();
        let path = Path::new("/内部共有ストレージ/new.txt");
        {
            let mut nodes = tree.nodes.borrow_mut();
            let children = nodes.remove("s1").unwrap();
            nodes.insert(
                ROOT_ID.into(),
                vec![obj("s2", "内部共有ストレージ", WpdObjectKind::Storage)],
            );
            nodes.insert("s2".into(), children);
        }
        assert!(matches!(
            cache.resolve_current(&tree, path, false),
            Err(AppError::PathNotFound(_))
        ));
        assert_eq!(cache.map["/内部共有ストレージ"], "s2");
    }

    /// A device that does not report the parent ID is checked by name only.
    ///
    /// **Fails when**: a missing parent ID counts as a mismatch (every write would enumerate), or
    /// the name check is dropped with it.
    #[test]
    fn missing_parent_id_checks_the_name_only() {
        let tree = with_x();
        tree.hide_parent.set(true);
        let mut cache = ObjectIdCache::default();
        cache.resolve(&tree, Path::new(A_TXT)).unwrap();
        tree.calls.borrow_mut().clear();
        assert_eq!(
            cache
                .resolve_current(&tree, Path::new(A_TXT), false)
                .unwrap()
                .id,
            "a9"
        );
        assert!(tree.calls.borrow().is_empty());
        rename_x_and_make_new(&tree, vec![obj("b9", "a.txt", WpdObjectKind::File)]);
        assert_eq!(
            cache
                .resolve_current(&tree, Path::new(A_TXT), false)
                .unwrap()
                .id,
            "b9"
        );
    }

    /// Either notation, `/` or `\`, hits the same key.
    #[test]
    fn separators_are_interchangeable() {
        assert_eq!(
            segments(Path::new("\\内部共有ストレージ\\DCIM")),
            segments(Path::new("/内部共有ストレージ/DCIM/"))
        );
    }

    /// A folder renamed away and back is found again: the record's absence of an intermediate
    /// folder is not trusted for a write.
    ///
    /// **Fails when**: the absence recorded while the folder was away answers the later lookup.
    #[test]
    fn folder_renamed_back_is_found_again() {
        let tree = with_x();
        let mut cache = ObjectIdCache::default();
        cache.resolve(&tree, Path::new(A_TXT)).unwrap();
        for o in tree.nodes.borrow_mut().get_mut("s1").unwrap().iter_mut() {
            if o.id == "x9" {
                o.name = "x-old".into();
            }
        }
        let err = cache
            .resolve_current(&tree, Path::new(A_TXT), false)
            .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        for o in tree.nodes.borrow_mut().get_mut("s1").unwrap().iter_mut() {
            if o.id == "x9" {
                o.name = "x".into();
            }
        }
        let got = cache
            .resolve_current(&tree, Path::new(A_TXT), false)
            .unwrap();
        assert_eq!(got.id, "a9");
    }

    /// The final name absent in an enumerated folder is answered from the record for a file write
    /// and looked up again only when asked (a folder creation).
    ///
    /// **Fails when**: file writes enumerate per name, or `recheck_final` does not enumerate.
    #[test]
    fn final_name_absent_in_the_record_is_rechecked_only_when_asked() {
        let tree = with_x();
        let mut cache = ObjectIdCache::default();
        let path = Path::new("/内部共有ストレージ/x/new.txt");
        // Enumerates `x`, so it is recorded as listed with the name absent.
        assert!(cache.resolve(&tree, path).is_err());
        tree.nodes.borrow_mut().get_mut("x9").unwrap().push(obj(
            "n9",
            "new.txt",
            WpdObjectKind::File,
        ));
        tree.calls.borrow_mut().clear();
        let err = cache.resolve_current(&tree, path, false).unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        assert!(tree.calls.borrow().is_empty(), "{:?}", tree.calls.borrow());
        let got = cache.resolve_current(&tree, path, true).unwrap();
        assert_eq!(got.id, "n9");
        assert_eq!(tree.calls.borrow().len(), 1, "{:?}", tree.calls.borrow());
    }
}
