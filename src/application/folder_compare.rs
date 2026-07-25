//! 2 ペイン間のフォルダ比較（#861）。
//!
//! 自ペインの各項目を「逆ペインに同名の相手が居るか、居るなら新しいか / サイズが違うか」で
//! 判定する。判定そのものはここに閉じ、Win32 にもビューにも依存しない。フォルダー同期の実行
//! （#940 ミラー / 更新）は同じ判定を**両方向に 2 回**適用するだけで組めるよう、片側の一覧を
//! [`FolderIndex`] に畳んでから 1 項目ずつ突き合わせる形にしてある（A→B で「コピーすべき項目」、
//! B→A の [`ItemDiff::missing`] で「削除すべき項目」が得られる）。
//!
//! 判定の対象外（`..`）を弾くのは呼び出し側の責務。[`FolderIndex`] は `..` を索引に入れないため、
//! `..` をそのまま [`FolderIndex::diff_of`] へ渡すと `missing` になる。

use crate::domain::file_system::{FileItem, FileType};
use std::collections::HashMap;
use std::time::{Duration, SystemTime};

/// 更新日時の比較で「同時刻」とみなす許容差。
///
/// FAT/exFAT の更新日時は 2 秒粒度で、クラウド FS も往復で秒未満が丸められることがある。
/// 厳密比較にすると USB メモリへコピーした直後のファイルが恒久的に「新しい」と判定され、
/// バックアップ確認という主用途で毎回誤マークが出るため許容差を設ける。
pub const MTIME_TOLERANCE: Duration = Duration::from_secs(2);

/// マーク対象にする差分の種類（複数選べ、いずれかに該当すればマークする）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CompareCriteria {
    /// 逆ペインに同名の相手が居ない項目。
    pub missing: bool,
    /// 同名の相手より自ペイン側が新しいファイル。
    pub newer: bool,
    /// 同名の相手とサイズが異なるファイル。
    pub size_differs: bool,
}

impl Default for CompareCriteria {
    /// 既定は「逆ペインへコピーすべきもの」＝ 欠落 + 新しい。バックアップ確認・差分コピーが
    /// 主用途のため、この 2 つを最初から入れておく。サイズ相違は同時刻で内容だけ違う稀な
    /// ケース向けなので既定では外す。
    fn default() -> Self {
        Self {
            missing: true,
            newer: true,
            size_differs: false,
        }
    }
}

/// 自ペインの 1 項目を逆ペインと突き合わせた結果。各フラグは独立で、
/// 「新しく、かつサイズも違う」項目では両方が立つ。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemDiff {
    /// 逆ペインに同名の相手が居ない（種別違いを含む。[`FolderIndex::diff_of`] 参照）。
    pub missing: bool,
    /// 相手より新しい（[`MTIME_TOLERANCE`] を超えて）。
    pub newer: bool,
    /// 相手とサイズが異なる。
    pub size_differs: bool,
}

impl ItemDiff {
    /// `criteria` で選ばれた差分のいずれかに該当するか。
    pub fn matches(self, criteria: CompareCriteria) -> bool {
        (self.missing && criteria.missing)
            || (self.newer && criteria.newer)
            || (self.size_differs && criteria.size_differs)
    }
}

/// 比較に使う 1 項目の属性。`FileItem` 全体を持たずこれだけを索引に残す。
#[derive(Copy, Clone, Debug)]
struct Facts {
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

/// 逆ペイン側の一覧を「名前 → 属性」に畳んだ索引。
///
/// 名前は小文字化して引く。Windows のローカル FS もクラウドの多くも大文字小文字を区別せず、
/// `Readme.txt` と `readme.txt` を別物として扱うと同じファイルが「欠落」に見えてしまうため。
#[derive(Default)]
pub struct FolderIndex {
    by_name: HashMap<String, Facts>,
}

impl FolderIndex {
    /// 逆ペインの 1 項目を索引へ加える。`..` は比較対象ではないので取り込まない。
    ///
    /// ビュー側の走査（`for_each_item`）が押し込む形なのでイテレータではなく 1 件ずつ受ける。
    pub fn add(&mut self, item: &FileItem) {
        if item.file_type == FileType::ParentDir {
            return;
        }
        self.by_name.insert(
            item.name.to_lowercase(),
            Facts {
                is_dir: item.file_type.is_dir(),
                size: item.size,
                modified: item.last_modified,
            },
        );
    }

    /// 自ペインの `item` を索引と突き合わせる。
    ///
    /// 種別違い（一方がファイルで他方がディレクトリ）は `missing` とする。名前は一致していても
    /// 中身を比較できる相手が居ないという点で欠落と同じで、差分コピーの対象に含めるのが自然な
    /// ため。ディレクトリ同士は存在の有無だけを見る（サイズは常に 0、更新日時は直下エントリの
    /// 増減で動くだけで、中身が新しいことを意味しない）。
    pub fn diff_of(&self, item: &FileItem) -> ItemDiff {
        let Some(other) = self.by_name.get(&item.name.to_lowercase()) else {
            return ItemDiff {
                missing: true,
                ..ItemDiff::default()
            };
        };
        let is_dir = item.file_type.is_dir();
        if other.is_dir != is_dir {
            return ItemDiff {
                missing: true,
                ..ItemDiff::default()
            };
        }
        if is_dir {
            return ItemDiff::default();
        }
        ItemDiff {
            missing: false,
            newer: is_newer(item.last_modified, other.modified),
            size_differs: item.size != other.size,
        }
    }
}

/// `a` が `b` より [`MTIME_TOLERANCE`] を超えて新しいか。
///
/// どちらかが不明なら `false`。判定できないものをマークすると、差分コピーの対象が
/// 「本当に新しいもの」より広がってしまうため、不明側は差分なしへ倒す。
fn is_newer(a: Option<SystemTime>, b: Option<SystemTime>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    a.duration_since(b).is_ok_and(|d| d > MTIME_TOLERANCE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::UNIX_EPOCH;

    /// 更新日時を UNIX epoch からの秒で与えるファイル。
    fn file(name: &str, size: u64, mtime_secs: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::File,
            size,
            Some(UNIX_EPOCH + Duration::from_secs(mtime_secs)),
            0,
        )
    }

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::Directory,
            0,
            Some(UNIX_EPOCH + Duration::from_secs(100)),
            0,
        )
    }

    fn index(items: &[FileItem]) -> FolderIndex {
        let mut index = FolderIndex::default();
        for item in items {
            index.add(item);
        }
        index
    }

    #[test]
    fn item_without_counterpart_is_missing() {
        let other = index(&[file("a.txt", 10, 100)]);
        let diff = other.diff_of(&file("b.txt", 10, 100));
        assert_eq!(
            diff,
            ItemDiff {
                missing: true,
                newer: false,
                size_differs: false
            }
        );
    }

    #[test]
    fn identical_item_has_no_diff() {
        let other = index(&[file("a.txt", 10, 100)]);
        assert_eq!(other.diff_of(&file("a.txt", 10, 100)), ItemDiff::default());
    }

    #[test]
    fn name_matching_ignores_case() {
        // 大小違いを別物と扱うと同じファイルが「欠落」に見えてしまう。
        let other = index(&[file("ReadMe.TXT", 10, 100)]);
        assert_eq!(
            other.diff_of(&file("readme.txt", 10, 100)),
            ItemDiff::default()
        );
    }

    #[test]
    fn newer_and_older_are_distinguished() {
        let other = index(&[file("a.txt", 10, 100)]);
        assert!(other.diff_of(&file("a.txt", 10, 200)).newer);
        // 逆ペインの方が新しい場合は自ペイン側に差分は立たない。
        assert!(!other.diff_of(&file("a.txt", 10, 50)).newer);
    }

    #[test]
    fn mtime_within_tolerance_counts_as_same_time() {
        // FAT/exFAT の 2 秒粒度で生じるずれは「同時刻」とみなす。
        let other = index(&[file("a.txt", 10, 100)]);
        assert!(!other.diff_of(&file("a.txt", 10, 102)).newer);
        assert!(other.diff_of(&file("a.txt", 10, 103)).newer);
    }

    #[test]
    fn unknown_mtime_never_counts_as_newer() {
        let mut unknown = file("a.txt", 10, 0);
        unknown.last_modified = None;
        // 自ペイン側が不明。
        assert!(!index(&[file("a.txt", 10, 100)]).diff_of(&unknown).newer);
        // 逆ペイン側が不明。
        assert!(
            !index(&[unknown.clone()])
                .diff_of(&file("a.txt", 10, 100))
                .newer
        );
    }

    #[test]
    fn size_difference_is_independent_of_time() {
        let other = index(&[file("a.txt", 10, 100)]);
        // 同時刻でサイズだけ違う。
        let diff = other.diff_of(&file("a.txt", 20, 100));
        assert!(diff.size_differs);
        assert!(!diff.newer);
        // 新しく、かつサイズも違うときは両方立つ（片方が他方を隠さない）。
        let diff = other.diff_of(&file("a.txt", 20, 200));
        assert!(diff.size_differs);
        assert!(diff.newer);
    }

    #[test]
    fn directories_compare_by_existence_only() {
        // ディレクトリのサイズ 0・更新日時は中身の新しさを表さないため、存在の有無だけを見る。
        let mut newer_dir = dir("sub");
        newer_dir.last_modified = Some(UNIX_EPOCH + Duration::from_secs(9999));
        assert_eq!(
            index(&[dir("sub")]).diff_of(&newer_dir),
            ItemDiff::default()
        );
        assert!(index(&[dir("other")]).diff_of(&dir("sub")).missing);
    }

    #[test]
    fn kind_mismatch_is_treated_as_missing() {
        // 同名でも一方がファイル・他方がディレクトリなら比較できる相手が居ない＝欠落扱い。
        assert!(
            index(&[dir("data")])
                .diff_of(&file("data", 10, 100))
                .missing
        );
        assert!(
            index(&[file("data", 10, 100)])
                .diff_of(&dir("data"))
                .missing
        );
    }

    #[test]
    fn parent_dir_is_not_indexed() {
        // 逆ペインの `..` を索引に入れると、自ペインの `..` が「同名あり」になってしまう。
        let parent = FileItem::new(
            "..".to_string(),
            PathBuf::from(".."),
            FileType::ParentDir,
            0,
            None,
            0,
        );
        assert!(
            index(std::slice::from_ref(&parent))
                .diff_of(&parent)
                .missing
        );
    }

    #[test]
    fn matches_ors_the_selected_criteria() {
        let only_missing = ItemDiff {
            missing: true,
            ..ItemDiff::default()
        };
        let only_size = ItemDiff {
            size_differs: true,
            ..ItemDiff::default()
        };
        let criteria = CompareCriteria {
            missing: true,
            newer: false,
            size_differs: false,
        };
        assert!(only_missing.matches(criteria));
        assert!(!only_size.matches(criteria));
        // 条件を全て外すと何にも該当しない。
        let none = CompareCriteria {
            missing: false,
            newer: false,
            size_differs: false,
        };
        assert!(!only_missing.matches(none));
        // 差分なしはどの条件でも該当しない。
        assert!(!ItemDiff::default().matches(CompareCriteria {
            missing: true,
            newer: true,
            size_differs: true
        }));
    }

    #[test]
    fn default_criteria_is_missing_and_newer() {
        // 差分コピー用の既定。サイズ相違は明示的に選んだときだけ。
        assert_eq!(
            CompareCriteria::default(),
            CompareCriteria {
                missing: true,
                newer: true,
                size_differs: false
            }
        );
    }
}
