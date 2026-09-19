//! `TreeExpansionJob`（子フォルダー 1 階層の非同期列挙）の検証。
//!
//! このジョブはツリーの展開とパンくずのシェブロンフライアウト（#825）で共有していて、
//! **宛先だけ**が [`ExpansionTarget`] で分かれる。ここで押さえるのは 2 点:
//!
//! 1. 宛先が完了通知までそのまま運ばれること（取り違えると、パンくずの結果がツリーの
//!    `in_flight_expansions` 照合に落ちて黙って消える／逆にツリーの結果でフライアウトが開く）。
//! 2. 標準ディレクトリ展開の中身（フォルダーだけ・隠しは設定どおり・名前順）。

use crate::application::job_manager::{
    ExpansionTarget, JobManager, TreeExpansionCompletion, TreeExpansionJob, TreeExpansionNotifier,
};
use crate::application::visibility_filter::VisibilityFilter;
use crate::domain::file_system::{FileItem, FileType};
use crate::tests::mocks::MockFileSystem;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

/// 完了通知を受け取る `TreeExpansionNotifier`。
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

/// `C:\parent` に固定の子（フォルダー 2 つ・ファイル 1 つ・隠しフォルダー 1 つ）を持つ FS。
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

/// 標準ディレクトリ展開を走らせ、`(宛先, 子の名前列)` を返す。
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
        .expect("展開完了が通知されるべき")
}

#[test]
fn the_target_survives_the_round_trip_to_the_completion() {
    // 宛先の取り違えは「結果が黙って消える」形で出るので、両方の宛先で往復を固定する。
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
    // 番兵値ではなく型で区別している（負のノードハンドルを「フライアウト」と読む取り決めに
    // していないこと）。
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
    // フライアウトもツリーも「フォルダーだけ・名前順」。並べ替えを受け取り側でやらないので、
    // ここが崩れるとメニューの並びが列挙順（FS 任せ）になる。
    let (_, names) = run_directory_expansion(
        ExpansionTarget::BreadcrumbFlyout,
        VisibilityFilter::default(),
    );
    assert_eq!(names, vec!["apple", "zebra"]);
}

#[test]
fn hidden_folders_follow_the_show_hidden_setting() {
    // 隠しフォルダーの扱いはリストペインと同じ解決（#835）を呼び出し側が渡す。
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
    // 常時非表示パターン（#1457）は隠し属性フィルターとは独立に効く。
    let hide = crate::application::name_matcher::NameMatcher::parse_masks("zebra").map(Arc::new);
    let (_, names) = run_directory_expansion(
        ExpansionTarget::BreadcrumbFlyout,
        VisibilityFilter {
            show_hidden: false,
            hide,
        },
    );
    assert_eq!(names, vec!["apple"]);
}
