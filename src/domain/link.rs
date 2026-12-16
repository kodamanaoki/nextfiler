//! Foundation types of the link-creation commands (symbolic link / hard link / junction) (#1342).
//!
//! The user chooses between the two options of [`LinkMode`] (a symbolic link needs a privilege /
//! whether it is a hard link or a junction is decided automatically by whether the target is a
//! folder). What the file system layer actually receives is the three kinds of [`LinkKind`], and
//! [`LinkMode::kind_for`] lowers to them from the kind of the target.

use std::path::{Path, PathBuf};

use crate::domain::file_system::{FileItem, FileType};

/// A record of the identity of a link that was created (#2369). It is taken from `get_item`
/// right after creation, and later used to check whether what sits under the same name is the link
/// we created.
///
/// The timestamp used for matching is the creation time (or the modification time if there is
/// none). The local `get_item` returns the link's own attributes and timestamps with
/// `FindFirstFileW` (it does not follow the link). A hard link shares its timestamps with the
/// underlying file, but an item that another process newly created has a different creation time.
///
/// Trade-off: a hard link shares the creation time of the underlying file, so if the creation time
/// of the file is rewritten after the link was made (a bulk timestamp change, a tool that preserves
/// timestamps), even the same link no longer matches. Undo judges it as "swapped" and falls on the
/// side of not deleting (safer than deleting someone else's item). Adding the file ID to the
/// record would tell them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkIdentity {
    file_type: FileType,
    is_reparse_point: bool,
    stamp: std::time::SystemTime,
}

impl LinkIdentity {
    /// Takes the record from an item. An item without a timestamp (the creation time, or the
    /// modification time if there is none) is no basis for identity, so `None`.
    pub fn of(item: &FileItem) -> Option<Self> {
        Some(Self {
            file_type: item.file_type,
            is_reparse_point: item.is_reparse_point(),
            stamp: item.created.or(item.last_modified)?,
        })
    }

    /// Whether the current item is the same item as this record.
    pub fn matches(&self, item: &FileItem) -> bool {
        Self::of(item) == Some(*self)
    }
}

/// The way of creating that the user chooses (#1342).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkMode {
    /// A symbolic link. If `relative` is true, it tries to store the target in relative form
    /// (see [`relative_link_target`]; if it cannot be converted, it stays absolute).
    Symbolic { relative: bool },
    /// A hard link (file) or a junction (folder). Neither needs a privilege.
    HardOrJunction,
}

/// The actual kind requested of the file system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Symbolic { relative: bool },
    Hard,
    Junction,
}

impl LinkMode {
    /// Lowers to a kind by whether the target is a folder. `Symbolic` stays as is, and
    /// `HardOrJunction` becomes `Junction` if `is_dir`, otherwise `Hard`.
    pub fn kind_for(self, is_dir: bool) -> LinkKind {
        match self {
            LinkMode::Symbolic { relative } => LinkKind::Symbolic { relative },
            LinkMode::HardOrJunction => {
                if is_dir {
                    LinkKind::Junction
                } else {
                    LinkKind::Hard
                }
            }
        }
    }
}

/// What an existing item says about its links and its named streams, for the Details tab (#3373,
/// #3374).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkInfo {
    /// Where the item points, if it is a symbolic link or a junction.
    pub pointer: Option<LinkPointer>,
    /// The names of the file, if it has two or more.
    pub hard_links: Option<HardLinks>,
    /// The named streams of the item itself, if it has any (of a link, not those of its target).
    pub streams: Option<NamedStreams>,
}

/// The kind of an existing link that points somewhere (a hard link points nowhere; it is a name).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerKind {
    Symbolic,
    Junction,
}

/// The target of a symbolic link or a junction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkPointer {
    pub kind: PointerKind,
    /// The target **as it is stored** (a relative symbolic link stays relative).
    pub target: PathBuf,
    /// `None` until the target has been checked. The check can take tens of seconds on a server
    /// that does not answer, so the rest is reported before it.
    pub state: Option<LinkTargetState>,
}

/// Whether the target of a link is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkTargetState {
    Exists,
    Missing,
    /// It could not be told (a server that does not answer, no permission, ...).
    Unchecked,
}

/// The names of one file on its volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardLinks {
    /// The number of names, including the one the item was reached by.
    pub count: u32,
    /// The other names as full paths, at most [`HardLinks::MAX_OTHER_NAMES`]. `None` if the file
    /// system tells the count but not the names (SMB).
    pub other_names: Option<Vec<PathBuf>>,
}

impl HardLinks {
    pub const MAX_OTHER_NAMES: usize = 50;

    /// How many other names exist beyond [`Self::other_names`]. 0 if the names are not known.
    pub fn unlisted(&self) -> usize {
        self.other_names.as_ref().map_or(0, |names| {
            (self.count as usize).saturating_sub(1 + names.len())
        })
    }
}

/// The named data streams of a file or a folder (#3374). The unnamed main stream is not one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedStreams {
    /// The number of named streams.
    pub count: usize,
    /// The first of them, at most [`NamedStreams::MAX_LISTED`].
    pub listed: Vec<NamedStream>,
}

/// One named data stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedStream {
    pub name: String,
    pub size: u64,
}

impl NamedStreams {
    pub const MAX_LISTED: usize = 50;

    /// How many streams exist beyond [`Self::listed`].
    pub fn unlisted(&self) -> usize {
        self.count.saturating_sub(self.listed.len())
    }
}

/// Reads [`LinkInfo`] (#3373). Both methods do I/O and must not be called on the UI thread.
pub trait LinkInfoReader: Send + Sync {
    /// Reads the item itself without following it, so it does not wait for the target. The state
    /// of the target is left `None`. `None` if the item has nothing to tell.
    fn read(&self, path: &Path) -> Option<LinkInfo>;
    /// Follows the link at `path`. It can block for tens of seconds.
    fn target_state(&self, path: &Path) -> LinkTargetState;
}

/// The relative form from `link_dir` (the folder where the link is placed) to `target`. `Some`
/// only when both are absolute paths with the same prefix (drive letters compare ignoring case; for
/// UNC, up to server/share must match). Otherwise `None` (the caller falls back to absolute).
///
/// Lines up `..` up to the common ancestor and then appends the rest of `target`. Directly under
/// `link_dir` there are 0 `..`. The implementation relies only on comparing `Path::components()`
/// and does not touch the disk.
pub fn relative_link_target(link_dir: &Path, target: &Path) -> Option<PathBuf> {
    use std::path::Component;

    let link_components: Vec<Component> = link_dir.components().collect();
    let target_components: Vec<Component> = target.components().collect();

    // Whether the prefix (drive letter / server\share of UNC) matches.
    fn same_prefix(a: Component, b: Component) -> bool {
        match (a, b) {
            (Component::Prefix(pa), Component::Prefix(pb)) => {
                prefix_key(pa.kind()) == prefix_key(pb.kind())
            }
            _ => false,
        }
    }

    fn prefix_key(kind: std::path::Prefix<'_>) -> Option<String> {
        use std::path::Prefix;
        match kind {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                Some(format!("disk:{}", (letter as char).to_ascii_lowercase()))
            }
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some(format!(
                "unc:{}:{}",
                server.to_string_lossy().to_lowercase(),
                share.to_string_lossy().to_lowercase()
            )),
            _ => None,
        }
    }

    let (Some(link_first), Some(target_first)) =
        (link_components.first(), target_components.first())
    else {
        return None;
    };
    if !same_prefix(*link_first, *target_first) {
        return None;
    }

    // Count how many components match up to the common ancestor (the prefix could be compared
    // normally too: but even with the same key, `Component` equality fails if the case of the
    // spelling differs, so the first component is treated as already decided by `same_prefix`
    // instead of here, and only the second and later elements are compared normally).
    let mut common = 1usize; // The prefix is already confirmed to match.
    // Normally RootDir follows in both (absolute paths are assumed).
    while common < link_components.len()
        && common < target_components.len()
        && link_components[common] == target_components[common]
    {
        common += 1;
    }

    let up_steps = link_components.len().saturating_sub(common);
    let mut result = PathBuf::new();
    for _ in 0..up_steps {
        result.push("..");
    }
    for component in &target_components[common..] {
        result.push(component.as_os_str());
    }

    if result.as_os_str().is_empty() {
        return None;
    }

    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_link_target_walks_up_to_the_common_ancestor() {
        let got = relative_link_target(Path::new(r"C:\a\b"), Path::new(r"C:\a\c\x.txt"));
        assert_eq!(got, Some(Path::new("..").join("c").join("x.txt")));
    }

    #[test]
    fn relative_link_target_inside_the_link_dir_has_no_parent_steps() {
        let got = relative_link_target(Path::new(r"C:\a"), Path::new(r"C:\a\x.txt"));
        assert_eq!(got, Some(PathBuf::from("x.txt")));
    }

    #[test]
    fn relative_link_target_ignores_drive_letter_case() {
        let got = relative_link_target(Path::new(r"c:\a"), Path::new(r"C:\b"));
        assert_eq!(got, Some(Path::new("..").join("b")));
    }

    #[test]
    fn relative_link_target_is_none_across_prefixes() {
        assert_eq!(
            relative_link_target(Path::new(r"C:\a"), Path::new(r"D:\b")),
            None
        );
        assert_eq!(
            relative_link_target(Path::new(r"C:\a"), Path::new(r"\\srv\share\b")),
            None
        );
    }

    #[test]
    fn kind_for_picks_junction_for_directories_and_hard_link_for_files() {
        assert_eq!(LinkMode::HardOrJunction.kind_for(true), LinkKind::Junction);
        assert_eq!(LinkMode::HardOrJunction.kind_for(false), LinkKind::Hard);
    }

    #[test]
    fn kind_for_keeps_symbolic_and_its_relative_flag() {
        assert_eq!(
            LinkMode::Symbolic { relative: true }.kind_for(true),
            LinkKind::Symbolic { relative: true }
        );
        assert_eq!(
            LinkMode::Symbolic { relative: false }.kind_for(false),
            LinkKind::Symbolic { relative: false }
        );
    }
}
