//! Verification of `TreeExpansionJob` (asynchronous enumeration of one level of child folders).
//!
//! This job is shared by tree expansion and the breadcrumb chevron flyout (#825), and **only the
//! target** is distinguished by [`ExpansionTarget`]. Two points are pinned down here:
//!
//! 1. The target is carried as is to the completion notification (if mixed up, the breadcrumb's
//!    result would fall into the tree's `in_flight_expansions` matching and silently vanish / the
//!    tree's result would conversely open the flyout).
//! 2. The contents of the standard directory expansion (folders only, hidden ones per the setting,
//!    in name order).

use crate::application::job_manager::{
    ExpansionTarget, JobManager, TreeExpansionCompletion, TreeExpansionJob, TreeExpansionNotifier,
};
use crate::application::visibility_filter::VisibilityFilter;
use crate::domain::file_system::{FileItem, FileType};
use crate::tests::mocks::MockFileSystem;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

/// A `TreeExpansionNotifier` that receives the completion notification.
struct CapturingNotifier(Mutex<mpsc::Sender<(ExpansionTarget, Vec<String>)>>);

impl TreeExpansionNotifier for CapturingNotifier {
    fn notify_tree_expansion_complete(&self, completion: TreeExpansionCompletion) {
        let names = completion
            .result
            .map(|items| items.into_iter().map(|i| i.name).collect())
            .unwrap_or_default();
        let _ = self.0.lock().unwrap().send((completion.target, names));
    }
}

const HIDDEN: u32 = 0x0000_0002;

fn item(name: &str, file_type: FileType, attributes: u32) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(format!("C:\\parent\\{name}")),
        file_type,
        0,
        None,
        attributes,
    )
}

/// An FS holding fixed children under `C:\parent` (2 folders, 1 file, 1 hidden folder).
fn parent_fs() -> Arc<MockFileSystem> {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\parent"]));
    fs.set_directory_listing(
        PathBuf::from("C:\\parent"),
        vec![
            item("zebra", FileType::Directory, 0),
            item("readme.txt", FileType::File, 0),
            item("apple", FileType::Directory, 0),
            item(".hidden", FileType::Directory, HIDDEN),
        ],
    );
    fs
}

/// Runs the standard directory expansion and returns `(target, list of child names)`.
fn run_directory_expansion(
    target: ExpansionTarget,
    visibility: VisibilityFilter,
) -> (ExpansionTarget, Vec<String>) {
    let (tx, rx) = mpsc::channel();
    let jm = JobManager::new(Arc::new(
        crate::tests::mocks::CapturingFileOperationNotifier::new(),
    ));
    jm.submit(Box::new(TreeExpansionJob::new_for_directory(
        parent_fs(),
        PathBuf::from("C:\\parent"),
        target,
        Arc::new(CapturingNotifier(Mutex::new(tx))),
        visibility,
    )));
    rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("expansion completion should be notified")
}

#[test]
fn the_target_survives_the_round_trip_to_the_completion() {
    // Mixing up the target shows up as "the result silently vanishes", so the round trip is pinned
    // down for both targets.
    for target in [
        ExpansionTarget::TreeNode(4242),
        ExpansionTarget::BreadcrumbFlyout,
    ] {
        let (reported, _) = run_directory_expansion(target, VisibilityFilter::default());
        assert_eq!(reported, target);
    }
}

#[test]
fn a_tree_node_and_a_flyout_are_not_interchangeable() {
    // They are distinguished by type rather than by a sentinel value (there must be no convention of
    // reading a negative node handle as "flyout").
    assert_ne!(
        ExpansionTarget::TreeNode(-1),
        ExpansionTarget::BreadcrumbFlyout
    );
    assert_ne!(
        ExpansionTarget::TreeNode(0),
        ExpansionTarget::BreadcrumbFlyout
    );
}

#[test]
fn only_folders_come_back_sorted_by_name() {
    // Both the flyout and the tree are "folders only, in name order". The receiving side does not
    // sort, so if this breaks, the menu order becomes the enumeration order (left to the FS).
    let (_, names) = run_directory_expansion(
        ExpansionTarget::BreadcrumbFlyout,
        VisibilityFilter::default(),
    );
    assert_eq!(names, vec!["apple", "zebra"]);
}

#[test]
fn hidden_folders_follow_the_show_hidden_setting() {
    // For the handling of hidden folders, the caller passes the same resolution as the list pane
    // (#835).
    let (_, shown) = run_directory_expansion(
        ExpansionTarget::BreadcrumbFlyout,
        VisibilityFilter {
            show_hidden: true,
            hide: None,
        },
    );
    assert_eq!(shown, vec![".hidden", "apple", "zebra"]);
}

#[test]
fn folders_matching_the_global_hide_patterns_are_excluded() {
    // The always-hidden patterns (#1457) take effect independently of the hidden-attribute filter.
    let hide = crate::domain::name_matcher::NameMatcher::parse_masks("zebra").map(Arc::new);
    let (_, names) = run_directory_expansion(
        ExpansionTarget::BreadcrumbFlyout,
        VisibilityFilter {
            show_hidden: false,
            hide,
        },
    );
    assert_eq!(names, vec!["apple"]);
}
