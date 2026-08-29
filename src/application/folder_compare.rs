//! 2 ペイン間のフォルダー比較（#861）。
//!
//! 自ペインの各項目を「逆ペインに同名の相手が居るか、居るなら新しいか / サイズが違うか」で
//! 判定する。判定そのものはここに閉じ、Win32 にもビューにも依存しない。フォルダー同期の実行
//! （#940 ミラー / 更新）は同じ判定を**両方向に 2 回**適用するだけで組めるよう、片側の一覧を
//! [`FolderIndex`] に畳んでから 1 項目ずつ突き合わせる形にしてある（A→B で「コピーすべき項目」、
//! B→A の [`ItemDiff::missing`] で「削除すべき項目」が得られる）。
//!
//! 判定の対象外（`..`）を弾くのは呼び出し側の責務。[`FolderIndex`] は `..` を索引に入れないため、
//! `..` をそのまま [`FolderIndex::diff_of`] へ渡すと `missing` になる。
//!
//! 更新日時の新旧は [`TimestampTolerance`] を超えた差だけで付ける（#1485）。以前はこの
//! モジュールが 2 秒をハードコードしていたが、**FAT / クラウド往復の粒度は環境で違う**ので
//! 設定から来る値を索引が持つ形にした。既定は同じ 2 秒なので、設定を触らなければ判定は変わらない。

use crate::domain::file_system::{FileItem, FileType, NameEquivalence};
use crate::domain::timestamp_tolerance::TimestampTolerance;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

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
    /// 相手より新しい（[`TimestampTolerance`] を超えて）。
    pub newer: bool,
    /// 相手より古い（[`TimestampTolerance`] を超えて）。
    ///
    /// ミラー同期（#940）が「左を正として右を完全複製する」ために使う。同サイズで右だけが
    /// 新しいファイルは `newer` も `size_differs` も立たず、これが無いと差分なしに見えてしまう。
    /// マーク（#861）側の [`CompareCriteria`] には対応する条件が無いため、
    /// [`matches`](Self::matches) はこのフラグを見ない。
    pub older: bool,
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
#[derive(Clone, Debug)]
struct Facts {
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    /// 索引に入れたときの実名と実パス。
    ///
    /// 判定だけなら不要だが、フォルダー同期（#940）は突き合わせた相手そのものを転送先・削除
    /// 対象として扱うため実体が要る。照合キーは大小や分音記号を潰していることがあり
    /// （`NameEquivalence`）、
    /// 自ペイン側の名前から相手のパスを組み立て直すと実在しないパスになりうる。
    name: String,
    path: PathBuf,
}

/// 索引の中で `item` と突き合わされた相手そのもの（#940）。
#[derive(Copy, Clone, Debug)]
pub struct Counterpart<'a> {
    /// 相手側での実名（大小が自ペイン側と異なることがある）。
    pub name: &'a str,
    /// 相手側での実パス。
    pub path: &'a Path,
    /// 相手がディレクトリか。
    pub is_dir: bool,
}

/// 逆ペイン側の一覧を「名前 → 属性」に畳んだ索引。
///
/// 名前の正規化は [`NameEquivalence::key`] に委ねる（#970）。判定側が独自に小文字化すると
/// FS の実態とずれるため、同一性の扱いはこの型に集約するのがプロジェクトの規約。索引を作る側と
/// 引く側が同じ `case` を通ることでキーが食い違わない。
pub struct FolderIndex {
    case: NameEquivalence,
    /// 更新日時を「同時刻」とみなす許容差（#1485）。
    ///
    /// 索引が持つのは、突き合わせる 2 つの一覧に対して**同じ値**が効くことを型で保証するため。
    /// 判定のたびに呼び出し側から渡す形にすると、`newer` と `older` が別の許容差で決まる
    /// （＝どちらも立たない / 両方立つ）状態を作れてしまう。
    tolerance: TimestampTolerance,
    by_name: HashMap<String, Facts>,
}

impl FolderIndex {
    /// 名前照合の同一性規則と更新日時の許容差を決めて空の索引を作る。`case` は
    /// [`NameEquivalence::stricter`] で両ペインの FS 能力から求め、`tolerance` は
    /// [`AppConfig::timestamp_tolerance`](crate::domain::config::AppConfig::timestamp_tolerance)
    /// から来る（#1485）。
    pub fn new(case: NameEquivalence, tolerance: TimestampTolerance) -> Self {
        Self {
            case,
            tolerance,
            by_name: HashMap::new(),
        }
    }

    /// 表示名を照合キーへ正規化する。索引を作る側と引く側で必ず同じ変換を通す。
    fn key_of(&self, name: &str) -> String {
        self.case.key(Path::new(name))
    }

    /// 逆ペインの 1 項目を索引へ加える。`..` は比較対象ではないので取り込まない。
    ///
    /// ビュー側の走査（`for_each_item`）が押し込む形なのでイテレータではなく 1 件ずつ受ける。
    pub fn add(&mut self, item: &FileItem) {
        if item.file_type == FileType::ParentDir {
            return;
        }
        self.by_name.insert(
            self.key_of(&item.name),
            Facts {
                is_dir: item.file_type.is_dir(),
                size: item.size,
                modified: item.last_modified,
                name: item.name.clone(),
                path: item.path.clone(),
            },
        );
    }

    /// `name` と突き合わされる相手を返す（#940）。同名が無ければ `None`。
    ///
    /// [`diff_of`](Self::diff_of) が「どう違うか」を返すのに対し、こちらは「誰と比べたか」を
    /// 返す。種別違いも `Some` を返す（[`diff_of`] では `missing` 扱いだが、同期側は右の
    /// ディレクトリを消してから左のファイルを置くために相手の実体を知る必要がある）。
    ///
    /// [`diff_of`]: Self::diff_of
    pub fn counterpart_of(&self, name: &str) -> Option<Counterpart<'_>> {
        let facts = self.by_name.get(&self.key_of(name))?;
        Some(Counterpart {
            name: &facts.name,
            path: &facts.path,
            is_dir: facts.is_dir,
        })
    }

    /// 自ペインの `item` を索引と突き合わせる。
    ///
    /// 種別違い（一方がファイルで他方がディレクトリ）は `missing` とする。名前は一致していても
    /// 中身を比較できる相手が居ないという点で欠落と同じで、差分コピーの対象に含めるのが自然な
    /// ため。ディレクトリ同士は存在の有無だけを見る（サイズは常に 0、更新日時は直下エントリの
    /// 増減で動くだけで、中身が新しいことを意味しない）。
    pub fn diff_of(&self, item: &FileItem) -> ItemDiff {
        let Some(other) = self.by_name.get(&self.key_of(&item.name)) else {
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
            newer: self.tolerance.is_newer(item.last_modified, other.modified),
            older: self.tolerance.is_newer(other.modified, item.last_modified),
            size_differs: item.size != other.size,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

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

    /// 既定は大小非区別（Windows ローカル相当）・許容差は既定の 2 秒。
    fn index(items: &[FileItem]) -> FolderIndex {
        index_with(NameEquivalence::IgnoreCase, items)
    }

    fn index_with(case: NameEquivalence, items: &[FileItem]) -> FolderIndex {
        index_full(case, TimestampTolerance::default(), items)
    }

    /// 許容差まで指定する索引（#1485）。
    fn index_tolerating(secs: u32, items: &[FileItem]) -> FolderIndex {
        index_full(
            NameEquivalence::IgnoreCase,
            TimestampTolerance::from_secs(secs),
            items,
        )
    }

    fn index_full(
        case: NameEquivalence,
        tolerance: TimestampTolerance,
        items: &[FileItem],
    ) -> FolderIndex {
        let mut index = FolderIndex::new(case, tolerance);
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
                ..ItemDiff::default()
            }
        );
    }

    #[test]
    fn identical_item_has_no_diff() {
        let other = index(&[file("a.txt", 10, 100)]);
        assert_eq!(other.diff_of(&file("a.txt", 10, 100)), ItemDiff::default());
    }

    #[test]
    fn name_matching_ignores_case_on_insensitive_filesystems() {
        // 大小違いを別物と扱うと同じファイルが「欠落」に見えてしまう。
        let other = index(&[file("ReadMe.TXT", 10, 100)]);
        assert_eq!(
            other.diff_of(&file("readme.txt", 10, 100)),
            ItemDiff::default()
        );
    }

    #[test]
    fn name_matching_respects_case_on_sensitive_filesystems() {
        // sftp:// 等では README と readme が別ファイルとして共存する。小文字化すると索引で
        // 片方が上書きされ、残った方も誤った相手と突き合わされる。
        let other = index_with(
            NameEquivalence::Exact,
            &[file("README", 10, 100), file("readme", 999, 100)],
        );
        assert_eq!(other.diff_of(&file("README", 10, 100)), ItemDiff::default());
        assert!(other.diff_of(&file("readme", 10, 100)).size_differs);
        // 逆側に無い大小違いは欠落として見える。
        assert!(other.diff_of(&file("ReadMe", 10, 100)).missing);
    }

    #[test]
    fn stricter_prefers_the_finer_grained_rule() {
        use NameEquivalence::{Exact, IgnoreCase, IgnoreCaseAndAccents};
        // #970: どちらか一方でも区別するなら区別する側へ。
        assert_eq!(IgnoreCase.stricter(IgnoreCase), IgnoreCase);
        assert_eq!(Exact.stricter(IgnoreCase), Exact);
        assert_eq!(IgnoreCase.stricter(Exact), Exact);
        assert_eq!(Exact.stricter(Exact), Exact);
        // #1162: 分音記号まで畳む Box は最も粗い。相手が誰でも相手側が勝つ。
        assert_eq!(IgnoreCaseAndAccents.stricter(IgnoreCase), IgnoreCase);
        assert_eq!(IgnoreCase.stricter(IgnoreCaseAndAccents), IgnoreCase);
        assert_eq!(IgnoreCaseAndAccents.stricter(Exact), Exact);
        assert_eq!(
            IgnoreCaseAndAccents.stricter(IgnoreCaseAndAccents),
            IgnoreCaseAndAccents
        );
    }

    #[test]
    fn newer_and_older_are_distinguished() {
        let other = index(&[file("a.txt", 10, 100)]);
        let newer = other.diff_of(&file("a.txt", 10, 200));
        assert!(newer.newer);
        assert!(!newer.older);
        // 逆ペインの方が新しい場合は `newer` ではなく `older` が立つ（#940 のミラーが使う）。
        let older = other.diff_of(&file("a.txt", 10, 50));
        assert!(!older.newer);
        assert!(older.older);
    }

    #[test]
    fn older_ignores_tolerance_and_unknown_time_like_newer() {
        let other = index(&[file("a.txt", 10, 100)]);
        // 許容差内は「同時刻」。
        assert!(!other.diff_of(&file("a.txt", 10, 98)).older);
        assert!(other.diff_of(&file("a.txt", 10, 97)).older);
        // 日時が不明な側があれば古いとも判定しない。
        let mut unknown = file("a.txt", 10, 0);
        unknown.last_modified = None;
        assert!(!other.diff_of(&unknown).older);
    }

    #[test]
    fn older_is_not_a_mark_criterion() {
        // #861 のマークは「相手より古い」を条件に持たない。全条件を選んでも該当しない。
        let other = index(&[file("a.txt", 10, 100)]);
        let diff = other.diff_of(&file("a.txt", 10, 50));
        assert!(diff.older);
        assert!(!diff.matches(CompareCriteria {
            missing: true,
            newer: true,
            size_differs: true
        }));
    }

    #[test]
    fn counterpart_returns_the_actual_matched_item() {
        // 大小非区別の索引でも、返るのは相手側の実名・実パス（自分側の表記ではない）。
        let mut item = file("ReadMe.TXT", 10, 100);
        item.path = PathBuf::from(r"D:\dst\ReadMe.TXT");
        let other = index(std::slice::from_ref(&item));
        let found = other
            .counterpart_of("readme.txt")
            .expect("同名の相手が居る");
        assert_eq!(found.name, "ReadMe.TXT");
        assert_eq!(found.path, Path::new(r"D:\dst\ReadMe.TXT"));
        assert!(!found.is_dir);
        assert!(other.counterpart_of("absent.txt").is_none());
    }

    #[test]
    fn counterpart_is_returned_even_when_kinds_mismatch() {
        // 種別違いは `diff_of` では欠落扱いだが、同期は「右のディレクトリを消してから左の
        // ファイルを置く」ために相手の実体を知る必要がある。
        let other = index(&[dir("data")]);
        assert!(other.diff_of(&file("data", 10, 100)).missing);
        let found = other.counterpart_of("data").expect("同名の相手は居る");
        assert!(found.is_dir);
    }

    #[test]
    fn mtime_within_tolerance_counts_as_same_time() {
        // FAT/exFAT の 2 秒粒度で生じるずれは「同時刻」とみなす。
        let other = index(&[file("a.txt", 10, 100)]);
        assert!(!other.diff_of(&file("a.txt", 10, 102)).newer);
        assert!(other.diff_of(&file("a.txt", 10, 103)).newer);
    }

    /// 許容差は索引が持つ値で決まる（#1485）。
    ///
    /// **`newer` と `older` の両方**を見る——片方だけを許容差に通す実装でも、順方向しか
    /// 見ないテストは緑のままになり、ミラー同期（`older` を使う側）だけが古い判定で動く。
    #[test]
    fn the_tolerance_the_index_carries_decides_the_verdict() {
        // 厳密（0 秒）: 1 秒差でも新旧が付く。
        let strict = index_tolerating(0, &[file("a.txt", 10, 100)]);
        assert!(strict.diff_of(&file("a.txt", 10, 101)).newer);
        assert!(strict.diff_of(&file("a.txt", 10, 99)).older);

        // 緩め（1 時間）: 夏時間ぶんの 1 時間差までは同時刻。
        let loose = index_tolerating(3600, &[file("a.txt", 10, 10_000)]);
        assert_eq!(
            loose.diff_of(&file("a.txt", 10, 13_600)),
            ItemDiff::default(),
            "ちょうど 1 時間差は同時刻"
        );
        assert!(loose.diff_of(&file("a.txt", 10, 13_601)).newer);
        assert!(loose.diff_of(&file("a.txt", 10, 6_399)).older);
        assert!(
            !loose.diff_of(&file("a.txt", 10, 6_400)).older,
            "ちょうど 1 時間古いのも同時刻"
        );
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
