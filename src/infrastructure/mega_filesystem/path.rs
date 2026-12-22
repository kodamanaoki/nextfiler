//! The correspondence between the paths at the FS boundary and the node tree (#2536).
//!
//! MEGA can have **nodes with the same name side by side** under the same parent, so a node cannot
//! be pointed at by name. The boundary path is expressed not by names but by a **chain of handles**:
//! `/` (the root of the Cloud Drive) and `/<h1>/<h2>/…` (the 8-character handle of each node, in
//! order from directly under the root). Because this is an FS in which the display name and the
//! segment of the path do not match, build the path from the boundary path of the row, without using
//! the routes that build a child's path from its name (`child_for_listing_item` and the like) (the
//! same trap as Seafile #2537).
//!
//! Only the last segment may also be a name or an old handle ([`resolve`]; because the job layer
//! keeps using, after the write, the path it built before the write). As an exception, in the
//! destination of a new file (in an FS with `requires_create_before_write() == false`, the job layer
//! composes it as `join_child(the parent's boundary path, name)`) only the last segment is **the
//! name about to be created**. [`resolve_for_write`] is what reads it.
//!
//! It holds only pure conversions that do not depend on HTTP. A Windows `\` separator is accepted
//! the same as `/`.

use std::path::{Path, PathBuf};

use super::tree::{MegaNode, MegaTree, display_name};
use crate::domain::error::{AppError, ErrorDetail};

type Result<T> = std::result::Result<T, AppError>;

/// The length of a node handle (8 base64url characters).
const HANDLE_LEN: usize = 8;

/// Whether it has the shape of a handle (8 base64url characters).
pub fn is_handle(text: &str) -> bool {
    text.len() == HANDLE_LEN
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The non-empty segments split by the separators (`/`, `\`).
fn segments(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .replace('\\', "/")
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// A boundary path of the wrong shape. Nothing here is for the user to act on, so the token only
/// serves a bug report.
fn invalid_path(path: &Path, why: &str) -> AppError {
    AppError::InvalidPath(ErrorDetail::with_diagnostic(
        "error-detail-location-mismatch",
        format!("{}: {why}", path.to_string_lossy()),
    ))
}

/// Turns a boundary path into a chain of handles. `/` is the empty chain. If a segment does not have
/// the shape of a handle it is `InvalidPath` (including `.` / `..` / a name itself).
pub fn parse_boundary(path: &Path) -> Result<Vec<String>> {
    let chain = segments(path);
    match chain.iter().find(|s| !is_handle(s)) {
        Some(bad) => Err(invalid_path(
            path,
            &format!("`{bad}` is not a MEGA node handle"),
        )),
        None => Ok(chain),
    }
}

/// Builds a boundary path from a chain of handles. The empty chain is `/`.
pub fn boundary_from_chain(chain: &[String]) -> PathBuf {
    PathBuf::from(format!("/{}", chain.join("/")))
}

/// Appends the child's handle under the parent's boundary path.
pub fn child_boundary(parent: &Path, handle: &str) -> PathBuf {
    let parent = parent.to_string_lossy().replace('\\', "/");
    let parent = parent.trim_end_matches('/');
    PathBuf::from(format!("{parent}/{handle}"))
}

/// Follows the chain in order from the root. At each step it verifies the parent-child relationship
/// and gives `PathNotFound` if it is off.
fn walk<'a>(tree: &'a MegaTree, chain: &[String], path: &Path) -> Result<&'a MegaNode> {
    let not_found = || AppError::PathNotFound(path.to_string_lossy().into_owned());
    let root = tree
        .root_handle()
        .and_then(|h| tree.get(h))
        .ok_or_else(not_found)?;
    let mut current = root;
    for handle in chain {
        let next = tree.get(handle).ok_or_else(not_found)?;
        if next.parent.as_deref() != Some(current.handle.as_str()) {
            return Err(not_found());
        }
        current = next;
    }
    Ok(current)
}

/// Looks for the last segment among the parent's children in this order: (1) the node that has that
/// handle; (2) if it has the shape of a handle, the successor that replaced it by an overwrite (one
/// that is a child of the same parent); (3) an exact match of the name (case-sensitive; if several
/// have the same name, the first = the same rule as `resolve_existing`).
fn find_last<'a>(tree: &'a MegaTree, parent: &MegaNode, last: &str) -> Option<&'a MegaNode> {
    find_last_by_handle(tree, parent, last).or_else(|| {
        tree.children_named(&parent.handle, last, |a, b| a == b)
            .into_iter()
            .next()
    })
}

/// (1) and (2) of [`find_last`]: `last` is read only as a handle, not as a name.
fn find_last_by_handle<'a>(
    tree: &'a MegaTree,
    parent: &MegaNode,
    last: &str,
) -> Option<&'a MegaNode> {
    let in_parent = |node: &&MegaNode| node.parent.as_deref() == Some(parent.handle.as_str());
    if !is_handle(last) {
        return None;
    }
    tree.get(last).filter(in_parent).or_else(|| {
        tree.successor_of(last)
            .and_then(|new| tree.get(new))
            .filter(in_parent)
    })
}

/// Whether the item that the chain of handles `path` points at is there. Unlike [`resolve`], a last
/// segment in the shape of a handle is never read as a name: when the item is gone, a sibling whose
/// name is spelled like its handle is not it. An old handle still counts as its successor. A last
/// segment that cannot be a handle can only be a name, and is looked up as [`resolve`] does.
pub fn is_there(tree: &MegaTree, path: &Path) -> bool {
    match parse_boundary(path) {
        Ok(mut chain) => match chain.pop() {
            Some(last) => walk(tree, &chain, path)
                .is_ok_and(|parent| find_last_by_handle(tree, parent, &last).is_some()),
            None => tree.root_handle().is_some(),
        },
        Err(_) => resolve(tree, path).is_ok(),
    }
}

/// Looks up the node of a boundary path. The empty chain is the root node.
///
/// Everything before the last segment is verified strictly as a chain of handles. The **last
/// segment** may be a handle, an old handle (read as its successor) or a name (in the order of
/// [`find_last`]). This is because the job layer composes the write destination as
/// `the parent's chain/name`, records it with the handle from before the overwrite, and looks it up
/// later (PR#2754 review P2). A string of an unknown handle shape is looked up as a name (a
/// 8-character name such as `IMG_0001` really exists).
pub fn resolve<'a>(tree: &'a MegaTree, path: &Path) -> Result<&'a MegaNode> {
    let mut chain = segments(path);
    let Some(last) = chain.pop() else {
        return walk(tree, &[], path);
    };
    if let Some(bad) = chain.iter().find(|s| !is_handle(s)) {
        return Err(invalid_path(
            path,
            &format!("`{bad}` is not a MEGA node handle"),
        ));
    }
    if last == "." || last == ".." {
        return Err(AppError::InvalidPath(ErrorDetail::key_with(
            "error-detail-name-dots",
            vec![("name", last.clone())],
        )));
    }
    let parent = walk(tree, &chain, path)?;
    find_last(tree, parent, &last)
        .ok_or_else(|| AppError::PathNotFound(path.to_string_lossy().into_owned()))
}

/// The result of resolving a write destination.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteTarget<'a> {
    /// A node that already exists (an overwrite, a write to an existing one).
    Existing(&'a MegaNode),
    /// An item about to be created. `name` is the string of the last segment as it is.
    New { parent: &'a MegaNode, name: String },
}

/// Resolves the boundary path of a write destination. Everything before the last segment is
/// verified strictly as a chain of handles, the same as [`resolve`] (a mismatch is `PathNotFound`,
/// and if the parent is not a folder / root kind it is `InvalidPath`).
///
/// The last segment resolves to an existing node in the same order as [`resolve`] (handle →
/// successor → exact match of the name), and if found it is [`WriteTarget::Existing`] (a name match
/// is also existing = an **overwrite**. The same meaning as "`open_write` to an existing path is an
/// overwrite" in a path-based FS. When a remote edit writes back to the same path repeatedly, even
/// if the old handle disappears with the first overwrite, the successor reaches the same actual
/// item). Only when none exists is the string a [`WriteTarget::New`] as a name. **An unknown string
/// that has the shape of a handle is treated as a name**, so a vanished handle that is not in the
/// successor table can be newly created as a name. An empty name, `.` or `..` is `InvalidPath`. A
/// bare `/` is `Existing` of the root node.
pub fn resolve_for_write<'a>(tree: &'a MegaTree, path: &Path) -> Result<WriteTarget<'a>> {
    let mut chain = segments(path);
    let Some(last) = chain.pop() else {
        return Ok(WriteTarget::Existing(walk(tree, &[], path)?));
    };
    if let Some(bad) = chain.iter().find(|s| !is_handle(s)) {
        return Err(invalid_path(
            path,
            &format!("`{bad}` is not a MEGA node handle"),
        ));
    }
    let parent = walk(tree, &chain, path)?;
    if !parent.kind.is_container() {
        return Err(AppError::InvalidPath(ErrorDetail::key_with(
            "error-detail-path-not-folder",
            vec![("path", display_name(parent))],
        )));
    }
    if last == "." || last == ".." {
        return Err(AppError::InvalidPath(ErrorDetail::key_with(
            "error-detail-name-dots",
            vec![("name", last.clone())],
        )));
    }
    if let Some(existing) = find_last(tree, parent, &last) {
        return Ok(WriteTarget::Existing(existing));
    }
    Ok(WriteTarget::New { parent, name: last })
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;
