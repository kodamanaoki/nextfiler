//! 継続的パス同期モード（#1432）の純粋ロジック。
//!
//! オン時に両ペインのパス（基準点）を控え、片側が動いたら反対側の行き先を決める。
//! - 絶対モード: 基準点が同じ場所なら、移動側の新しい場所をそのまま反対側の行き先にする。
//! - 相対モード: それ以外は、移動側の基準点からの相対移動（上る段数と下る名前）を反対側の
//!   基準点に当てはめる。
//!
//! UI・ジョブ・I/O には触れない。トリガー判定（[`decide_follow`]）も入力を引数で受けるだけ。

use crate::application::navigator::NavKind;
use crate::domain::virtual_path::VirtualPath;
use crate::domain::virtual_path::same_location;

/// 同期モードをオンにした時点の両ペインの場所。ペイン番号は 0 = 左、1 = 右。
#[derive(Clone, Debug)]
pub struct NavSyncBase {
    pub left: VirtualPath,
    pub right: VirtualPath,
    /// 「追従しなかった」（対応する場所を決められない・反対側がロック中）を既に知らせたか。
    /// その状態のまま歩き回る間に移動のたびトーストが重ならないよう、追従できるまでは 1 回だけ
    /// にする。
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

    /// 基準点の 2 か所が同じ場所か（絶対モードか）。
    pub fn is_absolute(&self) -> bool {
        same_path(&self.left, &self.right)
    }
}

/// 反対側ペインの行き先。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowTarget {
    /// この場所へ遷移する。
    Navigate(VirtualPath),
    /// 反対側は既にそこにいる（遷移不要）。
    AlreadyThere,
    /// 行き先を決められない（追従しない）。
    Unreachable,
}

/// 2 つの場所が同じか（ローカルは大小を畳む）。
fn same_path(a: &VirtualPath, b: &VirtualPath) -> bool {
    same_location(&a.to_canonical_url(), &b.to_canonical_url())
}

/// 相対計算の対象にできない場所か。ID ベース（親子が名前で組めない）・Shell・合成ビュー・書庫。
///
/// 書庫は外側のパスに名前を `join` しても書庫にならない（`D:\b` に `data.zip` と `images` を
/// 足すと `Physical("D:\b\data.zip\images")` で、書庫のファイルをフォルダーとして列挙して
/// 失敗する）。書庫へ入る・書庫の中を歩くことは絶対同期（基準点が同じ場所）でだけ写す。
fn not_relative_capable(path: &VirtualPath) -> bool {
    path.is_id_based()
        || matches!(path, VirtualPath::Shell(_) | VirtualPath::Archive { .. })
        || path.is_synthetic_view()
}

/// `path` 自身から祖先を上る順に並べる。ドライブ等のルート（`is_root_location`）で止め、
/// その先の疑似ルート（`drives://` 等）へは上らない。別ドライブ同士が疑似ルートで繋がるのを防ぐ。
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

/// 相対モードの行き先。`src0` → `new_path` の移動を `dest0` に写す。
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
    // S0 に最も近い共通祖先（k = S0 からの段数、j = P からの段数）。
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
    // C から P へ下る名前（P に近い側が先頭なので逆順）。
    for node in new_chain[..j].iter().rev() {
        dest = dest.join(&node.file_name()?)?;
    }
    Some(dest)
}

/// `moved_pane`（0 = 左、1 = 右）が `new_path` へ動いたときの反対側の行き先。
/// `dest_current` は反対側の現在地（既にそこなら [`FollowTarget::AlreadyThere`]）。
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

/// 完了したナビゲーションが追従を起こすか。アクティブタブの、追従ジョブ自身ではない、
/// 利用者起点の遷移（Push / Back / Forward / Jump）だけが対象。再列挙（Replace）や
/// 新規タブの初回列挙（Settle）では動かさない。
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
            other => panic!("Navigate のはず: {other:?}"),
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
        // 別ドライブには共通祖先が無い。
        assert_eq!(
            follow_target(&b, 0, &p("E:\\q"), &p("D:\\b")),
            FollowTarget::Unreachable
        );
        // D0 が浅く、S0 から C までの段数だけ上がれない。
        let b = base("C:\\a\\b\\c", "D:\\x");
        assert_eq!(
            follow_target(&b, 0, &p("C:\\"), &p("D:\\x")),
            FollowTarget::Unreachable
        );
        // 合成ビュー・Shell・ID 系は相対に使えない。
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
        // 書庫へ入る移動は相対では写さない。名前を足すと `D:\b\data.zip\images` という
        // 物理パスになり、書庫のファイルをフォルダーとして列挙して失敗する。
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
