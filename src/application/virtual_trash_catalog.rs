//! The list of set-aside units of the virtual trash (#1434) (#2714).
//!
//! Reads the set-aside folders (`<root>\<YYYYMMDD-HHMMSS-xxxxxxxx>\…`) and builds the material for
//! the rows the restore screen shows. It only reads and changes nothing. It counts **only names of
//! the set-aside unit's shape** -- things the user placed in a set-aside folder are not shown (and
//! are not made a target of cleanup either).

use crate::domain::file_system::{FileSystem, FileType, VecSink};
use crate::domain::virtual_path::VirtualPath;
use crate::domain::virtual_trash::{MANIFEST_FILE, Manifest, parse_entry_time, restore_target};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// One set-aside unit.
#[derive(Debug, Clone)]
pub struct TrashEntry {
    /// `<root>\<entry name>`.
    pub dir: PathBuf,
    /// The deletion time (read from the entry name).
    pub deleted_at: Option<SystemTime>,
    /// Only the items whose entity remains at the set-aside destination (in manifest order).
    pub items: Vec<TrashItem>,
    /// The manifest is missing / unreadable.
    pub unreadable: bool,
}

/// One set-aside item.
#[derive(Debug, Clone)]
pub struct TrashItem {
    /// `dir\<group>\<name>`.
    pub trash_path: PathBuf,
    pub name: String,
    /// The `original` of the manifest (for display).
    pub original: String,
    /// The destination to restore to. `None` = cannot be restored.
    pub target: Option<VirtualPath>,
    /// Whether it is a folder whose source deletion stopped partway.
    pub partial: bool,
}

/// Returns the set-aside units directly under `root` in newest-first order (descending by name).
///
/// Empty when root does not exist or enumeration failed. A unit whose manifest could be read is
/// returned even with 0 items (so that it can be a target of "Empty all").
pub fn list_entries(local_fs: &dyn FileSystem, root: &Path) -> Vec<TrashEntry> {
    let mut sink = VecSink::default();
    if local_fs.list_directory(root, &mut sink, None).is_err() {
        return Vec::new();
    }
    let mut dirs: Vec<(String, PathBuf)> = sink
        .items
        .into_iter()
        .filter(|i| i.file_type == FileType::Directory)
        .filter(|i| parse_entry_time(&i.name).is_some())
        .map(|i| (i.name, i.path))
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    dirs.into_iter()
        .map(|(name, dir)| read_entry(local_fs, name, dir))
        .collect()
}

fn read_entry(local_fs: &dyn FileSystem, name: String, dir: PathBuf) -> TrashEntry {
    let deleted_at = parse_entry_time(&name);
    let manifest = read_manifest(local_fs, &dir);
    // The manifest is a TOML placed in a folder visible to the user, so do not trust `name` to
    // build a path. A name that is not a single real name (`..\..\X`, `C:\X`, `\\srv\x`) points
    // outside the set-aside unit with `join`, and "Restore" would carry it, treat it as the
    // set-aside side, and permanently delete it, and "Delete" would delete the outside. If there is
    // even one, the whole manifest is not trusted and the unit is treated as unreadable (the unit's
    // folder is the real thing the listing found, so it can be made a target of "Delete").
    let Some(manifest) = manifest.filter(|m| {
        m.items
            .iter()
            .all(|i| crate::domain::fs_boundary_path::is_plain_child_name(&i.name))
    }) else {
        return TrashEntry {
            dir,
            deleted_at,
            items: Vec::new(),
            unreadable: true,
        };
    };
    let items = manifest
        .items
        .iter()
        .filter_map(|m| {
            let trash_path = dir.join(m.group.to_string()).join(&m.name);
            local_fs.get_item(&trash_path).ok()?;
            Some(TrashItem {
                trash_path,
                name: m.name.clone(),
                original: m.original.clone(),
                target: restore_target(m),
                partial: m.partial,
            })
        })
        .collect();
    TrashEntry {
        dir,
        deleted_at,
        items,
        unreadable: false,
    }
}

fn read_manifest(local_fs: &dyn FileSystem, dir: &Path) -> Option<Manifest> {
    let mut reader = local_fs.open_read(&dir.join(MANIFEST_FILE)).ok()?;
    let mut text = String::new();
    std::io::Read::read_to_string(&mut reader, &mut text).ok()?;
    Manifest::from_toml(&text).ok()
}
