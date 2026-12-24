//! Turns one item of a list into a **canonical URL** usable for storing and matching (#657 /
//! #1317).
//!
//! Pins (#657) and file tags (#1317) both remember "the item chosen in the list" as the string of
//! `VirtualPath::to_canonical_url()`. If each entry point wrote its own derivation, one side would
//! miss some of the exceptions listed below——**the omissions would recur as many times as there are
//! entry points**, so the derivation is closed in this one function.
//!
//! A naive `current.join(&item.name)` is fine only when the current is an ordinary folder with a
//! real entity, and the following four kinds need separate handling:
//!
//! - **Synthetic lists** (`pinned://` / `search://` / `tag://{id}`): the items point to entities
//!   elsewhere, and `item.path` is not a child of the current location. `join` gives a string
//!   pointing nowhere, such as `"pinned://\name"`. **Moreover, `search://` has two stages**——what a
//!   row holds is the base FS's **boundary path**, not a canonical URL, so it is restored from the
//!   base point (#1774). The boundary form and the canonical URL differ for SFTP / FTP / WebDAV /
//!   S3 / archives, where `from_string` reads it as a local path and it becomes a different key
//!   from ordinary browsing.
//! - **Flat-ID clouds** (Google Drive / Box): the address of an item is not the display name but an
//!   opaque ID. `join(&item.name)` concatenates the display name into the position of the ID, and
//!   the API returns 404 (the same trap as #774). Build the child from the ID = the same rule as
//!   the navigation of a double click.
//! - **Section headings** (`drives://` / `cloud://` / `wsl://` / `home://`): the items under them
//!   are synthetic nodes that cannot be derived with `join`. They are out of scope (`None`), and
//!   the decision is left to the scheme registry, so this does not change when sections are added
//!   (`wsl://` was missed from an individual enumeration in #658).
//! - **Opaque sharing links** (`/:f:/s/…` / `/:f:/g/…` / `1drv.ms/…` / Dropbox's `…/scl/fo/…`,
//!   #1808 / #1806): there is nothing under them, so `join` itself returns `None`. The row side
//!   holds Graph's `webUrl` = the resolved canonical URL, so that is used as the location (the same
//!   shape as the synthetic lists, but the reason is not "the FS differs per item" but "the current
//!   has no hierarchy").

use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;

/// The canonical URL of `item` in the list being displayed with the current `current`. `None` if
/// the place cannot be derived.
///
/// The kind of `item` (file / directory) does not matter. A caller that wants only directories
/// (pins) narrows them itself before calling.
pub fn item_canonical_url(current: &VirtualPath, item: &FileItem) -> Option<String> {
    canonical_url_of(current, &item.name, &item.path)
}

/// The same rule as [`item_canonical_url`], looked up from `(display name, location)` without
/// building a `FileItem`.
///
/// The derivation originally reads only the two, name and path. This is the entrance so that a
/// caller that has only the item list (`TransferSource`) (the transfer follow-up of #1319) can pass
/// the same rule **without re-fetching** the list's `FileItem` ——deriving twice from the same
/// material would risk updating only one of them (#1645).
pub fn canonical_url_of(current: &VirtualPath, name: &str, path: &Path) -> Option<String> {
    Some(child_location_of(current, name, path)?.to_canonical_url())
}

/// The **location** that one item of the list points to. `None` if the place cannot be derived.
/// [`canonical_url_of`] is this passed through [`VirtualPath::to_canonical_url`].
///
/// # Some callers want it without dropping to a string
///
/// The destination of an internal D&D (a folder row, `resolve_drop_target`) is not served by just
/// `VirtualPath::from_string` of the row's `item.path`——the item path of a connection file system
/// is an **FS boundary form** like `/home/alice/sub`, and interpreting it so turns it into
/// `Physical`, losing the source scheme. The transfer itself passes the same boundary path and so
/// succeeds, and **only the tag follow-up (#1319) flows into the key
/// `file:///home/alice/sub/a.txt`, which nobody points to**.
///
/// Building from the current location settles everything, including the ID convention of flat-ID
/// clouds, with one rule.
pub fn child_location_of(current: &VirtualPath, name: &str, path: &Path) -> Option<VirtualPath> {
    // What a search-result row holds is the **boundary path of the base FS**, not its own canonical
    // URL (#1774). The base point is decided uniquely, so the location is restored from it.
    if let VirtualPath::Search { .. } = current {
        return Some(row_location_of(current, path));
    }
    // The items of a list whose source FS differs per item (`pinned://` / `tag://{id}`) are
    // themselves complete locations. In place of a base point to restore from, the row's value is
    // already a canonical URL.
    if is_synthetic_listing(current) {
        return Some(VirtualPath::from_string(&path.to_string_lossy()));
    }
    if current.is_shell() || is_section_listing(current) {
        return None;
    }
    Some(match current {
        VirtualPath::GoogleDrive { .. } => flat_id_child(current, name, path, "gdrive://"),
        VirtualPath::Box { .. } => flat_id_child(current, name, path, "box://"),
        VirtualPath::PCloud { .. } => flat_id_child(current, name, path, "pcloud://"),
        // Directly under the Seafile root, the display name (library name) and the boundary path's
        // segment (repo_id) are different things (#2537). Joining by name would build the identity
        // key from the display name, and libraries with the same name would be folded into the same
        // key. Build from the row's boundary path.
        VirtualPath::Seafile { .. } => current.sibling_from_fs_path(path),
        // For MEGA (#2536), the display name differs from the segment **at every level** (the
        // segment is always a node handle, and nodes with the same name can sit under the same
        // parent). Joining by name would build a segment that is not a handle.
        VirtualPath::Mega { .. } => current.sibling_from_fs_path(path),
        // A place with nothing under it (an opaque sharing link, #1808) cannot build a child by
        // name. A row of a list through a sharing link holds Graph's `webUrl` = **the row's value
        // is itself a complete location**, so that is used (the same way of absorbing it as
        // `VirtualPath::child_for_listing_item`).
        _ => current
            .join(name)
            .unwrap_or_else(|| VirtualPath::from_string(&path.to_string_lossy())),
    })
}

/// Turns the `path` (FS boundary path) of one list row into a location, **keeping the display form
/// the row holds**.
///
/// Rows of connection file systems (SFTP / FTP / WebDAV / S3) and archives hold a **boundary form**
/// such as `/home/alice/a.txt` or an in-archive path `sub/f.txt`, and reading it with
/// `VirtualPath::from_string` turns it into `Physical`, losing the scheme, host and port. Building
/// from the current (the base point for a search result) keeps the location.
///
/// How it differs from [`child_location_of`]: that one is for identity keys, rebuilds the child
/// with `join(name)`, and gives `None` for a place that cannot be built. This one is a **total rule
/// that trusts the row's value**, rebuilds only the FS where the boundary form and the canonical
/// URL differ, and falls to `from_string` for the rest (the value is identical to before). That is
/// why Physical's `\\?\` and Graph's `webUrl` are not rebuilt with `join(name)`. It never returns
/// `None` (a Shell or a section heading also falls to `from_string` = as before).
pub fn row_location_of(current: &VirtualPath, path: &Path) -> VirtualPath {
    match current {
        VirtualPath::Search { base, .. } => base.sibling_from_fs_path(path),
        _ => current.sibling_from_fs_path(path),
    }
}

/// The **ancestor witness** for judging the "location" restriction of an auto-assignment rule
/// (#1455). `None` if there is no material to judge with.
///
/// Ordinarily it is the item's location itself ([`item_canonical_url`]). The reason the identity
/// key will not do is that the identity key of a flat-ID cloud (Google Drive / Box) is the item's
/// own opaque ID (`gdrive://abc123`) = it has no ancestors, so following ancestors with it makes a
/// rule restricted to a location miss every item.
///
/// # In a search result the ancestors cannot be built from the row alone
///
/// Building the location from a search-result row goes through
/// [`VirtualPath::sibling_from_fs_path`], but for flat-ID clouds that falls to
/// `from_string("gdrive://{id}")` there——**the row's `path` has no ancestors**.
///
/// So **read the road the enumeration descended** (#1947). [`RelativeLocation::location`] carries
/// the canonical location of the folder where the item sits, so building the item's child from it
/// gives the same value as ordinary browsing. If there is no location (`relative_dir` is `None`) =
/// **directly under the base point**, so build from the base point.
///
/// For a producer that could not carry it, the **base point represents it** as before. Every item a
/// recursive enumeration returns is under the base point, so if the base point is under the
/// restriction, every item is too. This form is correct only when "the base point is under the
/// restriction"; when the base point is above the restriction it drops items that might match, but
/// that is the same way of leaning as for update time, **excluding what cannot be confirmed**, and
/// is safer than over-assigning.
///
/// ## Why "no location" may be treated as directly under the base point
///
/// A `None` of `relative_dir` is the existing contract "location = the origin itself" (the shape in
/// which the "Location" column of `compute_roles` is blank), but in Box's server-side search it can
/// be `None` even for a response that lacks `path_collection` ——the location is then truly unknown.
/// It is still fine to build from the base point because the use of this value is only
/// [`is_key_at_or_under`], and the result **matches representing it by the base point**: if the
/// restriction is the same as or above the base point, true (Box's search is limited to under the
/// base point by `ancestor_folder_ids`, so this is right), and if the restriction is deeper than
/// the base point, `{base}/{id}:{name}` does not fall under it, so false.
///
/// [`RelativeLocation::location`]: crate::domain::file_system::RelativeLocation::location
///
/// # When there is no witness
///
/// The cross-cutting aggregate (`tag://{id}`) and pinned lists have a different source per item and
/// no base point. If the row's value is a flat ID, there is no way to follow the ancestors, and it
/// is `None` (a rule with a location does not match). A rule without a location does not look at
/// this value, so it works as usual.
pub fn scope_witness(current: &VirtualPath, item: &FileItem) -> Option<String> {
    if let VirtualPath::Search { base, .. } = current
        && matches!(
            **base,
            VirtualPath::GoogleDrive { .. } | VirtualPath::Box { .. } | VirtualPath::PCloud { .. }
        )
    {
        let dir = match item.relative_dir.as_ref() {
            None => Some(base.as_ref()),
            Some(rel) => rel.location(),
        };
        return match dir {
            Some(dir) => canonical_url_of(dir, &item.name, &item.path),
            None => Some(base.to_canonical_url()),
        };
    }
    item_canonical_url(current, item)
}

/// The **duplication destination** of one search-result (`search://`) item——the item's own parent
/// folder (#2261). `None` if it cannot be derived or the place should not be a duplication
/// destination.
///
/// Duplication is an operation that puts into the current, but the current of a search result is a
/// synthetic location pointing nowhere, so using the same rule as the ordinary view
/// (`pane.get_current_path()`) would break. Here the "original place" is obtained from the row side
/// and made the duplication destination.
///
/// - **A search based at the Recycle Bin** ([`VirtualPath::is_recycle_bin`]) is `None`. A duplicate
///   cannot be made inside the Recycle Bin.
/// - **Flat-ID clouds** (Google Drive / Box) have no ancestors in the row's `path`
///   (`gdrive://{id}`), and the parent cannot be restored with `sibling_from_fs_path`. For the same
///   reason as [`scope_witness`], read the **location carried by the enumeration**
///   ([`RelativeLocation::location`]). If `relative_dir` is `None`, it is directly under the base
///   point (the same existing contract as `scope_witness`), so the base point itself. If it is
///   carried, the value of `location()`; if it is carried but could not be built (`location()` is
///   `None`), `None` is passed on as it is.
///
///   **Exception: an item of a Box server-side search response lacking `path_collection` is
///   duplicated into the base point.** `search_relative_dir` returns the same `None` as directly
///   under the base point even for that response, and here it cannot be told apart. In
///   `scope_witness` this ambiguity does not change the result (the use is only
///   `is_key_at_or_under`), but for a write destination it does. Requesting `path_collection` and
///   not getting it back is an unexpected response from Box (it is normally included in a search by
///   `ancestor_folder_ids`), so until the producer side can tell them apart this exception is
///   stated as a contract.
/// - **Otherwise** (hierarchical-path FS), the parent can be reliably obtained from the row's
///   `item.path` itself (the server search of Graph / Dropbox may not carry the location, but with
///   hierarchical paths the parent boundary path is obtained with `split_child`, so there is no
///   need to rely on that). The parent's boundary path is cut out with [`split_child`] and
///   normalized from the base point with [`VirtualPath::sibling_from_fs_path`].
pub fn search_hit_parent(current: &VirtualPath, item: &FileItem) -> Option<VirtualPath> {
    let VirtualPath::Search { base, .. } = current else {
        return None;
    };
    if base.is_recycle_bin() {
        return None;
    }
    if matches!(
        **base,
        VirtualPath::GoogleDrive { .. } | VirtualPath::Box { .. } | VirtualPath::PCloud { .. }
    ) {
        return match item.relative_dir.as_ref() {
            None => Some(base.as_ref().clone()),
            Some(rel) => rel.location().cloned(),
        };
    }
    let (parent, _name) = crate::domain::fs_boundary_path::split_child(&item.path);
    if parent.as_os_str().is_empty() {
        return None;
    }
    Some(base.sibling_from_fs_path(&parent))
}

/// Whether it is a synthetic list whose items point to "entities elsewhere" (`pinned://` / search
/// results / `tag://{id}`).
///
/// If forgotten to be added, a tag attached on an aggregate view would go into a garbage key
/// derived from `join`, and look as if it were not attached at the original place.
///
/// This predicate also matters beyond canonical URL derivation (#1644). In a synthetic list, **the
/// restore destination of a move's Undo cannot be fixed to one** (`selection_src_parent`)——the
/// parent differs per item, so returning the current (`pinned://` / `search://…`) would make a
/// string pointing nowhere the destination of the restoring transfer.
pub fn is_synthetic_listing(current: &VirtualPath) -> bool {
    if matches!(current, VirtualPath::Search { .. }) {
        return true;
    }
    is_cross_fs_listing(current)
}

/// Whether it is a list where **the source FS can differ per item** (#1644 / #1318). `pinned://` /
/// `sync://` and `tag://{id}`.
///
/// A row of `sync://` (#1508 / #2440) is the root of a sync client (an absolute local path such as
/// `C:\Users\x\OneDrive`) and cannot be looked up by the current's section pseudo FS. Re-resolve
/// per row.
///
/// The difference from [`is_synthetic_listing`] is **search results**, which are not included here.
/// A search is "the result of recursively scanning one base FS", so the item's FS is always that
/// one base——the right form is for the pane's `SearchFileSystem` to delegate to the base.
///
/// # Why search must not be mixed in
///
/// The item path of a search result **does not represent the item's own FS**. A row of a search
/// based at the Recycle Bin (#1586) holds a **local physical path** `C:\$Recycle.Bin\…\$R…`, and
/// the base FS is `ShellFileSystem`. A search based at an archive likewise has the form
/// `archive.zip\inner`, and `VirtualPath::from_string` does not interpret this as an archive (it
/// falls to local). Re-resolving per item would **mistake the source FS, which cannot be known
/// without looking at the base point**.
///
/// The cross-cutting aggregate of tags (`tag://{id}`, #1318) truly has a different FS per item
/// (local and cloud tags line up in the same list), so it belongs here. **The "Tags" section
/// heading (`tag://`) does not** ——its children are the tags themselves (`tag://{id}`), not items
/// pointing to entities, so it is right for [`is_section_listing`] to reject it as out of scope.
pub fn is_cross_fs_listing(current: &VirtualPath) -> bool {
    match current {
        VirtualPath::Physical(p) => {
            let p = p.to_string_lossy();
            p == crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH
                || p == crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH
        }
        VirtualPath::TagQuery { .. } => true,
        _ => false,
    }
}

/// Whether the current is a section heading (`drives://` etc.). The decision is left to the single
/// source in the scheme registry.
fn is_section_listing(current: &VirtualPath) -> bool {
    matches!(current, VirtualPath::Physical(p)
        if super::is_section_root(&p.to_string_lossy()))
}

/// Turns one item of a list into a key representing **the item's identity** (#1317). `None` if the
/// place cannot be derived.
///
/// The assignment target of a tag uses this. The only difference from [`item_canonical_url`] is
/// flat-ID clouds (Google Drive / Box), where **the item's own opaque ID** is the key.
///
/// # Why it is separate from "the place you can navigate to"
///
/// What pins (#657) want is a **representation you can navigate to**, so the canonical URL of
/// Google Drive is a form chaining ancestors and display names, like
/// `gdrive://root:Google%20Drive/abc123:report`. Using this as a tag key would make **the key
/// change after renaming the file once, and the attached tag silently come off** (the same for a
/// move). In a search-result list the item arrives in the form `gdrive://abc123`, so there is also
/// a mismatch where the same file gets a different key from ordinary browsing.
///
/// The opaque ID points to the file itself and depends on neither the name nor the place. This is
/// exactly the identity a tag wants, so it is adopted.
///
/// For local and other FS it is the same value as [`item_canonical_url`] (the path is the identity
/// itself). Its move follow-up is handled by #1319.
pub fn item_identity_key(current: &VirtualPath, item: &FileItem) -> Option<String> {
    identity_key_of(current, &item.name, &item.path)
}

/// The same rule as [`item_identity_key`], looked up from `(display name, location)` without
/// building a `FileItem`. For the reason for the split, see [`canonical_url_of`].
pub fn identity_key_of(current: &VirtualPath, name: &str, path: &Path) -> Option<String> {
    if matches!(
        current,
        VirtualPath::GoogleDrive { .. } | VirtualPath::Box { .. } | VirtualPath::PCloud { .. }
    ) {
        // `path` is `gdrive://{id}` / `box://{id}`. It has no display-name segment, so the round
        // trip `from_string` → `to_canonical_url` falls to the canonical form of just the ID. The
        // same item coming from a synthetic list (a search result) becomes the same string through
        // this route.
        return Some(VirtualPath::from_string(&path.to_string_lossy()).to_canonical_url());
    }
    canonical_url_of(current, name, path)
}

/// The identity key of the **location itself** (#1319). `None` if it cannot be derived.
///
/// Used when the target is not a list row but a place——a tree node (the in-place rename of #1050).
/// Unlike a list row, "which list it was in" is not needed, but only for flat-ID clouds the
/// canonical URL is a form chaining ancestors and display names (`gdrive://root:Drive/abc:report`),
/// so as with [`item_identity_key`] it is reduced to **only the trailing ID**.
pub fn location_identity_key(location: &VirtualPath) -> Option<String> {
    let flat_id = match location {
        VirtualPath::GoogleDrive { segments } => Some(("gdrive://", segments)),
        VirtualPath::Box { segments } => Some(("box://", segments)),
        VirtualPath::PCloud { segments } => Some(("pcloud://", segments)),
        _ => None,
    };
    if let Some((scheme, segments)) = flat_id {
        let (id, _) = segments.last()?;
        return Some(VirtualPath::from_string(&format!("{scheme}{id}")).to_canonical_url());
    }
    if location.is_shell() || is_section_listing(location) || is_synthetic_listing(location) {
        return None;
    }
    Some(location.to_canonical_url())
}

/// The **identity key** of the entity born at the destination by a transfer (copy / move) (#1319).
/// `None` if it cannot be derived.
///
/// `rel_dir` is the sequence of segments cut under the destination by hierarchy preservation
/// (#1645) (empty = directly under the destination). `dest_boundary` is the **actual landing
/// place** the job reported (FS boundary form), and the name is taken from it ——the resolution of a
/// unique name (`a (2).txt`) happens on the worker side, so it cannot be decided at submission.
///
/// # Do not follow when the destination is a flat-ID cloud
///
/// The identity key of Google Drive / Box is the item's own opaque ID, and cannot be built from the
/// destination directory and the name. The job reports the real ID, but a native transfer (within
/// the same FS) may also return a synthetic path——**if mistaken, the tag is attached to a
/// nonexistent key** (it disappears from the original file and appears nowhere). The inability to
/// derive is expressed by `None`, and no following is done.
///
/// There is almost no real harm. A move or rename **inside** a flat-ID FS does not change the ID =
/// does not change the key, so following is not needed in the first place (exactly the reason P1
/// chose the ID as the key). What remains is only the case of "moved from a hierarchical-path FS to
/// a flat-ID cloud", where the source key is left behind as debris (a target of cleanup).
pub fn transferred_identity_key(
    dest_dir: &VirtualPath,
    rel_dir: &[String],
    dest_boundary: &Path,
) -> Option<String> {
    // MEGA (#2536) cannot be built either: the boundary path's segments are node handles, while
    // `rel_dir` and the name are display names. Building from the destination directory and the
    // name gives the nonexistent key `/<h>/report.txt`. The routes where the results come back as
    // handles——a native move within the same FS (#2755) and a streaming transfer from another FS
    // (the job re-fetches with `landed_identity`, #2763)——are built by the tag follow-up with
    // [`natively_moved_identity_key`].
    if matches!(
        dest_dir,
        VirtualPath::GoogleDrive { .. }
            | VirtualPath::Box { .. }
            | VirtualPath::PCloud { .. }
            | VirtualPath::Mega { .. }
    ) {
        return None;
    }
    // Cannot transfer to a place with no entity. Reaching here is unexpected, but to avoid making a
    // key pointing nowhere with `join`, it is rejected at the entrance (the same convention as
    // [`item_canonical_url`]).
    if dest_dir.is_shell() || is_section_listing(dest_dir) || is_synthetic_listing(dest_dir) {
        return None;
    }
    let name = dest_boundary.file_name()?.to_string_lossy().to_string();
    if name.is_empty() {
        return None;
    }
    // Cannot be built for a place with nothing under it (an opaque sharing link, #1808) either.
    // `join` returns `None`, so it is passed on as "cannot be derived" as it is——forcing a build
    // here would send the tag to a key pointing nowhere (the same way of breaking as the flat ID
    // above).
    let mut target = dest_dir.clone();
    for seg in rel_dir {
        target = target.join(seg)?;
    }
    Some(target.join(&name)?.to_canonical_url())
}

/// The identity key of the entity that arrived at the destination by a **native move** within the
/// same FS (#2755). `None` if it cannot be derived.
///
/// A MEGA move (`m`) does not change the node's handle. The actual destination the job reports is
/// `/<destination chain>/<original handle>`, which is itself the key the list row derives
/// (`identity_key_of`). `rel_dir` is not used, because the actual destination carries the whole
/// chain.
///
/// Even for a streaming transfer from another FS, the job records with `/<chain>/<new handle>` of
/// the node it wrote the results for (`landed_identity`, #2763), so it can be built by the same
/// rule (the items under it one at a time from the recorded landing). A name of 8 alphanumeric
/// characters such as `Document` cannot be told from a handle by form, so **whether it is a route
/// where the results come back as handles is decided by the caller** (the identity of the source FS
/// and the destination FS, the job's contract). Here only whether the last segment has the form of
/// a handle is looked at.
///
/// For anything other than MEGA it delegates to [`transferred_identity_key`] (behavior unchanged).
pub fn natively_moved_identity_key(
    dest_dir: &VirtualPath,
    rel_dir: &[String],
    dest_boundary: &Path,
) -> Option<String> {
    if !matches!(dest_dir, VirtualPath::Mega { .. }) {
        return transferred_identity_key(dest_dir, rel_dir, dest_boundary);
    }
    let tail = dest_boundary
        .to_string_lossy()
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())?
        .to_string();
    if !looks_like_mega_handle(&tail) {
        return None;
    }
    Some(
        dest_dir
            .sibling_from_fs_path(dest_boundary)
            .to_canonical_url(),
    )
}

/// Whether the boundary path's segment is not the display name but the item's identity (a node
/// handle) in the location (MEGA, #2763). For an item carried to that destination from another FS,
/// both the top and what is under it get new handles, so replacing the source key's prefix does not
/// give the destination key.
pub fn names_by_identity(location: &VirtualPath) -> bool {
    matches!(location, VirtualPath::Mega { .. })
}

/// The form of a MEGA node handle (8 characters, ASCII alphanumerics, `-` and `_`). The same rule
/// as `is_handle` in `infrastructure/mega_filesystem/path.rs` (duplicated because of the layer
/// direction).
fn looks_like_mega_handle(text: &str) -> bool {
    text.len() == 8
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The identity key after a rename (#1319). `None` if it cannot be derived.
///
/// The key of a flat-ID cloud (Google Drive / Box) is the item's own opaque ID, so it **does not
/// change on rename**. `None` serves as both "cannot be derived" and "unchanged"——the caller is
/// right not to re-attach in either case.
pub fn renamed_identity_key(old_key: &str, new_name: &str) -> Option<String> {
    let old = VirtualPath::from_string(old_key);
    // MEGA (#2536) is the same: the key is the **chain of handles**, and the node's handle does not
    // change on rename. Building by name would give `/<parent>/<new name>`, a key pointing nowhere.
    if matches!(
        old,
        VirtualPath::GoogleDrive { .. }
            | VirtualPath::Box { .. }
            | VirtualPath::PCloud { .. }
            | VirtualPath::Mega { .. }
    ) {
        return None;
    }
    Some(old.parent()?.join(new_name)?.to_canonical_url())
}

/// The URL scheme (`gdrive://`) of a location in a flat-ID cloud (Google Drive / Box / pCloud), where
/// the key of an item is its own ID. `None` elsewhere.
pub fn flat_id_scheme(location: &VirtualPath) -> Option<&'static str> {
    match location {
        VirtualPath::GoogleDrive { .. } => Some("gdrive://"),
        VirtualPath::Box { .. } => Some("box://"),
        VirtualPath::PCloud { .. } => Some("pcloud://"),
        _ => None,
    }
}

/// The identity key of an item that **was recreated** and landed in a flat-ID cloud (Google Drive /
/// Box) (#2508). `None` if `old_key` is not the old key of that item.
///
/// Restoring (Undo) an item moved from a cloud elsewhere recreates the entity in the cloud, so the
/// ID changes. The key is the ID itself, so it cannot be derived with [`renamed_identity_key`],
/// which builds from the name——build it from the ID of the landing the results reported (`actual`.
/// A bare ID in the boundary form or `gdrive://{id}`).
///
/// `planned` is the recorded landing (likewise a bare ID or `gdrive://{id}`), and only when it
/// matches the ID of `old_key` is it regarded as the old key of that item. If the landing's ID is
/// empty or contains a separator (it is not an ID), `None`.
pub fn relanded_flat_id_key(old_key: &str, planned: &Path, actual: &Path) -> Option<String> {
    let old = VirtualPath::from_string(old_key);
    let scheme = flat_id_scheme(&old)?;
    let id_of = |p: &Path| {
        let s = p.to_string_lossy().into_owned();
        s.strip_prefix(scheme).map(str::to_string).unwrap_or(s)
    };
    if old.fs_boundary_path().to_string_lossy() != id_of(planned) {
        return None;
    }
    let new_id = id_of(actual);
    if new_id.is_empty() || new_id.contains(['/', '\\']) {
        return None;
    }
    location_identity_key(&VirtualPath::from_string(&format!("{scheme}{new_id}")))
}

/// The identity key of an item that **was recreated** and landed in MEGA (#2764). `None` if
/// `old_key` is not the old key of that item. The MEGA version of [`relanded_flat_id_key`].
///
/// An Undo of an item carried out of MEGA, or a Redo from local to MEGA, rewrites the entity, so
/// the node's handle changes. The key is the chain of handles, so putting it back to the key of the
/// old handle would not attach to the new entity and the old key would become debris. Build it from
/// the results the job reported (`actual`, `/<chain>/<new handle>`).
///
/// `planned` is the recorded landing (`/<chain>/<old handle>`), and only when it matches the
/// boundary path of `old_key` is it regarded as the old key of that item. If the last segment of
/// `actual` does not have the form of a handle (a synthetic path in the form of a name
/// `/<chain>/report.txt` = a landing that could not be re-fetched), `None`. However, a name of 8
/// alphanumeric characters such as `Makefile` cannot be told from a handle by form——the caller
/// presupposes that this is a route where the results come back as handles (the job re-fetches with
/// `landed_identity`, and emits `log::error!` if it cannot).
pub fn relanded_handle_key(old_key: &str, planned: &Path, actual: &Path) -> Option<String> {
    let old = VirtualPath::from_string(old_key);
    if !matches!(old, VirtualPath::Mega { .. }) || old.fs_boundary_path() != planned {
        return None;
    }
    let tail = actual
        .to_string_lossy()
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())?
        .to_string();
    if !looks_like_mega_handle(&tail) {
        return None;
    }
    Some(old.sibling_from_fs_path(actual).to_canonical_url())
}

/// Whether `key` is `ancestor` itself or under it (#1319).
///
/// When a folder is moved, **all the assignments under it** become targets of re-attachment. This
/// is the chief culprit of "after tidying up, all the tags came off", and happens more easily than
/// a move of a single item.
///
/// A separator is added to the check because the canonical URL is a form chaining segments with `/`
/// (`file:///C:/work/a.txt`). With a bare prefix match, `file:///C:/work2` would look like it is
/// under `file:///C:/work`, and would drag in the tags of the neighboring folder.
pub fn is_key_at_or_under(key: &str, ancestor: &str) -> bool {
    key == ancestor
        || (key.starts_with(ancestor) && key.as_bytes().get(ancestor.len()) == Some(&b'/'))
}

/// Replaces the `ancestor` part of `key` with `new_ancestor` (#1319). `None` if it is not under it.
///
/// The remaining segments are joined as they are. The canonical URL is already percent-encoded per
/// segment (`file:///C:/My%20Docs/a.txt`), so cutting and joining does not break the encoding.
pub fn rebase_identity_key(key: &str, ancestor: &str, new_ancestor: &str) -> Option<String> {
    if !is_key_at_or_under(key, ancestor) {
        return None;
    }
    Some(format!("{new_ancestor}{}", &key[ancestor.len()..]))
}

/// For a flat-ID cloud (Google Drive / Box), builds the child path from the ID of `item.path`.
///
/// When the child cannot be built (the current is not a path of that service, etc.), `item.path` is
/// interpreted as it is. The display-name segment is dropped, but the ID is kept, so the target
/// pointed to does not change.
fn flat_id_child(current: &VirtualPath, name: &str, path: &Path, scheme: &str) -> VirtualPath {
    let raw = path.to_string_lossy();
    let file_id = raw.strip_prefix(scheme).unwrap_or(&raw);
    let child = if scheme == "gdrive://" {
        current.google_drive_child(file_id, name)
    } else if scheme == "pcloud://" {
        current.pcloud_child(file_id, name)
    } else {
        current.box_child(file_id, name)
    };
    child.unwrap_or_else(|| VirtualPath::from_string(&raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- The "ancestor witness" of the location restriction (#1455) ----

    /// In an ordinary list, the witness is the item's location itself.
    #[test]
    fn a_witness_in_a_normal_listing_is_the_item_location() {
        let current = VirtualPath::from_string(r"C:\work");
        let row = item("a.txt", r"C:\work\a.txt");
        assert_eq!(
            scope_witness(&current, &row),
            item_canonical_url(&current, &row)
        );
    }

    /// When walking an ordinary flat-ID cloud, the location has the form chaining ancestors and
    /// display names, so it serves as the witness as it is.
    #[test]
    fn a_witness_on_a_flat_id_cloud_listing_keeps_the_ancestors() {
        let current = VirtualPath::from_string("gdrive://root:Google%20Drive/fld123:報告");
        let row = item("a.txt", "gdrive://abc123");
        let witness = scope_witness(&current, &row).expect("can be derived");
        assert!(
            witness.starts_with(&current.to_canonical_url()),
            "does not include the ancestors: {witness}"
        );
    }

    /// **In a search based at a flat-ID cloud, the ancestors cannot be restored from the row.**
    ///
    /// This is because `sibling_from_fs_path` falls to `gdrive://{id}`, and passing it as it is
    /// would make a rule with a restricted location fail to match only in search results (although
    /// it matches in an ordinary list). So build the item's child from the **location carried by
    /// the enumeration** (#1947).
    #[test]
    fn a_witness_in_a_search_over_a_flat_id_cloud_uses_the_carried_location() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        // The scan has descended to `報告` ("report").
        let dir = base
            .google_drive_child("fld123", "報告")
            .expect("child of Google Drive");
        let row = located(item("a.txt", "gdrive://abc123"), Some(dir.clone()));

        // The bare location has lost its ancestors (this was the hole).
        assert_eq!(
            item_canonical_url(&current, &row).as_deref(),
            Some("gdrive://abc123")
        );
        // The witness is a child of the carried location = the same value as ordinary browsing. It
        // also matches a restriction deeper than the base point.
        assert_eq!(
            scope_witness(&current, &row),
            item_canonical_url(&dir, &row),
            "must be the same as the location built in an ordinary list"
        );
        assert!(
            is_key_at_or_under(
                &scope_witness(&current, &row).unwrap(),
                &dir.to_canonical_url()
            ),
            "it must be possible to say it is under a restriction deeper than the base point"
        );
    }

    /// If the location itself is `None`, it is **directly under the base point**. Building from the
    /// base point makes it accurate.
    #[test]
    fn a_witness_without_a_location_is_built_from_the_base() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        let row = item("a.txt", "gdrive://abc123");
        assert_eq!(
            scope_witness(&current, &row),
            item_canonical_url(&base, &row)
        );
    }

    /// For a producer that has a location but **could not carry** the location, the base point
    /// represents it as before.
    ///
    /// It must not be leaned to "directly under the base point" here——turning an inability to
    /// derive into a false location would wrongly say it is inside the restriction
    /// (over-assignment).
    #[test]
    fn a_witness_falls_back_to_the_base_when_the_walk_could_not_carry_a_location() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        let row = located(item("a.txt", "gdrive://abc123"), None);
        assert_eq!(scope_witness(&current, &row), Some(base.to_canonical_url()));
    }

    /// In a search based at a hierarchical-path FS, the row's location is complete, so it is not
    /// leaned to the base point. If it were, a rule specifying a folder deeper than the base point
    /// would spread to every item under it.
    #[test]
    fn a_witness_in_a_search_over_a_hierarchical_fs_stays_on_the_item() {
        let current = VirtualPath::Search {
            base: Box::new(VirtualPath::from_string(r"C:\work")),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("a")),
        };
        let row = item("a.txt", r"C:\work\docs\a.txt");
        assert_eq!(
            scope_witness(&current, &row),
            Some(VirtualPath::from_string(r"C:\work\docs\a.txt").to_canonical_url())
        );
    }

    use crate::domain::file_system::FileType;
    use std::path::PathBuf;

    fn item(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// A row found where the scan descended (#1947). If `location` is `None`, it represents the
    /// stage "there is a location but the location could not be built".
    ///
    /// The segment's name does not affect the derivation of the witness (what is built is the
    /// location). That the value shown in the "Location" column and the witness are different
    /// materials can be told apart here.
    fn located(item: FileItem, location: Option<VirtualPath>) -> FileItem {
        item.with_relative_dir(crate::domain::file_system::RelativeLocation::child(
            None, "報告", '/', location,
        ))
    }

    fn physical(p: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(p))
    }

    /// The search-result location based at `base` (the same value as the pane's current).
    fn search_over(base: &VirtualPath) -> VirtualPath {
        VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("a")),
        }
    }

    #[test]
    fn a_normal_folder_joins_the_name() {
        let url = item_canonical_url(&physical(r"C:\work"), &item("a.txt", r"C:\work\a.txt"))
            .expect("an ordinary folder can be derived");
        assert_eq!(url, physical(r"C:\work\a.txt").to_canonical_url());
    }

    /// In a synthetic list, `item.path` is a complete location. `join` gives
    /// a string pointing nowhere, such as `"pinned://\name"`.
    #[test]
    fn synthetic_listings_use_the_item_path() {
        let pinned = physical("pinned://");
        let url = item_canonical_url(&pinned, &item("work", r"C:\work")).expect("pinned list");
        assert_eq!(url, physical(r"C:\work").to_canonical_url());
        assert!(!url.contains("pinned"));
    }

    /// An item of a search result also points to an entity. If this is dropped, a tag attached on a
    /// search result would look as if it were not attached at the original place.
    #[test]
    fn search_results_use_the_item_path() {
        let search = VirtualPath::from_string("search://file:///C:/work?q=report");
        assert!(
            matches!(search, VirtualPath::Search { .. }),
            "must be interpreted as a search URL: {search:?}"
        );
        let url = item_canonical_url(&search, &item("a.txt", r"C:\work\sub\a.txt"))
            .expect("search results");
        assert_eq!(url, physical(r"C:\work\sub\a.txt").to_canonical_url());
    }

    /// Using `join(&item.name)` for a flat-ID cloud concatenates the display name into the
    /// position of the ID (the API returns 404, #774). Build the child from the ID.
    #[test]
    fn flat_id_clouds_address_by_id_not_by_display_name() {
        let current = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let url = item_canonical_url(&current, &item("報告書.docx", "gdrive://abc123"))
            .expect("Google Drive");
        assert!(
            url.contains("abc123"),
            "the ID must be contained in the key: {url}"
        );
        assert!(
            !url.contains("gdrive://root/%E5%A0%B1"),
            "the display name must not be concatenated as the ID: {url}"
        );

        let current = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        let url = item_canonical_url(&current, &item("report.docx", "box://99887")).expect("Box");
        assert!(url.contains("99887"), "{url}");
    }

    /// The tag key (#1317) for a flat-ID cloud is **only the item's own ID**.
    ///
    /// If the "place you can navigate to" (the form chaining display names) were used as the key,
    /// the key would change the moment the file is renamed and the attached tag would silently come
    /// off. It would also disagree with the same item coming from a search result.
    #[test]
    fn the_tag_key_of_a_flat_id_cloud_item_is_just_its_id() {
        let browsing = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let it = item("報告書.docx", "gdrive://abc123");

        let navigable = item_canonical_url(&browsing, &it).expect("navigable location");
        let identity = item_identity_key(&browsing, &it).expect("identity key");
        assert_ne!(navigable, identity, "the two should be different");
        assert_eq!(identity, "gdrive://abc123");

        // The same key even after a rename. The "place you can navigate to" side changes.
        let renamed = item("最終報告書.docx", "gdrive://abc123");
        assert_eq!(
            item_identity_key(&browsing, &renamed).as_deref(),
            Some("gdrive://abc123")
        );
        assert_ne!(
            item_canonical_url(&browsing, &renamed).as_deref(),
            Some(navigable.as_str())
        );

        // It also matches the same item coming from a search result.
        let search = VirtualPath::from_string("search://gdrive://root?q=report");
        assert_eq!(
            item_identity_key(&search, &it).as_deref(),
            Some("gdrive://abc123")
        );

        // Box follows the same rule.
        let box_dir = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        assert_eq!(
            item_identity_key(&box_dir, &item("report.docx", "box://99887")).as_deref(),
            Some("box://99887")
        );
    }

    /// Locally, the tag key and the "place you can navigate to" are the same (the path is the
    /// identity itself).
    #[test]
    fn the_tag_key_of_a_local_item_matches_its_location() {
        let dir = physical(r"C:\work");
        let it = item("a.txt", r"C:\work\a.txt");
        assert_eq!(item_identity_key(&dir, &it), item_canonical_url(&dir, &it));
    }

    /// A search result is a "synthetic list" but not a "cross-cutting aggregate list" (#1644).
    ///
    /// Using one predicate for both would mean re-fetching the transfer's source FS **from the item
    /// path**. The item path of a search result does not represent the item's own FS——a row of a
    /// search based at the Recycle Bin (#1586) is the local physical path `C:\$Recycle.Bin\…\$R…`,
    /// but the base FS is `ShellFileSystem`, and `from_string` does not interpret
    /// `archive.zip\inner` of a search based at an archive as an archive. Both "cannot be known
    /// without looking at the base point", so search is left on the side that delegates to the
    /// single base.
    #[test]
    fn a_search_listing_is_synthetic_but_not_cross_fs() {
        let search = VirtualPath::from_string("search://file:///C:/work?q=report");
        assert!(matches!(search, VirtualPath::Search { .. }), "{search:?}");
        assert!(
            is_synthetic_listing(&search),
            "a search is a synthetic list"
        );
        assert!(
            !is_cross_fs_listing(&search),
            "a search is not a cross-cutting aggregate list"
        );

        // Pinned is true for both (the real thing, where the FS can differ per item).
        let pinned = physical("pinned://");
        assert!(is_synthetic_listing(&pinned));
        assert!(is_cross_fs_listing(&pinned));

        // A synced folder (#2440) is also true for both (the row is an absolute local path, and the
        // FS is looked up per row).
        let synced = physical("sync://");
        assert!(is_synthetic_listing(&synced));
        assert!(is_cross_fs_listing(&synced));

        // An ordinary folder is neither.
        let dir = physical(r"C:\work");
        assert!(!is_synthetic_listing(&dir));
        assert!(!is_cross_fs_listing(&dir));
    }

    /// The tag **aggregate** (`tag://{id}`) is true for both, and the **heading** (`tag://`) is
    /// false for both (#1318).
    ///
    /// Two stages of the same scheme must not be served by one predicate. The heading's children
    /// are the tags themselves (synthetic nodes not pointing to entities), so neither the
    /// derivation of a canonical URL nor the resolution of the transfer's source holds ——it is
    /// right for `item_canonical_url` to treat the heading as a section and drop it to `None`.
    #[test]
    fn a_tag_aggregate_is_cross_fs_but_its_section_header_is_not() {
        let aggregate = VirtualPath::from_string("tag://t1");
        assert!(
            matches!(aggregate, VirtualPath::TagQuery { .. }),
            "{aggregate:?}"
        );
        assert!(
            is_synthetic_listing(&aggregate),
            "an aggregate is a synthetic list"
        );
        assert!(
            is_cross_fs_listing(&aggregate),
            "an aggregate is a cross-cutting aggregate list"
        );

        let header = VirtualPath::from_string("tag://");
        assert!(matches!(header, VirtualPath::Physical(_)), "{header:?}");
        assert!(
            !is_synthetic_listing(&header),
            "a heading is not a synthetic list"
        );
        assert!(
            !is_cross_fs_listing(&header),
            "a heading is not a cross-cutting aggregate list"
        );
        assert_eq!(
            item_canonical_url(&header, &item("作業中", "tag://t1")),
            None,
            "a heading's child has no canonical URL (out of scope as a section)"
        );
    }

    /// Under a section heading nothing can be derived. The decision is left to the registry, not an
    /// individual enumeration, so this does not change when sections are added (`wsl://` was missed
    /// in #658).
    #[test]
    fn section_headers_yield_nothing() {
        for spec in super::super::section_specs() {
            // Home and pins are treated separately (a pin is a synthetic list, and Home has no
            // children). A synced folder (#2440) is also a synthetic list like a pin, and the row's
            // own absolute path is the canonical URL.
            if spec.root_path == "pinned://" || spec.root_path == "sync://" {
                continue;
            }
            assert_eq!(
                item_canonical_url(&physical(spec.root_path), &item("x", "x")),
                None,
                "root={}",
                spec.root_path
            );
        }
        assert_eq!(
            item_canonical_url(
                &physical("sync://"),
                &item("OneDrive", r"C:\Users\x\OneDrive")
            ),
            Some(physical(r"C:\Users\x\OneDrive").to_canonical_url()),
            "a synced-folder row's own absolute path is its canonical URL (a synthetic list like pins)"
        );
        assert_eq!(
            item_canonical_url(
                &VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()),
                &item("x", "x")
            ),
            None
        );
    }

    // ===== Follow-up on move and rename (#1319) =====

    /// The destination's name is taken from the **results**. It cannot be decided at submission
    /// (the resolution of a unique name `a (2).txt` happens on the worker side), so building with
    /// the submitted name would move the tag to a nonexistent key.
    #[test]
    fn a_transferred_key_takes_its_name_from_the_actual_destination() {
        let key = transferred_identity_key(
            &physical(r"C:\dst"),
            &[],
            std::path::Path::new(r"C:\dst\a (2).txt"),
        )
        .expect("should be derivable");
        assert_eq!(key, physical(r"C:\dst\a (2).txt").to_canonical_url());
    }

    /// Pass the placement of hierarchy preservation (#1645). If not passed, **only the follow-up
    /// silently flattens** ——two files of the same name from different folders gather into one key,
    /// and one of the tags disappears.
    #[test]
    fn a_transferred_key_goes_under_the_recreated_hierarchy() {
        let key = transferred_identity_key(
            &physical(r"C:\dst"),
            &["2024".to_string(), "Q1".to_string()],
            std::path::Path::new(r"C:\dst\2024\Q1\a.txt"),
        )
        .expect("should be derivable");
        assert_eq!(key, physical(r"C:\dst\2024\Q1\a.txt").to_canonical_url());
    }

    /// For a connection file system, the boundary path (`/home/alice/a.txt`) and the canonical URL
    /// (`sftp://host/home/alice/a.txt`) are different things. Take only the name from the results,
    /// and build the key from the **destination location** side.
    #[test]
    fn a_transferred_key_on_a_connection_fs_is_built_from_the_destination_location() {
        let dest = VirtualPath::from_string("sftp://host/home/alice");
        assert!(matches!(dest, VirtualPath::Sftp { .. }), "{dest:?}");
        let key = transferred_identity_key(&dest, &[], std::path::Path::new("/home/alice/a.txt"))
            .expect("should be derivable");
        assert_eq!(
            key,
            dest.join("a.txt")
                .expect("a place that has children")
                .to_canonical_url()
        );
        assert!(key.starts_with("sftp://"), "{key}");
    }

    /// Do not follow if the destination is a flat-ID cloud. The ID cannot be built from the
    /// destination directory and the name, and if mistaken, the tag is attached to a nonexistent
    /// key (it disappears from the original file).
    #[test]
    fn a_flat_id_destination_is_not_followed() {
        let gdrive = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        assert_eq!(
            transferred_identity_key(&gdrive, &[], std::path::Path::new("newid123")),
            None
        );
        let box_dir = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        assert_eq!(
            transferred_identity_key(&box_dir, &[], std::path::Path::new("99887")),
            None
        );
    }

    /// A synthetic list (`pinned://` / `tag://{id}` / search results) has no entity, so it cannot
    /// be a destination.
    #[test]
    fn a_synthetic_listing_is_never_a_transfer_destination() {
        for dest in [
            physical(crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH),
            VirtualPath::from_string("tag://t1"),
            VirtualPath::from_string("search://file:///C:/work?q=a"),
        ] {
            assert_eq!(
                transferred_identity_key(&dest, &[], std::path::Path::new(r"C:\dst\a.txt")),
                None,
                "dest={dest:?}"
            );
        }
    }

    /// **For a row of a list showing a sharing link, the row's path is the location as it is**
    /// (#1808).
    ///
    /// A sharing link has nothing under it, so `join` returns `None`. Forcing a build here would
    /// make the pin and tag keys **"another sharing URL" pointing nowhere** (the same shape as
    /// `join(&item.name)` breaking on a flat-ID cloud). A row of a list through a sharing link is
    /// Graph's `webUrl` = the resolved canonical URL, so using that gives the same key as ordinary
    /// browsing.
    #[test]
    fn a_row_under_a_sharing_link_keeps_its_own_location() {
        let share =
            VirtualPath::from_string("https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd");
        assert!(share.is_opaque_sharing_location(), "{share:?}");
        let row = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/Q1.xlsx";
        let location =
            child_location_of(&share, "Q1.xlsx", Path::new(row)).expect("can be derived");
        assert_eq!(location, VirtualPath::from_string(row));
        // That it is not a value chaining a name onto the sharing link. An equality comparison
        // alone would pass by rewriting the expectation, so also check that the decision is off.
        assert!(!location.is_opaque_sharing_location(), "{location:?}");
        // It becomes the same key as when the same place is viewed in ordinary browsing (a tab of
        // the resolved URL).
        let resolved = VirtualPath::from_string(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports",
        );
        assert_eq!(
            canonical_url_of(&share, "Q1.xlsx", Path::new(row)),
            canonical_url_of(&resolved, "Q1.xlsx", Path::new(row)),
        );
    }

    /// Do not follow if the destination is a sharing link (#1808). The transfer destination's key
    /// cannot be built for a place with nothing under it, and building one would send the tag to a
    /// key pointing nowhere, "another sharing URL" (the same reason as making flat-ID clouds
    /// `None`).
    #[test]
    fn a_transferred_key_into_a_sharing_link_is_not_derivable() {
        let share =
            VirtualPath::from_string("https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd");
        assert_eq!(
            transferred_identity_key(&share, &[], Path::new("a.txt")),
            None,
        );
        // The form that fails at an intermediate segment (`rel_dir`) is the same.
        assert_eq!(
            transferred_identity_key(&share, &["sub".to_string()], Path::new("a.txt")),
            None,
        );
    }

    /// When taking out a folder row of a connection file system as a **location**, keep the source
    /// scheme.
    ///
    /// The item path is an FS boundary form (`/home/alice/sub`), so just `from_string` turns it
    /// into `Physical`. The boundary form is the same, so the transfer itself succeeds, and **only
    /// the tag follow-up flows into the key `file:///home/…`, which nobody points to** (PR #1775
    /// review P2).
    #[test]
    fn a_connection_fs_row_keeps_its_scheme_as_a_location() {
        let current = VirtualPath::from_string("sftp://host/home/alice");
        let row = child_location_of(&current, "sub", Path::new("/home/alice/sub"))
            .expect("can be derived");
        assert!(matches!(row, VirtualPath::Sftp { .. }), "{row:?}");
        // The boundary form is the same as the plain interpretation (the transfer destination does
        // not change = this difference is not visible in the transfer).
        assert_eq!(row.fs_boundary_path(), PathBuf::from("/home/alice/sub"));
        assert!(matches!(
            VirtualPath::from_string("/home/alice/sub"),
            VirtualPath::Physical(_)
        ));
        // If used as the destination location, the follow-up destination stays `sftp://` too.
        let key = transferred_identity_key(&row, &[], Path::new("/home/alice/sub/a.txt"))
            .expect("can be derived");
        assert!(key.starts_with("sftp://"), "{key}");
    }

    /// **A search-result row gets the same identity key as ordinary browsing** (#1774).
    ///
    /// The `path` a row holds is the base FS's boundary path (`/home/alice/a.txt`), not that item's
    /// own canonical URL. With only `from_string` it becomes `Physical` as
    /// `file:///%2Fhome%2Falice%2Fa.txt`, and **the tag's attachment target changes between
    /// browsing and searching although it is the same file**.
    #[test]
    fn a_search_row_on_a_connection_fs_matches_the_browsing_key() {
        let dir = VirtualPath::from_string("sftp://host/home/alice");
        let it = item("a.txt", "/home/alice/a.txt");

        let browsing = item_identity_key(&dir, &it).expect("item being browsed");
        let search =
            item_identity_key(&search_over(&dir), &it).expect("item in the search results");
        assert_eq!(search, browsing);
        assert!(search.starts_with("sftp://"), "{search}");
        // The plain interpretation turns into a local path (this difference is the substance of
        // this Issue).
        assert!(matches!(
            VirtualPath::from_string("/home/alice/a.txt"),
            VirtualPath::Physical(_)
        ));
    }

    /// A base point at an archive is the same. The boundary form is the internal path inside the
    /// archive and has no scheme.
    #[test]
    fn a_search_row_inside_an_archive_matches_the_browsing_key() {
        let dir = VirtualPath::Archive {
            archive_path: Box::new(physical(r"C:\docs.zip")),
            internal_path: PathBuf::from("sub"),
        };
        let it = item("a.txt", "sub/a.txt");

        let browsing = item_identity_key(&dir, &it).expect("item being browsed");
        let search =
            item_identity_key(&search_over(&dir), &it).expect("item in the search results");
        assert_eq!(search, browsing);
        assert!(search.starts_with("archive://"), "{search}");
    }

    /// **A row named like `C:x.txt` in an archive folder gets its own key, not the root entry's**
    /// (#3250).
    ///
    /// The key is built by joining the name onto the current folder, and Windows `Path::join`
    /// reads `C:x.txt` as a drive prefix that replaces the parent. Measured on the real machine: a
    /// tag attached only to the root `C:x.txt` was shown on the row `d/C:x.txt`.
    #[test]
    fn a_drive_like_row_inside_an_archive_folder_gets_its_own_key() {
        let archive = physical(r"C:\docs.zip");
        let folder = VirtualPath::Archive {
            archive_path: Box::new(archive.clone()),
            internal_path: PathBuf::from("d"),
        };
        let root = VirtualPath::Archive {
            archive_path: Box::new(archive),
            internal_path: PathBuf::new(),
        };

        let in_folder = item_identity_key(&folder, &item("C:x.txt", "d/C:x.txt"))
            .expect("a row in an archive folder");
        let at_root =
            item_identity_key(&root, &item("C:x.txt", "C:x.txt")).expect("a row at the root");
        assert_ne!(
            in_folder, at_root,
            "the row in `d` took the root entry's key"
        );
        assert!(
            in_folder.contains("/d/"),
            "the key must keep the parent folder: {in_folder}"
        );
    }

    /// For a base point where the boundary form and the canonical URL match (local, URL-based
    /// clouds, flat ID, the Recycle Bin), **the value does not change**. The restoration was made a
    /// total function, so if this breaks, every base point is dragged along.
    #[test]
    fn a_search_row_on_a_plain_base_keeps_the_item_path() {
        let cases = [
            (physical(r"C:\work"), "a.txt", r"C:\work\sub\a.txt"),
            (
                VirtualPath::from_string("https://www.dropbox.com/home/Work"),
                "a.txt",
                "https://www.dropbox.com/home/Work/Sub/a.txt",
            ),
            (
                VirtualPath::GoogleDrive {
                    segments: vec![("root".into(), "Google Drive".into())],
                },
                "報告書.docx",
                "gdrive://abc123",
            ),
            // A search based at the Recycle Bin (#1586). The children the enumeration returns are
            // absolute paths, not the shell's parsing names.
            (
                VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".into()),
                "$RXYZ.txt",
                r"C:\$Recycle.Bin\S-1-5-21\$RXYZ.txt",
            ),
        ];
        for (base, name, path) in cases {
            let it = item(name, path);
            let key =
                item_identity_key(&search_over(&base), &it).expect("item in the search results");
            assert_eq!(
                key,
                VirtualPath::from_string(path).to_canonical_url(),
                "base={base:?}"
            );
        }
    }

    /// A folder row of a flat-ID cloud builds its child with the ID, not the display name (the
    /// existing convention).
    #[test]
    fn a_flat_id_row_keeps_addressing_by_id() {
        let current = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let row = child_location_of(&current, "報告書", Path::new("gdrive://abc123"))
            .expect("can be derived");
        assert!(matches!(row, VirtualPath::GoogleDrive { .. }), "{row:?}");
        // The boundary form is the real ID at the end. Concatenating the display name into the
        // position of the id makes the API return 404.
        assert_eq!(row.fs_boundary_path(), PathBuf::from("abc123"));
    }

    /// pCloud follows the same convention (#2534): build the child from the row's `pcloud://{id
    /// including the kind prefix}`, the boundary form is the trailing id, and the identity key is
    /// only that id.
    #[test]
    fn a_pcloud_row_keeps_addressing_by_prefixed_id() {
        let current = VirtualPath::PCloud {
            segments: vec![("d0".into(), "pCloud".into())],
        };
        let row = child_location_of(&current, "報告書", Path::new("pcloud://d123"))
            .expect("can be derived");
        assert!(matches!(row, VirtualPath::PCloud { .. }), "{row:?}");
        assert_eq!(row.fs_boundary_path(), PathBuf::from("d123"));

        let it = item("a.txt", "pcloud://f456");
        assert_eq!(
            item_identity_key(&current, &it).as_deref(),
            Some("pcloud://f456")
        );
        assert_eq!(
            location_identity_key(&row).as_deref(),
            Some("pcloud://d123")
        );
        // The ID does not change even on rename, so the key does not move.
        assert_eq!(renamed_identity_key("pcloud://f456", "new.txt"), None);
        // An item that was recreated and landed builds its key from the id of the results.
        assert_eq!(
            relanded_flat_id_key("pcloud://f11", Path::new("f11"), Path::new("f22")),
            Some(VirtualPath::from_string("pcloud://f22").to_canonical_url())
        );
    }

    #[test]
    fn a_renamed_key_replaces_the_last_segment() {
        let old = physical(r"C:\work\a.txt").to_canonical_url();
        assert_eq!(
            renamed_identity_key(&old, "b.txt").as_deref(),
            Some(physical(r"C:\work\b.txt").to_canonical_url().as_str())
        );
    }

    /// A flat-ID cloud's key does not change on rename. `None` represents not "cannot be derived"
    /// but "no need to re-attach" (exactly the reason P1 chose the ID as the key).
    #[test]
    fn renaming_a_flat_id_item_does_not_move_its_key() {
        assert_eq!(
            renamed_identity_key("gdrive://abc123", "新しい名前.docx"),
            None
        );
        assert_eq!(renamed_identity_key("box://99887", "new.docx"), None);
        // For MEGA the key is the chain of handles. The handle does not change on rename (#2536).
        assert_eq!(
            renamed_identity_key("mega://alice@example.com/AbCd1234/EfGh5678", "new.docx"),
            None
        );
    }

    /// #2508: an item that was recreated and landed in a flat-ID cloud builds its key from the ID
    /// of the results. The recorded landing is regarded as the same item whether it is a bare ID or
    /// `gdrive://{id}`.
    #[test]
    fn a_relanded_flat_id_key_is_built_from_the_actual_id() {
        let new_key = VirtualPath::from_string("gdrive://new1").to_canonical_url();
        for planned in ["old1", "gdrive://old1"] {
            assert_eq!(
                relanded_flat_id_key("gdrive://old1", Path::new(planned), Path::new("new1"))
                    .as_deref(),
                Some(new_key.as_str()),
                "{planned}"
            );
        }
        assert_eq!(
            relanded_flat_id_key(
                "gdrive://old1",
                Path::new("old1"),
                Path::new("gdrive://new1")
            )
            .as_deref(),
            Some(new_key.as_str())
        );
        assert_eq!(
            relanded_flat_id_key("box://11", Path::new("11"), Path::new("22")),
            Some(VirtualPath::from_string("box://22").to_canonical_url())
        );
    }

    /// #2764: an item that was recreated and landed in MEGA builds its key from the new handle of
    /// the results. Fails when: the key is not built from the new handle.
    #[test]
    fn a_relanded_handle_key_is_built_from_the_actual_handle() {
        assert_eq!(
            relanded_handle_key(
                "mega://me@example.com/DIRA0001/SUBC0003",
                Path::new("/DIRA0001/SUBC0003"),
                Path::new("/DIRA0001/NEWTOP01"),
            ),
            Some(
                VirtualPath::from_string("mega://me@example.com/DIRA0001/NEWTOP01")
                    .to_canonical_url()
            )
        );
    }

    /// #2764: another item, a landing in the form of a name, and an old key that is not MEGA's are
    /// out of scope.
    #[test]
    fn a_relanded_handle_key_needs_the_same_item_and_a_handle_landing() {
        let old = "mega://me@example.com/DIRA0001/SUBC0003";
        assert_eq!(
            relanded_handle_key(
                old,
                Path::new("/DIRA0001/OTHER001"),
                Path::new("/DIRA0001/NEWTOP01")
            ),
            None
        );
        assert_eq!(
            relanded_handle_key(
                old,
                Path::new("/DIRA0001/SUBC0003"),
                Path::new("/DIRA0001/report.txt")
            ),
            None
        );
        for not_mega in [
            "gdrive://old1",
            &VirtualPath::from_string(r"C:\work\a").to_canonical_url(),
        ] {
            assert_eq!(
                relanded_handle_key(
                    not_mega,
                    Path::new("/DIRA0001/SUBC0003"),
                    Path::new("/DIRA0001/NEWTOP01")
                ),
                None,
                "{not_mega}"
            );
        }
    }

    /// #2508: another item (a different ID), a landing that is not an ID, and a key that can be
    /// built from a path are out of scope.
    #[test]
    fn a_relanded_flat_id_key_needs_the_same_item_and_an_id_landing() {
        assert_eq!(
            relanded_flat_id_key("gdrive://old1", Path::new("other"), Path::new("new1")),
            None
        );
        assert_eq!(
            relanded_flat_id_key("gdrive://old1", Path::new("old1"), Path::new("")),
            None
        );
        assert_eq!(
            relanded_flat_id_key("gdrive://old1", Path::new("old1"), Path::new(r"C:\a.txt")),
            None
        );
        let local = physical(r"C:\work\a.txt").to_canonical_url();
        assert_eq!(
            relanded_flat_id_key(&local, Path::new(r"C:\work\a.txt"), Path::new("new1")),
            None
        );
    }

    /// When a folder is moved, **all the assignments under it** become targets of re-attachment.
    /// This is a route that happens more easily than a move of a single item, and the chief culprit
    /// of "after tidying up, all the tags came off".
    #[test]
    fn descendant_keys_move_with_their_folder() {
        let from = physical(r"C:\work").to_canonical_url();
        let to = physical(r"D:\archive\work").to_canonical_url();
        let child = physical(r"C:\work\docs\a.txt").to_canonical_url();

        assert!(is_key_at_or_under(&child, &from));
        assert_eq!(
            rebase_identity_key(&child, &from, &to).as_deref(),
            Some(
                physical(r"D:\archive\work\docs\a.txt")
                    .to_canonical_url()
                    .as_str()
            )
        );
        // The folder itself is also a target.
        assert_eq!(
            rebase_identity_key(&from, &from, &to).as_deref(),
            Some(to.as_str())
        );
    }

    /// If judged by a prefix match without adding a separator, the **neighboring folder** whose
    /// name merely got longer is read as under it. The tag of `C:\work2` would be dragged in by the
    /// move of `C:\work`.
    #[test]
    fn a_sibling_with_a_longer_name_is_not_under_the_folder() {
        let from = physical(r"C:\work").to_canonical_url();
        let sibling = physical(r"C:\work2\a.txt").to_canonical_url();
        assert!(sibling.starts_with(&from), "matches as a prefix: {sibling}");
        assert!(!is_key_at_or_under(&sibling, &from));
        assert_eq!(
            rebase_identity_key(&sibling, &from, &physical(r"D:\x").to_canonical_url()),
            None
        );
    }

    // ---- Duplication destination from a search result (#2261) ----

    /// Local base point: the parent is cut out directly from the row's boundary path. It can be
    /// built even without `relative_dir`.
    #[test]
    fn search_hit_parent_uses_the_rows_own_path_on_a_local_base() {
        let base = physical(r"C:\base");
        let current = search_over(&base);
        let row = item("a.txt", r"C:\base\sub\a.txt");
        assert_eq!(
            search_hit_parent(&current, &row),
            Some(physical(r"C:\base\sub"))
        );
    }

    /// SFTP base point: it is a hierarchical path, so the parent is obtained from the row's
    /// boundary path.
    #[test]
    fn search_hit_parent_uses_the_rows_own_path_on_an_sftp_base() {
        let base = VirtualPath::Sftp {
            host: "example.com".into(),
            port: 22,
            user: "alice".into(),
            path: "/home/alice".into(),
        };
        let current = search_over(&base);
        let row = item("a.txt", "/home/alice/sub/a.txt");
        assert_eq!(
            search_hit_parent(&current, &row),
            Some(VirtualPath::Sftp {
                host: "example.com".into(),
                port: 22,
                user: "alice".into(),
                path: "/home/alice/sub".into(),
            })
        );
    }

    /// With a Google Drive base point, if the location is carried, that becomes the duplication
    /// destination.
    #[test]
    fn search_hit_parent_uses_the_carried_location_on_a_flat_id_base() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        let dir = base
            .google_drive_child("fld123", "報告")
            .expect("child of Google Drive");
        let row = located(item("a.txt", "gdrive://abc123"), Some(dir.clone()));
        assert_eq!(search_hit_parent(&current, &row), Some(dir));
    }

    /// With a Google Drive base point, if `relative_dir` is `None` (= directly under the base
    /// point), the duplication destination is the base point itself.
    #[test]
    fn search_hit_parent_falls_back_to_the_base_when_relative_dir_is_absent() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        let row = item("a.txt", "gdrive://abc123");
        assert_eq!(search_hit_parent(&current, &row), Some(base));
    }

    /// With a Google Drive base point, `None` if the location is carried but `location()` could not
    /// be built.
    #[test]
    fn search_hit_parent_is_none_when_the_carried_location_is_missing() {
        let base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let current = search_over(&base);
        let row = located(item("a.txt", "gdrive://abc123"), None);
        assert_eq!(search_hit_parent(&current, &row), None);
    }

    /// A search based at the Recycle Bin does not build a duplication destination.
    #[test]
    fn search_hit_parent_is_none_over_the_recycle_bin() {
        let base =
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string());
        let current = search_over(&base);
        let row = item("a.txt", r"C:\$Recycle.Bin\S-1-5-21\$Ra.txt");
        assert_eq!(search_hit_parent(&current, &row), None);
    }

    /// `None` for a current that is not a search result.
    #[test]
    fn search_hit_parent_is_none_outside_a_search_view() {
        let current = physical(r"C:\work");
        let row = item("a.txt", r"C:\work\a.txt");
        assert_eq!(search_hit_parent(&current, &row), None);
    }

    // ---- Location from the row's boundary path (#2434) ----

    #[test]
    fn row_location_keeps_sftp_scheme_host_and_port() {
        let current = VirtualPath::from_string("sftp://alice@host:22/home/alice");
        let loc = row_location_of(&current, Path::new("/home/alice/a.txt"));
        assert!(matches!(loc, VirtualPath::Sftp { .. }), "{loc:?}");
        assert_eq!(
            loc.to_canonical_url(),
            VirtualPath::from_string("sftp://alice@host:22/home/alice/a.txt").to_canonical_url()
        );
    }

    /// A row directly under the Seafile root has a display name (library name) different from the
    /// boundary path's segment (repo_id) (#2537). The identity key is built from the row's boundary
    /// path, so libraries with the same name are not folded into the same key.
    #[test]
    fn child_location_of_seafile_library_uses_the_row_path_not_the_name() {
        let root = VirtualPath::from_string("seafilehttp://tester@example.com@127.0.0.1:8000/");
        let a = child_location_of(
            &root,
            "probe-lib",
            Path::new("/92d6b725-ac7d-4183-ab14-715cd3f882cd"),
        )
        .expect("a Seafile row has a location");
        let b = child_location_of(
            &root,
            "probe-lib",
            Path::new("/f49b15df-fa2a-48fb-8a88-c16fc2134248"),
        )
        .expect("a Seafile row has a location");
        assert_eq!(
            a.to_canonical_url(),
            "seafilehttp://tester@example.com@127.0.0.1:8000/92d6b725-ac7d-4183-ab14-715cd3f882cd"
        );
        assert_ne!(a.to_canonical_url(), b.to_canonical_url());
    }

    /// The follow-up key of an item transferred to MEGA cannot be built (the destination's segment
    /// is a handle, and composing it from the name would send the tag to a nonexistent key, #2536).
    #[test]
    fn transferred_identity_key_into_mega_is_not_derived() {
        let dest = VirtualPath::from_string("mega://alice@example.com/AbCd1234");
        assert_eq!(
            transferred_identity_key(&dest, &[], Path::new("/AbCd1234/report.txt")),
            None
        );
        assert_eq!(
            transferred_identity_key(
                &dest,
                &["sub".to_string()],
                Path::new("/AbCd1234/sub/report.txt")
            ),
            None
        );
    }

    /// The actual destination of a native move (`/<chain>/<original handle>`) matches the key the
    /// list row derives (#2755).
    #[test]
    fn natively_moved_identity_key_into_mega_uses_the_landed_chain() {
        let dest = VirtualPath::from_string("mega://alice@example.com/DIRB0002");
        let expected = identity_key_of(&dest, "a.txt", Path::new("/DIRB0002/FILE0001"))
            .expect("the row's key can be derived");
        let key = natively_moved_identity_key(&dest, &[], Path::new("/DIRB0002/FILE0001"));
        assert_eq!(key.as_deref(), Some(expected.as_str()));
        assert_eq!(
            natively_moved_identity_key(
                &dest,
                &["sub".to_string()],
                Path::new("/DIRB0002/FILE0001")
            ),
            Some(expected)
        );
    }

    /// Not built if the last segment has the form of a name (a synthetic path of streaming)
    /// (#2755).
    #[test]
    fn natively_moved_identity_key_rejects_a_name_shaped_tail() {
        let dest = VirtualPath::from_string("mega://alice@example.com/DIRB0002");
        assert_eq!(
            natively_moved_identity_key(&dest, &[], Path::new("/DIRB0002/report.txt")),
            None
        );
    }

    /// Other than MEGA, it is the same as [`transferred_identity_key`] (#2755).
    #[test]
    fn natively_moved_identity_key_defers_to_the_transfer_rule_outside_mega() {
        let dest = physical(r"C:\dst");
        let boundary = Path::new(r"C:\dst\a.txt");
        assert!(transferred_identity_key(&dest, &[], boundary).is_some());
        assert_eq!(
            natively_moved_identity_key(&dest, &[], boundary),
            transferred_identity_key(&dest, &[], boundary)
        );
        let rel = ["sub".to_string()];
        let nested = Path::new(r"C:\dst\sub\a.txt");
        assert_eq!(
            natively_moved_identity_key(&dest, &rel, nested),
            transferred_identity_key(&dest, &rel, nested)
        );
    }

    /// In MEGA, the display name differs from the boundary path's segment (node handle) **at every
    /// level**. Joining by name would fold nodes of the same name into the same identity key, and
    /// also build a segment that is not a handle (#2536).
    #[test]
    fn child_location_of_mega_uses_the_row_path_not_the_name() {
        let root = VirtualPath::from_string("mega://alice@example.com/");
        let a = child_location_of(&root, "report.txt", Path::new("/AbCd1234"))
            .expect("a MEGA row has a location");
        let b = child_location_of(&root, "report.txt", Path::new("/EfGh5678"))
            .expect("a MEGA row has a location");
        assert_eq!(a.to_canonical_url(), "mega://alice@example.com/AbCd1234");
        assert_ne!(a.to_canonical_url(), b.to_canonical_url());

        // The same at deeper levels (Seafile was only directly under the root).
        let dir = VirtualPath::from_string("mega://alice@example.com/AbCd1234");
        let c = child_location_of(&dir, "report.txt", Path::new("/AbCd1234/IjKl9012"))
            .expect("a MEGA row has a location");
        assert_eq!(
            c.to_canonical_url(),
            "mega://alice@example.com/AbCd1234/IjKl9012"
        );
    }

    #[test]
    fn row_location_keeps_s3_endpoint_and_access_key() {
        let current = VirtualPath::from_string("s3://AKIA@s3.example.com:443/my-bucket/dir");
        let loc = row_location_of(&current, Path::new("/my-bucket/dir/a.txt"));
        assert!(matches!(loc, VirtualPath::S3 { .. }), "{loc:?}");
        assert_eq!(
            loc.to_canonical_url(),
            VirtualPath::from_string("s3://AKIA@s3.example.com:443/my-bucket/dir/a.txt")
                .to_canonical_url()
        );
    }

    #[test]
    fn row_location_in_an_archive_keeps_the_archive_path() {
        let current = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\a.zip"))),
            internal_path: PathBuf::from("sub"),
        };
        assert_eq!(
            row_location_of(&current, Path::new("sub/f.txt")),
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\a.zip"))),
                internal_path: PathBuf::from("sub/f.txt"),
            }
        );
    }

    #[test]
    fn row_location_in_a_search_is_rebuilt_from_the_base() {
        let base = VirtualPath::from_string("sftp://alice@host:22/home/alice");
        let current = search_over(&base);
        let loc = row_location_of(&current, Path::new("/home/alice/x/a.txt"));
        assert!(matches!(loc, VirtualPath::Sftp { .. }), "{loc:?}");
        assert_eq!(
            loc,
            base.sibling_from_fs_path(Path::new("/home/alice/x/a.txt"))
        );
    }

    /// For a place that falls to `from_string`, the value is identical to before (a watch against
    /// regression).
    #[test]
    fn row_location_is_unchanged_where_the_boundary_form_is_canonical() {
        let cases: &[(VirtualPath, &str)] = &[
            (VirtualPath::from_string(r"C:\a"), r"C:\a\b.txt"),
            (VirtualPath::from_string(r"C:\a"), r"\\?\C:\a\b.txt"),
            (
                VirtualPath::from_string("https://contoso-my.sharepoint.com/personal/u/Documents"),
                "https://contoso-my.sharepoint.com/personal/u/Documents/r.xlsx",
            ),
            (
                VirtualPath::from_string("gdrive://root:Google%20Drive/fld123:報告"),
                "gdrive://abc123",
            ),
            (
                VirtualPath::Shell(
                    crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
                ),
                r"C:\$Recycle.Bin\S-1-5-21\$Ra.txt",
            ),
            (physical("pinned://"), r"C:\work\a.txt"),
        ];
        for (current, path) in cases {
            assert_eq!(
                row_location_of(current, Path::new(path)),
                VirtualPath::from_string(path),
                "{current:?} / {path}"
            );
        }
    }
}
