//! Pure logic of the continuous path sync mode (#1432).
//!
//! When turned on, it records the paths of both panes (the reference points); when one side moves,
//! it decides where the opposite side goes.
//! - Absolute mode: if the reference points are the same place, the moving side's new place becomes
//!   the opposite side's destination as it is.
//! - Relative mode: otherwise, the relative move from the moving side's reference point (the number
//!   of levels up and the names down) is applied to the opposite side's reference point.
//!
//! It does not touch UI, jobs or I/O. The trigger decision ([`decide_follow`]) also only receives
//! its input as arguments.

use crate::application::navigator::NavKind;
use crate::domain::virtual_path::VirtualPath;
use crate::domain::virtual_path::same_location;

/// The places of both panes at the moment the sync mode was turned on. Pane numbers are 0 = left, 1
/// = right.
#[derive(Clone, Debug)]
pub struct NavSyncBase {
    pub left: VirtualPath,
    pub right: VirtualPath,
    /// Whether "did not follow" (a corresponding place cannot be decided, or the opposite side is
    /// locked) has already been announced. So that toasts do not pile up on every move while
    /// walking around in that state, it is made once only, until following becomes possible.
    pub blocked_notified: bool,
}

impl NavSyncBase {
    pub fn new(left: VirtualPath, right: VirtualPath) -> Self {
        Self {
            left,
            right,
            blocked_notified: false,
        }
    }

    /// Whether the two reference points are the same place (i.e. absolute mode).
    pub fn is_absolute(&self) -> bool {
        same_path(&self.left, &self.right)
    }
}

/// The destination of the opposite pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowTarget {
    /// Navigate to this place.
    Navigate(VirtualPath),
    /// The opposite side is already there (no navigation needed).
    AlreadyThere,
    /// A destination cannot be decided (do not follow).
    Unreachable,
}

/// Whether two places are the same (for local paths, case is folded).
fn same_path(a: &VirtualPath, b: &VirtualPath) -> bool {
    same_location(&a.to_canonical_url(), &b.to_canonical_url())
}

/// Whether the place cannot be a target of the relative calculation. ID-based (parent and child
/// cannot be built from names), Shell, synthetic view, archive.
///
/// For an archive, `join`ing a name onto the outer path does not yield an archive (adding
/// `data.zip` and `images` to `D:\b` gives `Physical("D:\b\data.zip\images")`, which enumerates the
/// archive file as a folder and fails). Entering an archive and walking inside one are mirrored
/// only in absolute sync (where the reference points are the same place).
fn not_relative_capable(path: &VirtualPath) -> bool {
    path.is_id_based()
        || matches!(path, VirtualPath::Shell(_) | VirtualPath::Archive { .. })
        || path.is_synthetic_view()
}

/// Lists the ancestors from `path` itself upward. Stops at a root such as a drive
/// (`is_root_location`), and does not go up to the pseudo roots beyond it (`drives://` etc.). This
/// prevents different drives from being connected through a pseudo root.
fn ancestor_chain(path: &VirtualPath) -> Vec<VirtualPath> {
    let mut chain = vec![path.clone()];
    let mut current = path.clone();
    while !current.is_root_location() {
        match current.parent() {
            Some(parent) => {
                chain.push(parent.clone());
                current = parent;
            }
            None => break,
        }
    }
    chain
}

/// The destination in relative mode. Maps the move `src0` → `new_path` onto `dest0`.
fn relative_target(
    src0: &VirtualPath,
    dest0: &VirtualPath,
    new_path: &VirtualPath,
) -> Option<VirtualPath> {
    if not_relative_capable(src0) || not_relative_capable(dest0) || not_relative_capable(new_path) {
        return None;
    }
    let src_chain = ancestor_chain(src0);
    let new_chain = ancestor_chain(new_path);
    // The common ancestor closest to S0 (k = number of levels from S0, j = number of levels from
    // P).
    let (k, j) = src_chain.iter().enumerate().find_map(|(k, s)| {
        new_chain
            .iter()
            .position(|n| same_path(s, n))
            .map(|j| (k, j))
    })?;

    let mut dest = dest0.clone();
    for _ in 0..k {
        if dest.is_root_location() {
            return None;
        }
        dest = dest.parent()?;
    }
    // The names going down from C to P (the side closer to P is first, so reversed).
    for node in new_chain[..j].iter().rev() {
        dest = dest.join(&node.file_name()?)?;
    }
    Some(dest)
}

/// The destination of the opposite side when `moved_pane` (0 = left, 1 = right) has moved to
/// `new_path`. `dest_current` is the current location of the opposite side (if it is already there,
/// [`FollowTarget::AlreadyThere`]).
pub fn follow_target(
    base: &NavSyncBase,
    moved_pane: usize,
    new_path: &VirtualPath,
    dest_current: &VirtualPath,
) -> FollowTarget {
    let (src0, dest0) = if moved_pane == 0 {
        (&base.left, &base.right)
    } else {
        (&base.right, &base.left)
    };
    let target = if base.is_absolute() {
        new_path.clone()
    } else {
        match relative_target(src0, dest0, new_path) {
            Some(t) => t,
            None => return FollowTarget::Unreachable,
        }
    };
    if same_path(&target, dest_current) {
        FollowTarget::AlreadyThere
    } else {
        FollowTarget::Navigate(target)
    }
}

/// Whether a completed navigation triggers following. Only a user-initiated transition (Push / Back
/// / Forward / Jump) of the active tab that is not the follow job itself is covered. It is not
/// triggered by a re-enumeration (Replace) or the first enumeration of a new tab (Settle).
pub fn decide_follow(is_active_tab: bool, kind: NavKind, is_follow_job: bool) -> bool {
    is_active_tab
        && !is_follow_job
        && matches!(
            kind,
            NavKind::Push | NavKind::Back | NavKind::Forward | NavKind::Jump(_)
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn p(s: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(s))
    }

    fn base(l: &str, r: &str) -> NavSyncBase {
        NavSyncBase::new(p(l), p(r))
    }

    fn nav(t: FollowTarget) -> VirtualPath {
        match t {
            FollowTarget::Navigate(v) => v,
            other => panic!("should be Navigate: {other:?}"),
        }
    }

    #[test]
    fn absolute_base_follows_path_verbatim_including_virtual() {
        let b = base("C:\\a", "c:\\A");
        assert!(b.is_absolute());
        let archive = VirtualPath::Archive {
            archive_path: Box::new(p("C:\\data.zip")),
            internal_path: PathBuf::from("images"),
        };
        assert_eq!(
            follow_target(&b, 0, &archive, &p("C:\\a")),
            FollowTarget::Navigate(archive.clone())
        );
        let search = VirtualPath::Search {
            base: Box::new(p("C:\\a")),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("foo")),
        };
        assert_eq!(
            follow_target(&b, 1, &search, &p("C:\\a")),
            FollowTarget::Navigate(search.clone())
        );
    }

    #[test]
    fn relative_descend_replays_names() {
        let b = base("C:\\a", "D:\\b");
        assert!(!b.is_absolute());
        let t = follow_target(&b, 0, &p("C:\\a\\x\\y"), &p("D:\\b"));
        assert_eq!(nav(t), p("D:\\b\\x\\y"));
    }

    #[test]
    fn relative_ascend_above_base() {
        let b = base("C:\\p\\src", "D:\\bak\\p\\src");
        let t = follow_target(&b, 0, &p("C:\\p"), &p("D:\\bak\\p\\src"));
        assert_eq!(nav(t), p("D:\\bak\\p"));
    }

    #[test]
    fn relative_sibling_jump() {
        let b = base("C:\\a\\x", "D:\\b\\x");
        let t = follow_target(&b, 0, &p("C:\\a\\z"), &p("D:\\b\\x"));
        assert_eq!(nav(t), p("D:\\b\\z"));
    }

    #[test]
    fn relative_case_insensitive_common_ancestor() {
        let b = base("C:\\Work\\a", "D:\\w\\a");
        let t = follow_target(&b, 0, &p("c:\\work\\b"), &p("D:\\w\\a"));
        assert_eq!(nav(t), p("D:\\w\\b"));
    }

    #[test]
    fn relative_unreachable_cases() {
        let b = base("C:\\a", "D:\\b");
        // Different drives have no common ancestor.
        assert_eq!(
            follow_target(&b, 0, &p("E:\\q"), &p("D:\\b")),
            FollowTarget::Unreachable
        );
        // D0 is shallow and cannot go up as many levels as from S0 to C.
        let b = base("C:\\a\\b\\c", "D:\\x");
        assert_eq!(
            follow_target(&b, 0, &p("C:\\"), &p("D:\\x")),
            FollowTarget::Unreachable
        );
        // Synthetic views, Shell and ID-based kinds cannot be used in relative mode.
        let b = base("C:\\a", "D:\\b");
        let search = VirtualPath::Search {
            base: Box::new(p("C:\\a")),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("foo")),
        };
        assert_eq!(
            follow_target(&b, 0, &search, &p("D:\\b")),
            FollowTarget::Unreachable
        );
        let gd = VirtualPath::GoogleDrive {
            segments: vec![("id1".to_string(), "name".to_string())],
        };
        assert_eq!(
            follow_target(&b, 0, &gd, &p("D:\\b")),
            FollowTarget::Unreachable
        );
        let shell = VirtualPath::Shell("shell:Desktop".into());
        assert_eq!(
            follow_target(&b, 0, &shell, &p("D:\\b")),
            FollowTarget::Unreachable
        );
        let b = NavSyncBase::new(gd.clone(), p("D:\\b"));
        assert_eq!(
            follow_target(&b, 0, &p("C:\\a"), &p("D:\\b")),
            FollowTarget::Unreachable
        );
        // A move into an archive is not mirrored in relative mode. Adding the name makes a physical
        // path `D:\b\data.zip\images`, which enumerates the archive file as a folder and fails.
        let b = base("C:\\a", "D:\\b");
        let archive = VirtualPath::Archive {
            archive_path: Box::new(p("C:\\a\\data.zip")),
            internal_path: PathBuf::from("images"),
        };
        assert_eq!(
            follow_target(&b, 0, &archive, &p("D:\\b")),
            FollowTarget::Unreachable
        );
    }

    #[test]
    fn bidirectional_mapping_from_right() {
        let b = base("C:\\a", "D:\\b");
        let t = follow_target(&b, 1, &p("D:\\b\\x\\y"), &p("C:\\a"));
        assert_eq!(nav(t), p("C:\\a\\x\\y"));
        let t = follow_target(&b, 1, &p("D:\\"), &p("C:\\a"));
        assert_eq!(nav(t), p("C:\\"));
    }

    #[test]
    fn decide_follow_ignores_follow_job_and_non_active_and_replace_settle() {
        for kind in [
            NavKind::Push,
            NavKind::Back,
            NavKind::Forward,
            NavKind::Jump(2),
        ] {
            assert!(decide_follow(true, kind, false), "{kind:?}");
            assert!(!decide_follow(true, kind, true), "{kind:?}");
            assert!(!decide_follow(false, kind, false), "{kind:?}");
        }
        for kind in [NavKind::Replace, NavKind::Settle] {
            assert!(!decide_follow(true, kind, false), "{kind:?}");
        }
    }

    #[test]
    fn already_there_is_noop() {
        let b = base("C:\\a", "D:\\b");
        assert_eq!(
            follow_target(&b, 0, &p("C:\\a\\x"), &p("d:\\B\\X")),
            FollowTarget::AlreadyThere
        );
        let abs = base("C:\\a", "C:\\a");
        assert_eq!(
            follow_target(&abs, 0, &p("C:\\q"), &p("c:\\Q")),
            FollowTarget::AlreadyThere
        );
    }
}
