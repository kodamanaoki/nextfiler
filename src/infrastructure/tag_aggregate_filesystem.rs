//! A read-only pseudo file system that supplies the cross-cutting aggregation of a tag
//! (`tag://{id}`) (#1318).
//!
//! When a tag is selected from the tree's "Tags" section, the **real entities in every location**
//! carrying that tag line up in a single list. What the assignment table ([`TagManager`]) holds is
//! the canonical URL of an item (#1317), so this module restores it with
//! [`VirtualPath::from_string`], **resolves the source file system for each item**, and fetches the
//! real entity with `get_item`.
//!
//! # Difference from `pinned://`
//!
//! The "Tags" section heading (`tag://`) itself has the same shape as `pinned://`, and injecting
//! [`build_tag_children`] into
//! [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem) is enough. What
//! differs is **its children** — the destination of a pin's child ends at a real-entity folder, but
//! a tag's child becomes `tag://{id}`, **one more level of synthetic view**. This module exists for
//! that one level.
//!
//! Also, `build_pinned_children` returns every item with `FileType::Directory` fixed and size 0
//! (which works because pins are only folders). Tags mainly target files, so the type, size and
//! date must be filled in from the real entity, or the list cannot be used. **It is not stored**
//! — values copied into `tags.toml` go stale through an update by another process, and the screen
//! lies. In the first place, the requirement "drop a key whose real entity is gone from the
//! listing" requires `get_item`, so copying would not reduce the round trips.
//!
//! # Dispatch convention for the path argument
//!
//! It takes the same form as [`SearchFileSystem`](crate::infrastructure::search_filesystem). If the
//! given path is **its own aggregation location** (`tag://{id}`), it answers synthetically;
//! otherwise (the real-entity path of a result item) it **delegates to that item's own FS**.
//! Without delegation it would "return the whole aggregation for any path", and a recursive listing
//! (`collect_directory`) would recurse infinitely.
//!
//! The difference is the delegation target: there it is one base FS, here it is **resolved per
//! path** ([`LocationFileSystemResolver`]). A tag's list has local and cloud items side by side.
//!
//! # Why it has no capability accessors
//!
//! `as_writable()` / `as_shell_actionable()` and the like **take no path argument**. In a list
//! where the FS differs per item, there is no deciding which FS's capability to return — if the
//! first item's FS were returned, the second and later items would be silently processed by another
//! FS's implementation. So all of them are `None` (the default), and the operations that need
//! per-item resolution are done **on the caller's side**:
//!
//! - Copy / move … the `is_cross_fs_listing` route (#1644) resolves the FS per item.
//! - Open (execute, external open) … `FileExecuteController` looks up the item's FS with the same
//!   decision.
//! - Delete … `DeleteJob` receives the source FS of each item, regroups them per FS and deletes
//!   (#1757). The collection of targets is a single place, `selection_transfer_sources`, the same
//!   as for copy / move.
//!
//! Pasting or creating **into** the aggregation view is a place with no real entity, so the
//! presentation layer rejects it beforehand (`has_real_dest`).

use crate::application::tag_manager::TagManager;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink, RelativeLocation};
use crate::domain::fs_resolver::{LocationFileSystemResolver, ScopedLocationResolver};
use crate::domain::tag::{Tag, TagId, TagStore};
use crate::domain::virtual_path::{TAG_URL_PREFIX, VirtualPath, is_pseudo_root_path};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The pseudo path of the "Tags" section heading. It is the scheme prefix (the single definition in
/// domain) itself.
///
/// Unlike `pinned://` etc., it **does not create a separate spelling**, because the hierarchy is
/// expressed with the same scheme as the aggregation location `tag://{id}` (see
/// [`TAG_URL_PREFIX`] for details).
pub const TAG_ROOT_PATH: &str = TAG_URL_PREFIX;

/// The number of items pushed to the sink at one time. A cloud item costs one round trip each, so
/// instead of waiting until all are ready, those that have arrived are put into the list first (the
/// same contract as the streaming listing of #533).
const BATCH_SIZE: usize = 32;

/// Builds the items directly under the "Tags" section (`tag://`) = the defined tags, in display
/// order (creation order).
///
/// The destination is `tag://{id}`. The **ID, not the name, is carried** so that renaming does not
/// change the destination (the same reason #1317 made the assignment table refer to IDs) — a
/// location left in a tab or history does not get lost just because the tag was renamed.
pub fn build_tag_children(store: &Option<Arc<TagManager>>) -> Vec<FileItem> {
    let Some(store) = store else {
        return Vec::new();
    };
    store
        .tags()
        .into_iter()
        .map(|tag| {
            let label = tag_label(&tag);
            FileItem::new(
                label,
                PathBuf::from(tag_location(&tag.id)),
                FileType::Directory,
                0,
                None,
                0,
            )
        })
        .collect()
}

/// The aggregation location string of one tag (`tag://{id}`).
fn tag_location(id: &TagId) -> String {
    format!("{TAG_URL_PREFIX}{id}")
}

/// The display name for the **surfaces that present a tag as a place or a choice** (#1769). For a
/// temporary tag it returns `tag-temporary-label` (`{ $name } (temporary)`), otherwise the plain
/// name.
///
/// The surfaces that go through it are [`build_tag_children`] (directly under "Tags" in the tree)
/// and [`tag_display_name`] (via the tab name and breadcrumbs) — the places where a tag is chosen
/// as a place or a choice. **The item-side display** (badges, the "Tags" column and the info chip,
/// all of which use the `name` of the [`Tag`] returned by [`TagStore::tags_for`] /
/// [`TagStore::tags_for_item`] directly) and the `tag:` search (the condition check of `TagRule`)
/// keep the plain name — putting "(temporary)" every time in a place where dozens of them line up
/// on an item would be hard to read, and whether a tag is temporary has nothing to do with whether
/// a search condition matches.
pub fn tag_label(tag: &Tag) -> String {
    if tag.temporary {
        crate::fl!("tag-temporary-label", name = tag.name.as_str())
    } else {
        tag.name.clone()
    }
}

/// Looks up the **name** of a tag from the definition table (#1318). The URL `tag://{id}` holds
/// only the stable ID, so the name cannot be shown without going through here.
///
/// **Every route that shows the name goes through here** — the tab name (via [`tag_view_label`]),
/// the breadcrumbs (`breadcrumb::apply_tag_labels`), and the tree node ([`build_tag_children`]
/// takes the same value directly from `TagStore::tags()`).
///
/// If the definition is not found, it falls back to the ID. This is the route taken when the tag is
/// deleted while it is open, and the point is not to return an empty string (an item with no name
/// is hard for the rendering side to handle, #487).
///
/// A temporary tag (#1769) returns the display name passed through [`tag_label`] (`… (temporary)`).
pub fn tag_display_name(store: Option<&TagManager>, id: &TagId) -> String {
    store
        .and_then(|s| s.tags().into_iter().find(|t| &t.id == id))
        .map(|t| tag_label(&t))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| id.to_string())
}

/// The **display name of a tag aggregation location that makes sense on its own** (`Tag: 作業中`).
///
/// Used for the tab name and the name of `get_item`. **Only there does it need to show the context
/// "inside a tag" by itself** — a tab expresses a place on its own, so the name alone cannot be
/// told from an ordinary folder. The breadcrumbs and the tree use the plain name of
/// [`tag_display_name`], because the parent (the "Tags" heading) already shows the context (it does
/// not become `Tags > Tag: 作業中`).
pub fn tag_view_label(store: Option<&TagManager>, id: &TagId) -> String {
    let name = tag_display_name(store, id);
    crate::fl!("tag-view-name", name = name.as_str())
}

/// The loop limit when tracing a location back. Real path depths are far shallower than this, so
/// it takes effect only if an FS is added in the future that returns a `parent()` that does not
/// shrink (insurance).
const MAX_LOCATION_DEPTH: usize = 256;

/// Decides the separator character of the "Location" column (#1303) by the item's source.
///
/// The backslash world is physical paths, archive-internal paths and the shell namespace; the rest
/// (URL-style clouds, SFTP / FTP / WebDAV / S3) use `/`.
fn location_separator(vpath: &VirtualPath) -> char {
    match vpath {
        VirtualPath::Physical(_) | VirtualPath::Archive { .. } | VirtualPath::Shell(_) => '\\',
        _ => '/',
    }
}

/// Whether the location is a pseudo root — a section heading (`drives://` / `cloud://` / `tag://`
/// …) or a service pseudo root (`onedrive-root://` / `sharepoint-root://` /
/// `sharepoint-site://`).
///
/// Both are expressed as a `Physical` holding a string with a scheme (#797), and the decision rides
/// on the single [`is_pseudo_root_path`]. They are **not places with a real entity**, so tracing a
/// location back stops one step before, and if the place traced back to is here, the location
/// itself is not shown.
fn is_section_root(vpath: &VirtualPath) -> bool {
    matches!(vpath, VirtualPath::Physical(p) if is_pseudo_root_path(p))
}

/// Splits a location into a "head that cannot be split back" and a "list of names" (#1772).
///
/// **It traces back with [`VirtualPath::parent`] / [`VirtualPath::file_name`] without splitting the
/// string.** The point is not to lose the boundary even on an FS that can put a separator in a name
/// (Google Drive can put `/` in a folder name), which `RelativeLocation::from_joined` cannot do
/// (#1645).
///
/// The trace stops one step before the section heading and takes that as the head — the drive root
/// `C:\`, the server root `sftp://alice@host:22/`, the SharePoint library root. The head can
/// contain a doubled separator (`://`) and so cannot be split back, so it is placed as the root of
/// [`RelativeLocation::absolute`].
fn decompose(location: &VirtualPath) -> (String, Vec<Arc<str>>) {
    let mut segments: Vec<Arc<str>> = Vec::new();
    let mut current = location.clone();
    for _ in 0..MAX_LOCATION_DEPTH {
        let Some(parent) = current.parent() else {
            break;
        };
        if is_section_root(&parent) {
            break;
        }
        let Some(name) = current.file_name() else {
            break;
        };
        segments.push(Arc::from(name.as_str()));
        current = parent;
    }
    segments.reverse();
    (current.address_bar_path(), segments)
}

/// The "location" of an item = the display of the parent location (#1303 / #1318). `None` for what
/// cannot be derived.
///
/// While the location of a search result is **relative to the origin**, the location of a tag
/// aggregation is **absolute**. There is no origin, so it cannot be made relative, and showing only
/// `docs` of `C:\work\docs` could not be told from a same-named folder on another drive.
///
/// # A head that cannot be split back is placed outside the segments (#1772)
///
/// [`RelativeLocation`] takes the **segment list as the truth** and derives the display by joining
/// them with the separator (#1645; a design so that the destination of a hierarchy-preserving copy
/// is not mixed up on an FS that can put a separator in a name). So **a notation that does not
/// return to the original by joining cannot be a segment** — in the URL form `sftp://host/…`, `://`
/// is a doubled separator, so splitting drops the empty segment and it turns into `sftp:/host/…`.
/// The same goes for the local `C:` and the UNC `\\server\share`; these are not "folder names".
///
/// So it **traces back with [`decompose`] without splitting**, placing the head that cannot be
/// split back as the root of [`RelativeLocation::absolute`] (display only) and the rest as a list
/// of true names.
///
/// Whether the derived display matches the original [`VirtualPath::address_bar_path`] is checked at
/// the end. The point is that it **keeps no allow-list per variant**, so even if an FS whose trace
/// does not mesh is added in the future, it falls to blank instead of showing a garbled string.
/// Only the trailing separator (the drive root `C:\`) is not held on the [`RelativeLocation`] side,
/// so it is dropped before the comparison.
///
/// # If the parent is a section heading, there is no location
///
/// A path with no ancestors falls here. The assignment key of a flat-ID cloud (Google Drive / Box)
/// is **the opaque ID of the item itself** (#1317), so looking up the parent jumps not to a place
/// with a real entity but to the "Cloud Drives" heading (`cloud://`). **It is not decided by the
/// variant name** — even for `gdrive://`, the location can be shown if the ancestor chain is
/// complete, so all that is looked at is "whether the parent is a heading".
///
/// Procuring the chain with the API and passing it through here again is the job of
/// [`item_location_or_ask_fs`], and **this function looks only at the path it is given** (#1778).
fn item_location_of(vpath: &VirtualPath) -> Option<RelativeLocation> {
    let parent = vpath.parent()?;
    if is_section_root(&parent) {
        return None;
    }
    let separator = location_separator(vpath);
    let (root, segments) = decompose(&parent);
    let location = RelativeLocation::absolute(&root, segments, separator)?;
    let display = parent.address_bar_path();
    (location.display() == display.trim_end_matches(separator)).then_some(location)
}

/// The "location" of one item. If it cannot be produced from the key alone, **the source FS is
/// asked to supply the ancestors** (#1778).
///
/// The assignment key of a flat-ID cloud (Google Drive / Box) is **the opaque ID of the item
/// itself** (#1317), so tracing back from the key alone lands on the "Cloud Drives" heading. The
/// ancestors cannot be known without calling the API — that entry is
/// [`FileSystem::resolve_virtual_path`], and here **the same [`item_location_of`] is applied to its
/// return value**. The point is not to have two ways of deriving a location; if each FS wrote a
/// different construction, only one of them would get fixed and the spelling would split (#1645 /
/// #1757).
///
/// The supplement is requested **only when the key alone could not produce it**. It adds round
/// trips per item (Box once regardless of depth, Google Drive as many as the number of levels =
/// shared by the ancestor cache), so it is not fired even at a path whose ancestors are complete.
/// On an FS that cannot supply, the pass-through default implementation returns the same value, so
/// it becomes `None` again and stays blank.
fn item_location_or_ask_fs(
    fs: &Arc<dyn FileSystem>,
    vpath: &VirtualPath,
) -> Option<RelativeLocation> {
    item_location_of(vpath).or_else(|| item_location_of(&fs.resolve_virtual_path(vpath.clone())))
}

/// A read-only pseudo file system that gathers and shows the items carrying one tag from every
/// location.
pub struct TagAggregateFileSystem {
    /// The assignment table. It is looked up again on every listing (assigning and removing can
    /// also happen from another pane).
    store: Arc<TagManager>,
    /// The tag this view is looking at.
    tag: TagId,
    /// The entry that resolves the source FS of each item. **This view itself is not included among
    /// the resolution targets**, so a cycle where the delegation comes back to itself cannot occur
    /// by construction (see `SchemeLocationResolver`).
    resolver: Arc<dyn LocationFileSystemResolver>,
}

impl TagAggregateFileSystem {
    pub fn new(
        store: Arc<TagManager>,
        tag: TagId,
        resolver: Arc<dyn LocationFileSystemResolver>,
    ) -> Self {
        Self {
            store,
            tag,
            resolver,
        }
    }

    /// The location string of this view itself.
    fn own_location(&self) -> String {
        tag_location(&self.tag)
    }

    /// Whether the given path is this view itself. If false, it is the real-entity path of a result
    /// item and is delegated.
    ///
    /// **It is not a prefix match.** If this FS took on another tag that merely starts with
    /// `tag://` (`tag://t2`), the contents of a tag different from the one that is open would be
    /// returned. The check is only for itself, a single point.
    fn is_own_location(&self, path: &Path) -> bool {
        path.to_string_lossy() == self.own_location()
    }

    /// The display name (the tab name and the name of `get_item`). If the definition is gone, it
    /// falls back to the ID.
    ///
    /// This route is taken when the tag is deleted while it is open. The point is not to return an
    /// empty string, because an item with no name is hard for the rendering side to handle (#487).
    fn label(&self) -> String {
        tag_view_label(Some(&self.store), &self.tag)
    }

    /// Resolves a real-entity path (a result item) to that item's own FS and the FS boundary path.
    ///
    /// `tag://…` **must not come here**. If it does (an aggregation URL was written in a
    /// hand-edited `tags.toml`, etc.), it is stopped with an explicit error — passing it through
    /// would make the resolution come back to itself, and `collect_directory` would recurse
    /// infinitely.
    ///
    /// The resolution is `resolve_location_unverified`, which has no existence gatekeeper (#2142).
    /// `resolve_location` first checks "whether the path exists" for archives and the shell, so
    /// together with the delegate's methods (`get_item` / `try_exists` / `open_read`…) it read the
    /// same archive twice. The answer on existence comes from each of the delegate's methods — for
    /// a path that does not exist, `try_exists` becomes `Ok(false)` rather than the gatekeeper's
    /// `Err(PathNotFound)` (the original contract of `try_exists`).
    fn delegate(&self, path: &Path) -> Result<(Arc<dyn FileSystem>, PathBuf), AppError> {
        let raw = path.to_string_lossy();
        let vpath = VirtualPath::from_string(&raw);
        if matches!(vpath, VirtualPath::TagQuery { .. }) {
            return Err(AppError::PathNotFound(raw.to_string()));
        }
        let fs = self.resolver.resolve_location_unverified(&vpath)?;
        Ok((fs, vpath.fs_boundary_path()))
    }

    /// Turns one assigned key into a [`FileItem`] to put in the list. `None` for what cannot be
    /// produced.
    ///
    /// `None` happens in 3 ways, and in every one **silently dropping it** is correct:
    ///
    /// - The key is the aggregation URL itself (a hand-edited `tags.toml`) … it is the entrance of
    ///   a recursion, so it is not let in.
    /// - The source FS cannot be resolved (a cloud not logged in, an unconfigured connection
    ///   destination) … if the whole list became an error for that one entry, even the local tags
    ///   would become invisible.
    /// - The real entity is absent (`get_item` fails) … an item that was moved or deleted. Cleaning
    ///   it up from `tags.toml` is the job of move following (#1319), and the listing only shows
    ///   the current state.
    ///
    /// The one that answers whether the real entity exists is `get_item`, once. The resolution is
    /// the gatekeeper-less `resolve_location_unverified` (#2142) — passing through the `try_exists`
    /// gatekeeper of `resolve_location` would make an `archive://` key read the archive twice per
    /// item.
    ///
    /// The resolution goes through `ScopedLocationResolver` (#2146). Within one listing, keys of
    /// the same archive (`archive_path`) share the archive FS — without sharing, N items in the
    /// same archive would create the archive FS N times, and for a nested archive the inner one
    /// would be written to a temporary file per item.
    fn item_for_key(
        &self,
        resolver: &mut ScopedLocationResolver<'_>,
        key: &str,
    ) -> Option<FileItem> {
        let vpath = VirtualPath::from_string(key);
        if matches!(vpath, VirtualPath::TagQuery { .. }) {
            return None;
        }
        let fs = resolver.resolve_unverified(&vpath).ok()?;
        let resolved = fs.get_item(&vpath.fs_boundary_path()).ok()?;

        // The path the row holds is **the assignment key itself** (the same convention as
        // `pinned://`). For a local item it is the absolute path of the real entity, so that double
        // click, transfer and role resolution work through the same route as an ordinary local
        // item. Anything else stays a canonical URL that can round-trip (`to_path_buf()` collapses
        // to an ID on GD / Box and loses information).
        //
        // **The chain supplemented for the location (#1778) must not be put here.** The identity
        // key of a synthetic list is derived from the row's path (`child_location_of` does
        // `from_string`), so if `gdrive://{id}` changed into
        // `gdrive://root:Google%20Drive/…/{id}:報告書`, it would no longer match the key of the
        // assignment table, and the badge and the tag removal on the aggregation view would
        // silently come off. The location is confined to the display-only `relative_dir`.
        let item_path = match &vpath {
            VirtualPath::Physical(p) => p.clone(),
            _ => PathBuf::from(vpath.to_canonical_url()),
        };
        // The name, type, size and date come from the real entity. **`resolved.path` is not used**
        // — what each FS puts in it differs (some FS return only the ID), so the location is
        // decided here.
        Some(
            FileItem::new(
                resolved.name,
                item_path,
                resolved.file_type,
                resolved.size,
                resolved.last_modified,
                resolved.attributes,
            )
            .with_created(resolved.created)
            // The subkind (#1873) is also carried from the real entity. If it is dropped, only when
            // the path of a Box bookmark is copied from this synthetic list does it go back to
            // `/file/{id}` (a 404 inside Box).
            .with_subkind(resolved.subkind)
            .with_relative_dir(item_location_or_ask_fs(&fs, &vpath)),
        )
    }
}

impl FileSystem for TagAggregateFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if !self.is_own_location(path) {
            return self
                .delegate(path)
                .and_then(|(fs, target)| fs.list_directory(&target, sink, cancel));
        }
        let mut batch: Vec<FileItem> = Vec::with_capacity(BATCH_SIZE);
        let mut scope = ScopedLocationResolver::new(self.resolver.as_ref());
        for key in self.store.items_with(&self.tag) {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Ok(());
            }
            let Some(item) = self.item_for_key(&mut scope, &key) else {
                continue;
            };
            batch.push(item);
            if batch.len() >= BATCH_SIZE {
                sink.push_batch(std::mem::take(&mut batch));
                batch.reserve(BATCH_SIZE);
            }
        }
        if !batch.is_empty() {
            sink.push_batch(batch);
        }
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        if self.is_own_location(path) {
            // It exists as long as the definition remains. Even with 0 assignments it can be opened
            // as an "empty tag" (if the place itself vanished because it is empty, it could not be
            // told from deletion).
            return Ok(self.store.tags().iter().any(|t| t.id == self.tag));
        }
        let (fs, target) = self.delegate(path)?;
        fs.try_exists(&target)
    }

    /// Each item's own FS answers in its own way (handles only for MEGA, #3471). The rows lie in
    /// different file systems, so they are asked one by one.
    fn try_exists_each(
        &self,
        paths: &[PathBuf],
        cancel: Option<&AtomicBool>,
        answered: &dyn Fn(usize),
    ) -> Vec<Result<bool, AppError>> {
        paths
            .iter()
            .map(|path| {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }
                if self.is_own_location(path) {
                    let answer = self.try_exists(path);
                    answered(1);
                    return answer;
                }
                let (fs, target) = self.delegate(path).inspect_err(|_| answered(1))?;
                fs.try_exists_each(&[target], cancel, answered)
                    .pop()
                    .unwrap_or(Err(AppError::OperationCancelled))
            })
            .collect()
    }

    /// Forwards to the item's own FS (#3386): the rows lie in folders of different file systems.
    fn name_equivalence_in(
        &self,
        dir: &Path,
        names: &[&str],
    ) -> crate::domain::file_system::NameEquivalence {
        match self.delegate(dir) {
            Ok((fs, target)) => fs.name_equivalence_in(&target, names),
            Err(_) => self.name_equivalence(),
        }
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_display_name(&self, path: &Path) -> Option<String> {
        if self.is_own_location(path) {
            return Some(self.label());
        }
        self.delegate(path)
            .ok()
            .and_then(|(fs, target)| fs.get_display_name(&target))
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        if self.is_own_location(path) {
            return Ok(FileItem::new(
                self.label(),
                path.to_path_buf(),
                FileType::Directory,
                0,
                None,
                0,
            ));
        }
        let (fs, target) = self.delegate(path)?;
        fs.get_item(&target)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (fs, target) = self.delegate(path)?;
        fs.open_read(&target)
    }

    /// Forwards to the item's own FS (#3213). A tag row points at the delegate's real entity, so the
    /// origin is whatever that FS answers — the default (Internet) would put a false mark on a local
    /// file copied out of a tag view. When the delegate cannot be resolved the origin cannot be told,
    /// so it is treated as Internet.
    fn fetched_copy_zone(&self, path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        match self.delegate(path) {
            Ok((fs, target)) => fs.fetched_copy_zone(&target),
            Err(_) => Some(crate::domain::zone_identifier::ZoneId::Internet),
        }
    }

    /// Forwards to the delegate as it is (#1387; the same reason as `open_read_bounded`).
    fn open_read_for_verify(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (fs, target) = self.delegate(path)?;
        fs.open_read_for_verify(&target)
    }

    /// Forwards to the delegate as it is (the same reason as #1091). With the default
    /// implementation (`open_read()` + `take()`), an item that is a file inside an archive would go
    /// back to a full extraction.
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (fs, target) = self.delegate(path)?;
        fs.open_read_bounded(&target, limit, cancel)
    }

    /// Forwards to the delegate as it is (#2187; the same reason as #1091). With the default
    /// implementation (`open_read()`), even when an item that has the tag list as its copy source
    /// is inside an archive, the whole route that asks for the key would vanish.
    fn open_read_with_password(
        &self,
        path: &Path,
        source: crate::domain::file_system::PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (fs, target) = self.delegate(path)?;
        fs.open_read_with_password(&target, source)
    }

    /// Forwards to the delegate as it is. The item points at the delegate's real entity, so the
    /// identifier is also looked up on the delegate.
    fn file_identity(&self, path: &Path) -> Option<crate::domain::file_system::FileIdentity> {
        let (fs, target) = self.delegate(path).ok()?;
        fs.file_identity(&target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{ItemSubkind, collect_directory};
    use crate::domain::tag::TagColor;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// A minimal FS that answers only for places with a real entity. It records the paths that come
    /// to `list_directory`, so that it can be confirmed that the delegation reached **that FS**.
    struct StubFs {
        /// Path → (type, size). A path not here fails in `get_item` (= no real entity).
        items: HashMap<String, (FileType, u64)>,
        /// Path → subkind (#1873). The default is empty = no item has one.
        subkinds: HashMap<String, ItemSubkind>,
        listed: Mutex<Vec<String>>,
        /// The paths that came to `try_exists` (#2142). Used to confirm that the aggregation side
        /// has not reimplemented the existence gatekeeper (it is never called during a listing).
        probed: Mutex<Vec<String>>,
        /// The paths that came to `get_item` (#2142). Used to confirm that it is exactly once per
        /// item.
        fetched: Mutex<Vec<String>>,
        /// If `true`, `try_exists` returns `Err` as a failure of the reader (for the delegation
        /// test of #2127; off by default).
        fail_exists: bool,
    }

    impl StubFs {
        fn new(items: &[(&str, FileType, u64)]) -> Arc<Self> {
            Arc::new(Self {
                items: items
                    .iter()
                    .map(|(p, t, s)| ((*p).to_string(), (*t, *s)))
                    .collect(),
                subkinds: HashMap::new(),
                listed: Mutex::new(Vec::new()),
                probed: Mutex::new(Vec::new()),
                fetched: Mutex::new(Vec::new()),
                fail_exists: false,
            })
        }

        /// An FS where the item at `path` has a subkind (equivalent to a Box bookmark, #1873).
        fn with_subkind(path: &str, subkind: ItemSubkind) -> Arc<Self> {
            Arc::new(Self {
                items: HashMap::from([(path.to_string(), (FileType::File, 0))]),
                subkinds: HashMap::from([(path.to_string(), subkind)]),
                listed: Mutex::new(Vec::new()),
                probed: Mutex::new(Vec::new()),
                fetched: Mutex::new(Vec::new()),
                fail_exists: false,
            })
        }

        /// An FS whose `try_exists` always returns `Err(Io)` (to check the delegate's failure).
        fn failing_exists() -> Arc<Self> {
            Arc::new(Self {
                items: HashMap::new(),
                subkinds: HashMap::new(),
                listed: Mutex::new(Vec::new()),
                probed: Mutex::new(Vec::new()),
                fetched: Mutex::new(Vec::new()),
                fail_exists: true,
            })
        }

        fn listed(&self) -> Vec<String> {
            self.listed.lock().unwrap().clone()
        }

        fn probed(&self) -> Vec<String> {
            self.probed.lock().unwrap().clone()
        }

        fn fetched(&self) -> Vec<String> {
            self.fetched.lock().unwrap().clone()
        }
    }

    impl FileSystem for StubFs {
        fn list_directory(
            &self,
            path: &Path,
            _sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.listed
                .lock()
                .unwrap()
                .push(path.to_string_lossy().to_string());
            Ok(())
        }

        fn exists(&self, path: &Path) -> bool {
            self.items.contains_key(path.to_string_lossy().as_ref())
        }

        fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
            self.probed
                .lock()
                .unwrap()
                .push(path.to_string_lossy().to_string());
            if self.fail_exists {
                return Err(AppError::Io(std::io::Error::from_raw_os_error(59)));
            }
            Ok(self.exists(path))
        }

        /// Recorded apart from `try_exists`, so that a test can tell which one was asked.
        fn try_exists_each(
            &self,
            paths: &[PathBuf],
            _cancel: Option<&AtomicBool>,
            answered: &dyn Fn(usize),
        ) -> Vec<Result<bool, AppError>> {
            answered(paths.len());
            let mut probed = self.probed.lock().unwrap();
            probed.extend(paths.iter().map(|p| format!("each {}", p.display())));
            paths.iter().map(|p| Ok(self.exists(p))).collect()
        }

        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }

        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            let key = path.to_string_lossy().to_string();
            self.fetched.lock().unwrap().push(key.clone());
            let Some((file_type, size)) = self.items.get(&key) else {
                return Err(AppError::PathNotFound(key));
            };
            let name = key.rsplit(['\\', '/']).next().unwrap_or(&key).to_string();
            Ok(
                FileItem::new(name, PathBuf::from(&key), *file_type, *size, None, 0)
                    .with_subkind(self.subkinds.get(&key).copied()),
            )
        }
    }

    /// A stub resolver that sorts FS by prefix. **A location matching none of them is an error**,
    /// which corresponds to a cloud not logged in or an unconfigured connection destination.
    ///
    /// Only `resolve_location_unverified` answers, and `resolve_location` is always `PathNotFound`
    /// (#2142). The resolution for archives and the shell has an existence gatekeeper, and if the
    /// aggregation side called that, it would read the archive twice per item. Fixing the shape
    /// that the gatekeeper rejects makes a mutation that returns the aggregation side's resolution
    /// entry to `resolve_location` turn red the tests in this module that **expect an item to
    /// appear / the delegation to reach the delegate** (tests that do not touch the resolution
    /// entry stay green even under the mutation).
    #[derive(Default)]
    struct StubResolver {
        by_prefix: Vec<(String, Arc<dyn FileSystem>)>,
        /// The canonical URLs of the locations that came to `resolve_location_unverified` (#2146).
        /// If `ScopedLocationResolver` shares the same archive, only one entry is accumulated here
        /// however many keys that archive has.
        resolved: Mutex<Vec<String>>,
    }

    impl StubResolver {
        fn with(mut self, prefix: &str, fs: Arc<dyn FileSystem>) -> Self {
            self.by_prefix.push((prefix.to_string(), fs));
            self
        }
    }

    impl LocationFileSystemResolver for StubResolver {
        fn resolve_location(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            Err(AppError::PathNotFound(format!(
                "existence gate rejected: {}",
                location.to_canonical_url()
            )))
        }

        fn resolve_location_unverified(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            let url = location.to_canonical_url();
            self.resolved.lock().unwrap().push(url.clone());
            match self
                .by_prefix
                .iter()
                .find(|(prefix, _)| url.starts_with(prefix.as_str()))
            {
                Some((_, fs)) => Ok(fs.clone()),
                None => Err(AppError::PathNotFound(url)),
            }
        }
    }

    /// A store with one tag and the assignments of `keys`.
    fn store_with(keys: &[&str]) -> (Arc<TagManager>, TagId) {
        let store = Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        for key in keys {
            store.assign(key, &tag);
        }
        (store, tag)
    }

    fn names(items: &[FileItem]) -> Vec<String> {
        let mut out: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        out.sort();
        out
    }

    fn local_url(path: &str) -> String {
        VirtualPath::from_string(path).to_canonical_url()
    }

    // ─── build_tag_children (the contents of the "Tags" heading) ─────────────────

    #[test]
    fn tag_children_point_at_the_id_not_the_name() {
        let store = Arc::new(TagManager::new());
        let first = store.create("作業中", TagColor::Red).id;
        let second = store.create("あとで読む", TagColor::Blue).id;
        let items = build_tag_children(&Some(store));

        // The display is the name, and the destination is the ID. This division keeps a rename from
        // changing the destination (#1317).
        assert_eq!(
            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["作業中", "あとで読む"],
            "lined up in definition order (creation order)"
        );
        assert_eq!(
            items
                .iter()
                .map(|i| i.path.to_string_lossy().to_string())
                .collect::<Vec<_>>(),
            vec![format!("tag://{first}"), format!("tag://{second}")]
        );
    }

    #[test]
    fn tag_children_are_empty_without_a_store() {
        assert!(build_tag_children(&None).is_empty());
    }

    /// A temporary tag (#1769) gets `tag-temporary-label` both in the item name directly under
    /// "Tags" and in the return value of `tag_display_name`. This checks that the labels of the
    /// surfaces that present it as a place or a choice agree.
    #[test]
    fn temporary_tags_are_labelled_in_children_and_display_name() {
        crate::tests::i18n::init_i18n();
        let store = Arc::new(TagManager::new());
        let temp = store
            .create_temporary(&["file:///C:/work/a.txt".to_string()])
            .unwrap();

        let items = build_tag_children(&Some(store.clone()));
        let expected = crate::fl!("tag-temporary-label", name = temp.name.as_str());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, expected);

        assert_eq!(tag_display_name(Some(&store), &temp.id), expected);
    }

    /// An ordinary tag keeps the plain name — `tag-temporary-label` is applied only to a temporary
    /// tag.
    #[test]
    fn plain_tags_keep_their_name() {
        let store = Arc::new(TagManager::new());
        let plain = store.create("作業中", TagColor::Red).id;

        let items = build_tag_children(&Some(store.clone()));
        assert_eq!(items[0].name, "作業中");
        assert_eq!(tag_display_name(Some(&store), &plain), "作業中");
    }

    // ─── Listing of the aggregation ───────────────────────────────────────────

    /// Assigned items line up in a single list **even when they span separate FS**. The type and
    /// size are filled in from the real entity (not fixed to directories like
    /// `build_pinned_children`).
    #[test]
    fn lists_items_across_filesystems_with_real_metadata() {
        let local = StubFs::new(&[(r"C:\work\report.txt", FileType::File, 42)]);
        let cloud = StubFs::new(&[("abc123", FileType::Directory, 0)]);
        let (store, tag) = store_with(&[&local_url(r"C:\work\report.txt"), "gdrive://abc123"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(
                StubResolver::default()
                    .with("file://", local)
                    .with("gdrive://", cloud),
            ),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["abc123", "report.txt"]);
        let report = items.iter().find(|i| i.name == "report.txt").unwrap();
        assert_eq!(report.file_type, FileType::File);
        assert_eq!(report.size, 42);
        // The row's path is **the item's own complete location** (for local, the absolute path of
        // the real entity).
        assert_eq!(report.path, PathBuf::from(r"C:\work\report.txt"));
        let cloud_item = items.iter().find(|i| i.name == "abc123").unwrap();
        assert_eq!(cloud_item.path, PathBuf::from("gdrive://abc123"));
    }

    /// A synthetic list **rebuilds** the `FileItem`, so the subkind (#1873) is also carried again
    /// from the real entity.
    ///
    /// If it is dropped, only when the path of a Box bookmark is copied from the aggregation view
    /// does it go back to `/file/{id}` (a 404 inside Box) — it is already fixed in an ordinary
    /// list, so the symptom is confined to this list.
    #[test]
    fn carries_the_subkind_from_the_real_item() {
        let cloud = StubFs::with_subkind("48284096920", ItemSubkind::Bookmark);
        let (store, tag) = store_with(&["box://48284096920"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("box://", cloud)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(
            items.iter().map(|i| i.subkind).collect::<Vec<_>>(),
            vec![Some(ItemSubkind::Bookmark)]
        );
    }

    /// A key whose real entity is gone drops out of the listing. The point is that **the rest
    /// appear**; if one missing entry made the whole list an error, a single vanished file would
    /// make the tag unusable.
    #[test]
    fn drops_keys_whose_entity_is_gone() {
        let local = StubFs::new(&[(r"C:\work\alive.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[
            &local_url(r"C:\work\alive.txt"),
            &local_url(r"C:\work\deleted.txt"),
        ]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("file://", local)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["alive.txt"]);
    }

    /// A key whose source FS cannot be resolved (a cloud not logged in, etc.) also drops out. Even
    /// the local tags must not become invisible.
    #[test]
    fn drops_keys_whose_filesystem_cannot_be_resolved() {
        let local = StubFs::new(&[(r"C:\work\alive.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&local_url(r"C:\work\alive.txt"), "gdrive://abc123"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("file://", local)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["alive.txt"]);
    }

    /// Even if a hand-edited `tags.toml` contains an aggregation URL, it **does not list itself
    /// again**. Passing it through would make the resolution come back to itself, and the recursive
    /// listing would overflow the stack (the same kind as #660).
    #[test]
    fn never_recurses_through_a_tag_url_key() {
        let local = StubFs::new(&[(r"C:\work\alive.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&local_url(r"C:\work\alive.txt"), "tag://t1", "tag://t9"]);
        let resolver = Arc::new(StubResolver::default().with("file://", local));
        let fs = TagAggregateFileSystem::new(store, tag.clone(), resolver);

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["alive.txt"]);
    }

    /// The resolution of the source FS does not pass through the existence gatekeeper (#2142). In
    /// addition to an existing item inside an archive appearing in the list, the delegate's
    /// `try_exists` is **never called** during the listing, and `get_item` is called **once** per
    /// item. It fails under a mutation that returns the resolution entry to `resolve_location` (the
    /// gatekeeper of `StubResolver` rejects it) and a mutation where the aggregation side calls
    /// `try_exists` first (a reimplementation of the gatekeeper).
    #[test]
    fn archive_keys_are_resolved_without_the_existence_gate() {
        let inner = StubFs::new(&[(r"dir\x.txt", FileType::File, 7)]);
        let (store, tag) = store_with(&[r"archive:///C:/a.zip!/dir/x.txt"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("archive://", inner.clone())),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["x.txt"]);
        assert_eq!(
            items[0].size, 7,
            "type and size are filled in from the real entity"
        );
        assert!(
            inner.probed().is_empty(),
            "the listing must not call the existence gatekeeper (it reads the archive twice): {:?}",
            inner.probed()
        );
        assert_eq!(
            inner.fetched(),
            vec![r"dir\x.txt".to_string()],
            "the real entity is fetched in a single get_item"
        );
    }

    /// A key whose entity inside an archive is gone also drops out through the failure of
    /// `get_item` (#2142). Even with the gatekeeper removed, "an item with no real entity does not
    /// appear" does not change — it fails under a mutation that removes the `.ok()?` of
    /// `item_for_key`.
    #[test]
    fn drops_archive_keys_whose_entry_is_gone() {
        let inner = StubFs::new(&[(r"dir\alive.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[
            r"archive:///C:/a.zip!/dir/alive.txt",
            r"archive:///C:/a.zip!/dir/deleted.txt",
        ]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("archive://", inner.clone())),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(names(&items), vec!["alive.txt"]);
        // The order of `items_with` does not guarantee the assignment order, so sort before
        // comparing.
        let mut fetched = inner.fetched();
        fetched.sort();
        assert_eq!(
            fetched,
            vec![r"dir\alive.txt".to_string(), r"dir\deleted.txt".to_string()],
            "a missing key is also checked once with get_item and dropped on failure"
        );
    }

    /// **Keys pointing at the same archive resolve the archive FS only once in one listing**
    /// (#2146).
    ///
    /// If it is reverted by a mutation in which `item_for_key` calls `self.resolver` directly
    /// without going through `ScopedLocationResolver`, 3 entries (one per item) accumulate in
    /// `resolved` and it fails. Fetching the real entity (`get_item`) is outside the sharing, so it
    /// stays once per item.
    #[test]
    fn listing_resolves_each_archive_once() {
        let archive = StubFs::new(&[
            ("a.txt", FileType::File, 1),
            ("b.txt", FileType::File, 2),
            ("c.txt", FileType::File, 3),
        ]);
        let keys: Vec<String> = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|name| {
                VirtualPath::from_archive(PathBuf::from(r"C:\x\a.zip"), PathBuf::from(name))
                    .to_canonical_url()
            })
            .collect();
        let (store, tag) = store_with(&keys.iter().map(String::as_str).collect::<Vec<_>>());
        let resolver = Arc::new(StubResolver::default().with("archive://", archive.clone()));
        let fs = TagAggregateFileSystem::new(store, tag.clone(), resolver.clone());

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();

        assert_eq!(names(&items), vec!["a.txt", "b.txt", "c.txt"]);
        assert_eq!(
            resolver.resolved.lock().unwrap().len(),
            1,
            "the 3 keys of the same archive are resolved only once"
        );
        assert_eq!(
            archive.fetched().len(),
            3,
            "get_item is outside the sharing and runs once per item"
        );
    }

    // ─── Dispatch convention for the path argument ─────────────────────────────

    /// Anything other than its own location is **delegated to that item's own FS**. Without
    /// delegation it would "return the whole aggregation for any path", and the recursive listing
    /// would recurse infinitely.
    #[test]
    fn delegates_real_paths_to_the_items_own_filesystem() {
        let local = StubFs::new(&[(r"C:\work\dir", FileType::Directory, 0)]);
        let cloud = StubFs::new(&[("abc123", FileType::Directory, 0)]);
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(
                StubResolver::default()
                    .with("file://", local.clone())
                    .with("gdrive://", cloud.clone()),
            ),
        );

        assert!(collect_directory(&fs, Path::new(r"C:\work\dir")).is_ok());
        assert_eq!(local.listed(), vec![r"C:\work\dir".to_string()]);
        assert!(fs.exists(Path::new(r"C:\work\dir")));
        assert_eq!(fs.get_item(Path::new(r"C:\work\dir")).unwrap().name, "dir");

        // A cloud row arrives in the **FS boundary form** (trailing id). Passing it as the location
        // would give a 404.
        assert!(collect_directory(&fs, Path::new("gdrive://abc123")).is_ok());
        assert_eq!(cloud.listed(), vec!["abc123".to_string()]);
    }

    /// `fetched_copy_zone` is the item's own FS's answer (#3213). Fails when it falls back to the
    /// trait default (Internet): the item FS answers `None` here.
    #[test]
    fn fetched_copy_zone_delegates_to_the_item_fs() {
        use crate::tests::mocks::file_system_mock::MockFileSystem;

        let local = Arc::new(MockFileSystem::new(vec![]).with_fetched_copy_zone(None));
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("file://", local)),
        );

        assert_eq!(fs.fetched_copy_zone(Path::new(r"C:\work\a.txt")), None);
    }

    /// **The delegate's failure is passed on as it is to `try_exists`, and `exists` folds it into
    /// `false`** (#2127). It fails under a mutation where `try_exists` folds it, and a mutation
    /// where `exists` panics on the failure.
    #[test]
    fn try_exists_delegates_the_failure() {
        let local = StubFs::failing_exists();
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("file://", local)),
        );

        let result = fs.try_exists(Path::new(r"C:\work\dir"));
        assert!(
            matches!(&result, Err(AppError::Io(e)) if e.raw_os_error() == Some(59)),
            "try_exists should pass on the delegate's failure as it is: {result:?}"
        );

        assert!(
            !fs.exists(Path::new(r"C:\work\dir")),
            "exists should fold the failure into false"
        );
    }

    /// `try_exists` for a path the delegate does not have is **`Ok(false)`** (#2142). If the
    /// resolution were done with the gatekeeper-equipped `resolve_location`, an entry missing from
    /// an archive would become the gatekeeper's `Err(PathNotFound)`, and the distinction between
    /// "definitely missing" and "unknown" (#2127) would not reach the caller.
    #[test]
    fn try_exists_reports_a_missing_delegated_entry_as_false() {
        let inner = StubFs::new(&[(r"dir\x.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("archive://", inner.clone())),
        );

        let result = fs.try_exists(Path::new(r"archive:///C:/a.zip!/dir/missing.txt"));
        assert!(
            matches!(result, Ok(false)),
            "an entry that definitely does not exist should be answered with Ok(false): {result:?}"
        );
        assert_eq!(
            inner.probed(),
            vec![r"dir\missing.txt".to_string()],
            "the existence check is a single try_exists on the delegate"
        );
        assert!(
            matches!(
                fs.try_exists(Path::new(r"archive:///C:/a.zip!/dir/x.txt")),
                Ok(true)
            ),
            "an entry that exists is Ok(true)"
        );
    }

    /// PR #3477 review: many paths are asked with the delegate's own `try_exists_each`. Fails when:
    /// the default asks `try_exists` instead, an answer is out of order, or the cancellation is not
    /// seen.
    #[test]
    fn try_exists_each_asks_the_items_own_filesystem_in_its_way() {
        let inner = StubFs::new(&[(r"dir\x.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("archive://", inner.clone())),
        );
        let paths = [
            PathBuf::from(r"archive:///C:/a.zip!/dir/missing.txt"),
            PathBuf::from(r"archive:///C:/a.zip!/dir/x.txt"),
        ];

        let counted = std::cell::Cell::new(0);
        let count = |n: usize| counted.set(counted.get() + n);
        let answers = fs.try_exists_each(&paths, None, &count);
        assert_eq!(counted.get(), 2, "the answers of the delegate are counted");
        assert!(
            matches!(answers.as_slice(), [Ok(false), Ok(true)]),
            "{answers:?}"
        );
        assert_eq!(
            inner.probed(),
            [r"each dir\missing.txt", r"each dir\x.txt"],
            "the delegate's own batch method is asked"
        );
        let answers = fs.try_exists_each(&paths, Some(&AtomicBool::new(true)), &|_| {});
        assert!(matches!(
            answers.as_slice(),
            [
                Err(AppError::OperationCancelled),
                Err(AppError::OperationCancelled)
            ]
        ));
    }

    /// `open_read_bounded` also forwards the cancel token as it is to the delegate's FS (#2108).
    /// `StubFs` has no `open_read_bounded` (a minimal FS that does not try to read the real
    /// entity), so [`MockFileSystem`], which can measure the forwarding, is used.
    #[test]
    fn bounded_read_forwards_the_cancel_token() {
        use crate::tests::mocks::file_system_mock::MockFileSystem;

        let local = Arc::new(MockFileSystem::new(vec![r"C:\work\a.txt"]));
        local.set_read_data(PathBuf::from(r"C:\work\a.txt"), b"data".to_vec());
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("file://", local.clone())),
        );

        let token = AtomicBool::new(false);
        fs.open_read_bounded(Path::new(r"C:\work\a.txt"), 10, Some(&token))
            .expect("bounded read failed");

        assert_eq!(
            *local.open_read_bounded_cancel_supplied.lock().unwrap(),
            vec![true],
            "the cancel token should also be forwarded to the delegate"
        );
    }

    /// `open_read_with_password` is forwarded as it is to the delegate (#2187). With the default
    /// implementation (`open_read()`), even when an item that has the tag list as its copy source
    /// is inside an archive, the whole route that asks for the key would vanish. `MockFileSystem`
    /// does not override `open_read_with_password` (it stays the default), so a base FS of our own
    /// is used for recording.
    #[test]
    fn open_read_with_password_forwards_the_source() {
        use crate::tests::mocks::file_system_mock::MockFileSystem;

        /// A base FS that records whether the `source` passed to `open_read_with_password` was
        /// `Some`.
        struct RecordingPasswordFs {
            inner: Arc<MockFileSystem>,
            seen_source: Mutex<Option<bool>>,
        }

        impl FileSystem for RecordingPasswordFs {
            fn list_directory(
                &self,
                path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                self.inner.list_directory(path, sink, cancel)
            }
            fn exists(&self, path: &Path) -> bool {
                self.inner.exists(path)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.inner.list_drives()
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                self.inner.get_item(path)
            }
            fn open_read_with_password(
                &self,
                path: &Path,
                source: crate::domain::file_system::PasswordSource<'_>,
            ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
                *self.seen_source.lock().unwrap() = Some(source.is_some());
                self.inner.open_read(path)
            }
        }

        struct NoopSource;
        impl crate::domain::file_system::ArchivePasswordSource for NoopSource {
            fn password(&self, _archive_path: &Path, _retry: bool) -> Option<String> {
                None
            }
            fn accept(&self, _archive_path: &Path, _password: &str) {}
        }

        let inner = Arc::new(MockFileSystem::new(vec![r"C:\work\a.txt"]));
        inner.set_read_data(PathBuf::from(r"C:\work\a.txt"), b"data".to_vec());
        let local = Arc::new(RecordingPasswordFs {
            inner,
            seen_source: Mutex::new(None),
        });
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("file://", local.clone())),
        );

        let source = NoopSource;
        fs.open_read_with_password(Path::new(r"C:\work\a.txt"), Some(&source))
            .expect("read failed");

        assert_eq!(
            *local.seen_source.lock().unwrap(),
            Some(true),
            "the source did not reach the delegate as Some"
        );
    }

    /// **It does not answer for another tag's aggregation location.** If it took one on by prefix
    /// match, the contents of a tag different from the one that is open would be returned.
    #[test]
    fn does_not_answer_for_another_tags_location() {
        let (store, tag) = store_with(&[&local_url(r"C:\a.txt")]);
        let other = format!("tag://{tag}other");
        let fs = TagAggregateFileSystem::new(store, tag, Arc::new(StubResolver::default()));

        // The resolver does not take on the tag, so the delegation also fails = its own contents
        // are never returned.
        assert!(collect_directory(&fs, Path::new(&other)).is_err());
        assert!(!fs.exists(Path::new(&other)));
        assert!(fs.get_item(Path::new(&other)).is_err());
    }

    /// Only its own location returns the synthetic answer (the name is the tag name, the type is
    /// directory).
    #[test]
    fn answers_for_its_own_location() {
        crate::tests::i18n::init_i18n();
        let (store, tag) = store_with(&[]);
        let own = format!("tag://{tag}");
        let fs = TagAggregateFileSystem::new(store, tag, Arc::new(StubResolver::default()));

        assert!(
            fs.exists(Path::new(&own)),
            "it exists while the definition remains"
        );
        let item = fs.get_item(Path::new(&own)).unwrap();
        assert_eq!(item.file_type, FileType::Directory);
        assert_eq!(item.name, crate::fl!("tag-view-name", name = "作業中"));
        assert_eq!(
            fs.get_display_name(Path::new(&own)),
            Some(crate::fl!("tag-view-name", name = "作業中"))
        );
    }

    /// Even if the tag is deleted while it is open, the name does not become empty and falls to the
    /// ID (#487: an empty string is a problem for the rendering side).
    #[test]
    fn falls_back_to_the_id_when_the_tag_is_deleted() {
        crate::tests::i18n::init_i18n();
        let (store, tag) = store_with(&[]);
        let own = format!("tag://{tag}");
        store.delete(&tag);
        let fs = TagAggregateFileSystem::new(store, tag.clone(), Arc::new(StubResolver::default()));

        assert!(
            !fs.exists(Path::new(&own)),
            "it does not exist once the definition is gone"
        );
        assert_eq!(
            fs.get_item(Path::new(&own)).unwrap().name,
            crate::fl!("tag-view-name", name = tag.as_str())
        );
    }

    // ─── Capability accessors ─────────────────────────────────────────────────

    /// The capability accessors are **all `None`** (#1318). In a list where the FS differs per
    /// item, there is no deciding which FS to return from an accessor that takes no path. If this
    /// becomes `Some`, the second and later items are silently processed by the implementation of
    /// the first item's FS.
    #[test]
    fn exposes_no_capabilities() {
        let local = StubFs::new(&[(r"C:\a.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag,
            Arc::new(StubResolver::default().with("file://", local)),
        );
        assert!(fs.as_writable().is_none());
        assert!(fs.as_shell_actionable().is_none());
        assert!(fs.as_web_openable().is_none());
        assert!(fs.as_compressible().is_none());
        assert!(fs.as_watchable().is_none());
    }

    // ─── The "Location" column (#1303 / #1318) ────────────────────────────────

    /// The location is **the parent's absolute location**. There is no origin, so it cannot be made
    /// relative.
    #[test]
    fn items_carry_their_absolute_parent_as_location() {
        let local = StubFs::new(&[(r"C:\work\docs\report.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&local_url(r"C:\work\docs\report.txt")]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("file://", local)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let rel = items[0]
            .relative_dir
            .as_ref()
            .expect("location is attached");
        assert_eq!(rel.display(), r"C:\work\docs");
        // **A drive letter is not a segment** (#1772). `C:` is not a folder name, so it is placed
        // in the root as a head that cannot be split back, and only true folder names go in the
        // segments.
        assert_eq!(rel.root(), Some(r"C:\"));
        assert_eq!(
            rel.segments()
                .iter()
                .map(|s| s.as_ref())
                .collect::<Vec<_>>(),
            vec!["work", "docs"]
        );
    }

    /// A path with no ancestors cannot yield a location **as long as only it is looked at**. The
    /// assignment key of a flat-ID cloud (the item's own ID) is this, and the parent is not a place
    /// with a real entity but the "Cloud Drives" heading (`cloud://`).
    ///
    /// **The reason it drops is not the variant name but "the parent is a section heading"**
    /// (#1772). The pair checks that even for the same `GoogleDrive`, the location appears if the
    /// ancestor chain is complete — if this were rejected by variant, the chain the FS supplied
    /// (#1778) would be caught in the collateral.
    #[test]
    fn a_key_without_ancestors_has_no_location_of_its_own() {
        let bare = VirtualPath::from_string("gdrive://abc123");
        assert!(
            bare.parent().is_some_and(|p| is_section_root(&p)),
            "premise: the parent of a key with no ancestors is a section heading (`cloud://`)"
        );
        assert!(item_location_of(&bare).is_none());

        let filled = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".to_string(), "Google Drive".to_string()),
                ("w1".to_string(), "work".to_string()),
                ("abc123".to_string(), "報告書.docx".to_string()),
            ],
        };
        assert_eq!(
            item_location_of(&filled).map(|r| r.display().to_string()),
            Some("Google Drive/work".to_string())
        );
    }
    /// A file directly under a drive also has a location. The trailing separator (`C:\`) is not
    /// held on the joining side, so the check of the split-back is done after dropping it — without
    /// dropping it, only this one case would become blank.
    #[test]
    fn an_item_at_a_drive_root_still_carries_its_location() {
        let local = StubFs::new(&[(r"C:\report.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&local_url(r"C:\report.txt")]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("file://", local)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let rel = items[0]
            .relative_dir
            .as_ref()
            .expect("location is attached");
        assert_eq!(rel.display(), "C:");
    }

    /// **A URL-form location is shown with the head placed in a display-only root** (#1772).
    ///
    /// `://` is a doubled separator, so in the form that splits the joined string (`from_joined`)
    /// the empty segment drops and it turns into `sftp:/host/…` (the flip side of #1645's "the
    /// segment list is the truth"). So it traces back without splitting, putting the head that
    /// cannot be split back, `sftp://alice@example.com:22/`, in [`RelativeLocation::root`] and only
    /// the true folder names below it in the segments.
    ///
    /// The point is to look at it **as a pair** with local — if the cut of the head is wrong, a
    /// location is attached to both and one of them gets garbled.
    #[test]
    fn url_form_locations_keep_their_unsplittable_head_as_a_root() {
        let sftp_key = VirtualPath::Sftp {
            host: "example.com".to_string(),
            port: 22,
            user: "alice".to_string(),
            path: "/home/alice/report.txt".to_string(),
        }
        .to_canonical_url();
        let remote = StubFs::new(&[("/home/alice/report.txt", FileType::File, 1)]);
        let local = StubFs::new(&[(r"C:\work\report.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&sftp_key, &local_url(r"C:\work\report.txt")]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(
                StubResolver::default()
                    .with("sftp://", remote)
                    .with("file://", local),
            ),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let mut located: Vec<(String, Option<String>)> = items
            .iter()
            .map(|i| {
                (
                    i.path.to_string_lossy().to_string(),
                    i.relative_dir.as_ref().map(|r| r.display().to_string()),
                )
            })
            .collect();
        located.sort();
        assert_eq!(
            located,
            vec![
                (
                    r"C:\work\report.txt".to_string(),
                    Some(r"C:\work".to_string())
                ),
                (
                    "sftp://alice@example.com:22/home/alice/report.txt".to_string(),
                    Some("sftp://alice@example.com:22/home/alice".to_string())
                ),
            ]
        );

        // The segments are **only the true folder names**. `sftp:` and `alice@example.com:22` are
        // not folder names, so they must not be split and mixed in.
        let remote_rel = items
            .iter()
            .find(|i| i.path.to_string_lossy().starts_with("sftp://"))
            .and_then(|i| i.relative_dir.as_ref())
            .expect("location is attached");
        assert_eq!(
            remote_rel
                .segments()
                .iter()
                .map(|s| s.as_ref())
                .collect::<Vec<_>>(),
            vec!["home", "alice"]
        );
    }

    /// Each scheme of the connection file systems and clouds shows its location **in the same
    /// single list** (#1772).
    ///
    /// It is not split into separate tests per scheme because a tag's list is one where "local and
    /// cloud sit side by side" — a form that passes alone but breaks when mixed (the cut of the
    /// head being dragged along by one scheme) is caught by this one test.
    ///
    /// UNC is included because **it too had been blank until now, with `\\` being a doubled
    /// separator** (a measured result not in the Issue body). This pins that it is not a matter of
    /// the "URL form" alone.
    #[test]
    fn every_scheme_carries_its_absolute_location_in_one_listing() {
        let webdav_key = VirtualPath::WebDav {
            host: "cloud.example.com".to_string(),
            port: 443,
            user: "alice".to_string(),
            path: "/remote.php/dav/files/alice/Docs/note.md".to_string(),
            secure: true,
        }
        .to_canonical_url();
        let s3_key = VirtualPath::S3 {
            host: "s3.ap-northeast-1.amazonaws.com".to_string(),
            port: 443,
            user: "AKIAEXAMPLE".to_string(),
            path: "/my-bucket/reports/q1.csv".to_string(),
            secure: true,
        }
        .to_canonical_url();
        // Seafile holds a library by repo_id, not by name (because same-named libraries line up,
        // #2537). The ID also appears in the Location column — including that, this checks that the
        // "cut of the head" does not break.
        let seafile_key = VirtualPath::Seafile {
            host: "seafile.example.com".to_string(),
            port: 443,
            user: "alice@example.com".to_string(),
            path: "/0f3c2b1a-0000-4000-8000-000000000000/Docs/plan.txt".to_string(),
            secure: true,
        }
        .to_canonical_url();
        let sharepoint_key = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/q1.xlsx"
                .to_string(),
        }
        .to_canonical_url();

        let dav = StubFs::new(&[(
            "/remote.php/dav/files/alice/Docs/note.md",
            FileType::File,
            1,
        )]);
        let s3 = StubFs::new(&[("/my-bucket/reports/q1.csv", FileType::File, 1)]);
        let seafile = StubFs::new(&[(
            "/0f3c2b1a-0000-4000-8000-000000000000/Docs/plan.txt",
            FileType::File,
            1,
        )]);
        let sp = StubFs::new(&[(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/q1.xlsx",
            FileType::File,
            1,
        )]);
        let unc = StubFs::new(&[(r"\\server\share\folder\a.txt", FileType::File, 1)]);

        let (store, tag) = store_with(&[
            &webdav_key,
            &s3_key,
            &seafile_key,
            &sharepoint_key,
            &local_url(r"\\server\share\folder\a.txt"),
        ]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(
                StubResolver::default()
                    .with("davs://", dav)
                    .with("s3://", s3)
                    .with("seafile://", seafile)
                    .with("https://", sp)
                    .with("file://", unc),
            ),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let mut located: Vec<(String, Option<String>)> = items
            .iter()
            .map(|i| {
                (
                    i.name.clone(),
                    i.relative_dir.as_ref().map(|r| r.display().to_string()),
                )
            })
            .collect();
        located.sort();
        assert_eq!(
            located,
            vec![
                (
                    "a.txt".to_string(),
                    Some(r"\\server\share\folder".to_string())
                ),
                (
                    "note.md".to_string(),
                    Some(
                        "davs://alice@cloud.example.com:443/remote.php/dav/files/alice/Docs"
                            .to_string()
                    )
                ),
                (
                    "plan.txt".to_string(),
                    Some(
                        "seafile://alice@example.com@seafile.example.com:443/0f3c2b1a-0000-4000-8000-000000000000/Docs"
                            .to_string()
                    )
                ),
                (
                    "q1.csv".to_string(),
                    Some(
                        "s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/reports"
                            .to_string()
                    )
                ),
                (
                    "q1.xlsx".to_string(),
                    Some(
                        "https://contoso.sharepoint.com/sites/Team/Shared Documents/Reports"
                            .to_string()
                    )
                ),
            ]
        );
    }

    /// **An item directly under a server root also has a location.** Even with empty segments the
    /// place is decided by the head alone (#1772) — it is the URL version of directly under a drive
    /// (`C:`), and if this fell to `None`, "the location is the root itself" could no longer be
    /// expressed.
    #[test]
    fn an_item_at_a_server_root_carries_the_root_alone() {
        let key = VirtualPath::Sftp {
            host: "example.com".to_string(),
            port: 22,
            user: "alice".to_string(),
            path: "/report.txt".to_string(),
        }
        .to_canonical_url();
        let remote = StubFs::new(&[("/report.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&key]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("sftp://", remote)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let rel = items[0]
            .relative_dir
            .as_ref()
            .expect("location is attached");
        assert_eq!(rel.display(), "sftp://alice@example.com:22");
        assert!(rel.segments().is_empty());
    }

    /// **A location that disagrees with the address bar is not shown** (the check guard of #1772).
    ///
    /// A real example is **an ID segment with no display name**. Restoring `gdrive://{id}` with
    /// `from_string` loses the parent chain and the name becomes empty, and `join(child)` also
    /// pushes `(child, "")`. In this shape `address_bar_path` joins the names so the empty piece
    /// drops and it becomes `Google Drive/`, while `file_name` fills the empty name with the ID and
    /// returns `1AbC` — **two spellings for the same place**. If it were decided here which to
    /// show, different spellings would line up on different screens, so it falls to blank.
    ///
    /// The same chain with its names complete does appear, so the point is to look at it **as a
    /// pair** — if the guard came off altogether, a location would be attached to both and one of
    /// them would disagree with the address bar.
    ///
    /// That **it is not decided by variant name** is also shown by these 2 examples being the same
    /// `GoogleDrive`. All that is looked at is "whether the display built by tracing back matches
    /// the address bar".
    #[test]
    fn a_location_that_disagrees_with_the_address_bar_is_left_empty() {
        let nameless = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".to_string(), "Google Drive".to_string()),
                ("1AbC".to_string(), String::new()),
                ("xyz".to_string(), "a.txt".to_string()),
            ],
        };
        assert_eq!(
            nameless.parent().map(|p| p.address_bar_path()),
            Some("Google Drive/".to_string()),
            "premise: an empty display name becomes an empty piece in the address bar"
        );
        assert!(item_location_of(&nameless).is_none());

        let named = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".to_string(), "Google Drive".to_string()),
                ("1AbC".to_string(), "年次 報告".to_string()),
                ("xyz".to_string(), "a.txt".to_string()),
            ],
        };
        assert_eq!(
            item_location_of(&named).map(|r| r.display().to_string()),
            Some("Google Drive/年次 報告".to_string())
        );
    }

    /// A URL-form cloud **shows its location even for a name containing whitespace or non-ASCII**
    /// (#1779).
    ///
    /// What used to fall to blank here was Dropbox: `address_bar_path` returned the URL still
    /// percent-encoded while `file_name` decoded it. Built by tracing back it was `…/My Work`,
    /// while the address bar was `…/My%20Work`, so the check always failed. **It was the spelling
    /// that should have been fixed**, so #1779 aligned `address_bar_path` to decoding, and this
    /// case moved to the side that shows.
    ///
    /// This checks as a pair that the result is **the same as** SharePoint / OneDrive, whose
    /// spelling was already uniform. If only one were fixed, a folder of the same name would appear
    /// or not depending on the service.
    #[test]
    fn url_shaped_clouds_report_the_location_with_decoded_names() {
        let dropbox = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/My%20Work/a.txt".to_string(),
        };
        assert_eq!(
            item_location_of(&dropbox).map(|r| r.display().to_string()),
            Some("https://www.dropbox.com/home/My Work".to_string())
        );

        let onedrive = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work/a.txt"
                .to_string(),
        };
        assert_eq!(
            item_location_of(&onedrive).map(|r| r.display().to_string()),
            Some("https://contoso-my.sharepoint.com/personal/u/Documents/My Work".to_string())
        );

        // A Japanese folder — the most everyday form, which used to appear as `%E6%…`.
        let ja = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E/a.txt".to_string(),
        };
        let ja_location = item_location_of(&ja).expect("location is attached");
        assert_eq!(ja_location.display(), "https://www.dropbox.com/home/日本語");
        assert_eq!(
            ja_location
                .segments()
                .iter()
                .map(|s| s.as_ref())
                .collect::<Vec<_>>(),
            vec!["日本語"]
        );
    }

    /// Inside an archive, **the archive file itself becomes one of the segments** (#1772).
    ///
    /// The trace stops "one step before the section heading", so it passes straight through the
    /// archive boundary (`Archive` → `Physical`) and reaches the outermost drive root. If the
    /// stopping point were wrong here, only the items inside an archive would have their location
    /// cut off at `C:\a.zip`.
    #[test]
    fn archive_internal_items_carry_the_archive_as_a_segment() {
        let inner = StubFs::new(&[(r"dir\x.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[r"archive:///C:/a.zip!/dir/x.txt"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("archive://", inner)),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let rel = items[0]
            .relative_dir
            .as_ref()
            .expect("location is attached");
        assert_eq!(rel.display(), r"C:\a.zip\dir");
        assert_eq!(
            rel.segments()
                .iter()
                .map(|s| s.as_ref())
                .collect::<Vec<_>>(),
            vec!["a.zip", "dir"]
        );
    }

    // ─── Flat-ID clouds (#1778) ───────────────────────────────────────────────

    /// An FS imitating a flat-ID cloud. The assignment key (`gdrive://{id}`) has no ancestors, so
    /// the location can be produced only from the chain that [`FileSystem::resolve_virtual_path`]
    /// supplies.
    struct FlatIdCloudFs {
        /// ID → display name. An ID not here fails in `get_item` (= no real entity).
        names: HashMap<String, String>,
        /// ID → chain from the root. **An ID that is absent is not supplemented** (the side of an
        /// unsupported FS).
        chains: HashMap<String, Vec<(String, String)>>,
        /// The IDs for which a supplement was requested. Recorded to confirm that it was not fired.
        asked: Mutex<Vec<String>>,
    }

    /// The material for one entry of [`FlatIdCloudFs`] — `(ID, display name, ancestor chain from
    /// the root)`. An empty chain represents an "FS that cannot supplement".
    type CloudItemFixture<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

    impl FlatIdCloudFs {
        fn new(items: &[CloudItemFixture]) -> Arc<Self> {
            let mut names = HashMap::new();
            let mut chains = HashMap::new();
            for (id, name, chain) in items {
                names.insert((*id).to_string(), (*name).to_string());
                if !chain.is_empty() {
                    chains.insert(
                        (*id).to_string(),
                        chain
                            .iter()
                            .map(|(i, n)| ((*i).to_string(), (*n).to_string()))
                            .collect(),
                    );
                }
            }
            Arc::new(Self {
                names,
                chains,
                asked: Mutex::new(Vec::new()),
            })
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl FileSystem for FlatIdCloudFs {
        fn list_directory(
            &self,
            _path: &Path,
            _sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }

        fn exists(&self, path: &Path) -> bool {
            self.names.contains_key(path.to_string_lossy().as_ref())
        }

        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }

        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            // The boundary path is the **bare ID** (`VirtualPath::fs_boundary_path`).
            let id = path.to_string_lossy().to_string();
            let Some(name) = self.names.get(&id) else {
                return Err(AppError::PathNotFound(id));
            };
            Ok(FileItem::new(
                name.clone(),
                PathBuf::from(format!("gdrive://{id}")),
                FileType::File,
                1,
                None,
                0,
            ))
        }

        fn resolve_virtual_path(&self, path: VirtualPath) -> VirtualPath {
            let VirtualPath::GoogleDrive { ref segments } = path else {
                return path;
            };
            let [(id, _)] = &segments[..] else {
                return path;
            };
            self.asked.lock().unwrap().push(id.clone());
            match self.chains.get(id) {
                Some(chain) => {
                    let mut segments = chain.clone();
                    segments.push((id.clone(), self.names[id].clone()));
                    VirtualPath::GoogleDrive { segments }
                }
                None => path,
            }
        }
    }

    /// For an FS whose assignment key has no ancestors, the location is produced from the chain
    /// **the FS was asked to supply** (#1778). The derivation itself goes through the same
    /// [`item_location_of`] as other FS.
    #[test]
    fn flat_id_clouds_report_the_location_the_fs_filled_in() {
        let cloud = FlatIdCloudFs::new(&[(
            "xyz",
            "報告書.docx",
            &[("root", "Google Drive"), ("w1", "work")],
        )]);
        let (store, tag) = store_with(&["gdrive://xyz"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("gdrive://", cloud.clone())),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        let rel = items[0]
            .relative_dir
            .as_ref()
            .expect("location is attached");
        assert_eq!(rel.display(), "Google Drive/work");
        assert_eq!(
            rel.segments()
                .iter()
                .map(|s| s.as_ref())
                .collect::<Vec<_>>(),
            vec!["work"]
        );
        assert_eq!(
            cloud.asked(),
            vec!["xyz"],
            "the supplement is requested exactly once per item"
        );
    }

    /// Even when the location is filled in, **the row's path stays the assignment key** and the
    /// identity key does not change (#1778).
    ///
    /// If the supplemented chain were put in `FileItem.path`, the identity key of the synthetic
    /// list is derived from the row's path (`child_location_of` does `from_string`), so it would
    /// become `gdrive://root:Google%20Drive/w1:work/xyz:報告書.docx` and no longer match the
    /// assignment table's key `gdrive://xyz` — the badge would vanish only on the aggregation view,
    /// and the tag removal from there would flow to a key that points nowhere. This is looked at
    /// **as a pair with the location appearing**.
    #[test]
    fn filling_the_chain_does_not_move_the_identity_key() {
        use crate::application::navigator::item_identity_key;

        let cloud = FlatIdCloudFs::new(&[(
            "xyz",
            "報告書.docx",
            &[("root", "Google Drive"), ("w1", "work")],
        )]);
        let (store, tag) = store_with(&["gdrive://xyz"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("gdrive://", cloud)),
        );

        let listing = VirtualPath::from_string(&format!("tag://{tag}"));
        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert!(
            items[0].relative_dir.is_some(),
            "premise: the location is filled in"
        );
        assert_eq!(
            item_identity_key(&listing, &items[0]).as_deref(),
            Some("gdrive://xyz"),
            "the identity key taken from the list row matches the assignment table's key"
        );
    }

    /// An FS that cannot supplement **stays blank** (#1778). A partial location is not shown.
    #[test]
    fn a_cloud_that_cannot_fill_the_chain_leaves_the_location_empty() {
        let cloud = FlatIdCloudFs::new(&[("xyz", "報告書.docx", &[])]);
        let (store, tag) = store_with(&["gdrive://xyz"]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(StubResolver::default().with("gdrive://", cloud.clone())),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert!(items[0].relative_dir.is_none());
        assert_eq!(cloud.asked(), vec!["xyz"]);
    }

    /// An FS whose location comes out from the assignment key alone is **not asked for a
    /// supplement** (#1778).
    ///
    /// A supplement adds API round trips per item, so it is not fired even at a path whose
    /// ancestors are complete. This is checked with a local item — if this breaks, the tag
    /// aggregation hits the cloud's entry even for a list of local items only.
    #[test]
    fn locations_that_the_key_already_carries_do_not_ask_the_fs() {
        let cloud = FlatIdCloudFs::new(&[(
            "xyz",
            "報告書.docx",
            &[("root", "Google Drive"), ("w1", "work")],
        )]);
        let local = StubFs::new(&[(r"C:\work\a.txt", FileType::File, 1)]);
        let (store, tag) = store_with(&[&local_url(r"C:\work\a.txt")]);
        let fs = TagAggregateFileSystem::new(
            store,
            tag.clone(),
            Arc::new(
                StubResolver::default()
                    .with("file://", local)
                    .with("gdrive://", cloud.clone()),
            ),
        );

        let items = collect_directory(&fs, Path::new(&format!("tag://{tag}"))).unwrap();
        assert_eq!(
            items[0]
                .relative_dir
                .as_ref()
                .map(|r| r.display().to_string()),
            Some(r"C:\work".to_string())
        );
        assert!(cloud.asked().is_empty());
    }
}
