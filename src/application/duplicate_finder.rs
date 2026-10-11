//! 重複ファイル検索の段階比較（#879）。
//!
//! 「内容が同じファイル」を見つけるのに全ファイルを読み切る必要はない。**サイズ → 先頭ブロックの
//! ハッシュ → 全体のハッシュ**の順に候補を削っていき、次の段へ進むのは前の段で一致した組だけに
//! する。段が進むほど読む量は増えるが、そこへ到達するファイル数は激減する。
//!
//! ハッシュの計算そのものは [`file_hash`](crate::application::file_hash) の [`hash_stream`] を
//! そのまま使う（#643）。`limit` で先頭 N バイトに打ち切れ、打ち切ったかどうかが
//! [`HashOutcome::truncated`] に出る形になっているのはこの段階比較のためで、**先頭一致を全体
//! 一致と取り違えない**ことがここでの正しさの要になる。
//!
//! ## 偽陽性は出さない、取りこぼしはありうる
//!
//! 最終段の判定は全体ハッシュ（SHA-256）の一致なので、重複と報告した組の内容は同じである。
//! 一方で第 1 段のサイズは**一覧が持っている値**（[`FileItem::size`]）で、一覧を取ってから
//! 変わった場合や、クラウド FS が概算を返した場合には実体とずれる。ずれたファイルは別の
//! サイズ群に落ちて相手と出会えず、重複を**見逃す**。見逃しと誤検出は等価ではない——この機能の
//! 出口は削除なので、安全側は見逃しの方である。
//!
//! ## 0 バイトファイル
//!
//! 内容が同じなので重複として報告する。読む量はゼロなので計算コストも増えない。プレース
//! ホルダー（`.gitkeep` 等）が多い環境では大きな 1 群になりうるが、条件に合う事実を黙って
//! 落とすと「出てこないもの」の説明が付かなくなる。
//!
//! [`hash_stream`]: crate::application::file_hash::hash_stream
//! [`HashOutcome::truncated`]: crate::application::file_hash::HashOutcome::truncated
//! [`FileItem::size`]: crate::domain::file_system::FileItem::size

use crate::application::file_hash::HashAlgorithm;
use std::collections::HashMap;
use std::path::PathBuf;

/// 重複検索の探し方（#1466）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DuplicateMode {
    /// 起点の配下にあるすべての重複を探す。
    #[default]
    All,
    /// 選んだ基準ファイルと内容が同じファイルだけを探す。
    Reference,
}

/// 段階比較に使うアルゴリズム。
///
/// SHA-256 単独で、ユーザーには選ばせない（#643 の照合と同じ判断——選ばせても答えは変わらず、
/// 選択肢の意味を説明できない）。MD5 / SHA-1 は衝突を意図的に作れるため、「削除してよい」の
/// 根拠にはしない。速度は問題にならない——この処理はほぼ全域が I/O 待ちである。
pub const DUPLICATE_HASH: HashAlgorithm = HashAlgorithm::Sha256;

/// 第 1 段のハッシュで読む先頭バイト数。
///
/// 大きすぎると「候補を安く削る」という第 1 段の意味が消え、小さすぎると先頭が同じだけの
/// 別物（同じヘッダーを持つ画像・同じ雛形から作った文書）が大量に第 2 段へ流れる。64 KiB は
/// [`CHUNK_SIZE`](crate::application::file_hash) 1 回分の読み出しで済む大きさでもある。
pub const PARTIAL_HASH_BYTES: u64 = 64 * 1024;

/// 走査で見つかった 1 ファイル。
///
/// `name` を別に持つのは、パスから表示名を導けない FS があるため（Google Drive の
/// `gdrive://{id}`。#467 / #643 の [`HashTarget`] と同じ理由）。
///
/// [`HashTarget`]: crate::application::file_hash::HashTarget
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateCandidate {
    pub path: PathBuf,
    pub name: String,
    /// 一覧が持っているサイズ。第 1 段のグループ化と進捗の総量に使う。
    pub size: u64,
    /// 走査起点から見た所在フォルダーの相対パス。起点直下なら空文字（検索結果の「場所」列
    /// #653 と同じ規約）。
    ///
    /// **`path.parent()` から導かない。** ID ベースのクラウド FS（Google Drive / Box）のパスは
    /// `gdrive://{id}` で、親を取っても人が読める場所にならず、全行が同じ文字列になって
    /// 「同名のファイルを見分ける」という列の役目が消える（#1164 と同じ、パスの形に寄りかかる
    /// 判断の罠）。走査は下りながらフォルダー**名**を知っているので、そこで組み立てる。
    pub location: String,
    /// ジョブ内の FS 表（走査先・基準が使う FS を重複なく並べたもの）の添字。0 起点。
    /// `hash_file` はこの FS で開く（基準は探索先と別の FS にありうる, #1466）。
    pub source: usize,
    /// 基準ファイルか。基準モードで「基準を含む群だけ残す」判定に使う。
    pub is_reference: bool,
}

/// 内容が一致したファイルの組。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateGroup {
    /// 群に属するファイル。走査順（＝発見順）のまま保つ。並べ替えは表示側の判断。
    pub files: Vec<DuplicateCandidate>,
    /// 一致した内容のサイズ（群の全員に共通）。
    pub size: u64,
    /// 一致を裏づけた全体ハッシュ（小文字 16 進）。
    pub hex: String,
}

impl DuplicateGroup {
    /// この群で消せるものを消したときに空くバイト数。
    ///
    /// 基準を含む群は**基準をすべて残す**（基準の行は選択も削除もできない, #1466）ので、空くのは
    /// 非基準の件数ぶん。基準を含まない群は 1 件だけ残す。`len() - 1` で一律に数えると、独立した
    /// 基準が 2 件ある群で回収できない基準ぶんまで「空く」と表示する。
    pub fn reclaimable_bytes(&self) -> u64 {
        let references = self.files.iter().filter(|c| c.is_reference).count();
        let removable = if references > 0 {
            self.files.len() - references
        } else {
            self.files.len().saturating_sub(1)
        };
        self.size * removable as u64
    }
}

/// 走査の結果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DuplicateScan {
    /// 見つかった重複の組。1 件しか無い組は含まない。
    pub groups: Vec<DuplicateGroup>,
    /// 列挙に失敗して飛ばしたフォルダーの数。
    ///
    /// 握り潰さずに数えるのは、その枝の分だけ結果が不完全だから。0 件のときに「重複は
    /// ありません」と言い切ると、読めなかった場所にある重複を「無い」と伝えることになる。
    pub unreadable_dirs: usize,
    /// ハッシュを計算できずに候補から外れたファイルの数（権限・ロック・ネットワーク断）。
    ///
    /// 同上。**このファイルが重複でないことは確かめられていない。**
    pub unreadable_files: usize,
    /// 対象から外した reparse point（シンボリックリンク / ジャンクション）の数。
    ///
    /// フォルダー同期（#940）と同じ規則で、ファイル・フォルダーのどちらも辿らない。フォルダーは
    /// junction cycle で走査が終わらなくなるため。ファイルを外すのはこの機能の出口が削除だから
    /// で、**リンクは独立した複製ではない**——消しても容量は空かず、実体の側を「複製」と思って
    /// 消せば参照元が壊れる。
    ///
    /// 読めなかったわけではない（[`Self::unreadable_dirs`] とは別扱い）ので、結果が
    /// 「重複はありません」と言い切れるかの判定には影響させない。件数だけは提示する——
    /// 黙って外すと、リンク配下にあるはずのものが出てこない理由が説明できない。
    pub skipped_links: usize,
}

impl DuplicateScan {
    /// 重複が 1 件も無く、かつ読めなかったものも無い（＝「重複はありません」と言い切れる）か。
    ///
    /// [`Self::skipped_links`] は見ない。リンクを外すのは規則であって失敗ではなく、実体の側は
    /// 走査対象に入っている（フォルダー同期 #940 が `skipped_links` と `unreadable` を分けて
    /// 扱っているのと同じ）。
    pub fn is_conclusively_empty(&self) -> bool {
        self.groups.is_empty() && self.unreadable_dirs == 0 && self.unreadable_files == 0
    }

    /// 全群で 1 件ずつ残して他を消したときに空くバイト数の合計。
    pub fn total_reclaimable_bytes(&self) -> u64 {
        self.groups.iter().map(|g| g.reclaimable_bytes()).sum()
    }
}

/// サイズでグループ化し、**2 件以上の群だけ**を返す。単独のサイズはこの時点で重複ではないと
/// 確定するので、1 バイトも読まずに落とせる。これが段階比較の一番効く部分である。
///
/// 群の順序と群内の順序は、どちらも入力順（走査順）を保つ。結果の並びが走査のたびに変わると、
/// 同じフォルダーを 2 回調べたときに同じ画面にならず、目視で追えなくなる。
pub fn group_by_size(candidates: Vec<DuplicateCandidate>) -> Vec<(u64, Vec<DuplicateCandidate>)> {
    group_preserving_order(candidates, |c| c.size)
}

/// ハッシュ値でグループ化し、**2 件以上の群だけ**を返す。
///
/// キーは `(16 進値, 打ち切ったか)` の組。打ち切った先頭ハッシュと、打ち切らずに読み切った
/// 全体ハッシュを**同じキーにしてはいけない**——前者は「先頭が同じ」しか言っておらず、
/// 後者と同一視すると先頭一致を内容一致として報告することになる。
pub fn group_by_hash(
    hashed: Vec<(DuplicateCandidate, HashKey)>,
) -> Vec<(HashKey, Vec<DuplicateCandidate>)> {
    let keyed: Vec<(HashKey, DuplicateCandidate)> =
        hashed.into_iter().map(|(c, k)| (k, c)).collect();
    group_preserving_order(keyed, |(k, _)| k.clone())
        .into_iter()
        .map(|(key, pairs)| (key, pairs.into_iter().map(|(_, c)| c).collect()))
        .collect()
}

/// 群を残すか。全重複モードは 2 件以上、基準モードは基準を 1 件以上かつ非基準を 1 件以上含む群。
///
/// 基準モードで基準だけの群を残すと基準どうしの重複を、非基準だけの群を残すと基準と無関係な
/// 重複を報告してしまう。後者は読む必要すらない（段の早い時点で落とせる）。
pub fn keep_group(reference_mode: bool, files: &[DuplicateCandidate]) -> bool {
    if reference_mode {
        let references = files.iter().filter(|c| c.is_reference).count();
        references >= 1 && files.len() > references
    } else {
        files.len() > 1
    }
}

/// パスが同値の候補を先勝ちで 1 件にする（入力順を保つ）。
///
/// 入れ子の起点（親と子を両方選んだ場合）では同じファイルが 2 回見つかり、そのままだと
/// 自分自身と組になってしまう。
pub fn dedup_by_path(candidates: Vec<DuplicateCandidate>) -> Vec<DuplicateCandidate> {
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    candidates
        .into_iter()
        .filter(|c| seen.insert(c.path.clone()))
        .collect()
}

/// ハッシュ 1 件分の識別子。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HashKey {
    /// 小文字 16 進のダイジェスト。
    pub hex: String,
    /// 先頭で打ち切ったか。`false` なら値は**全体ハッシュ**で、この時点で内容一致が確定する。
    pub truncated: bool,
}

/// キー関数でグループ化し、2 件以上の群だけを入力順で返す。
fn group_preserving_order<T, K, F>(items: Vec<T>, key_of: F) -> Vec<(K, Vec<T>)>
where
    K: std::hash::Hash + Eq + Clone,
    F: Fn(&T) -> K,
{
    // キー → `buckets` 内の位置。`buckets` 側で順序を保ち、`HashMap` は引きにだけ使う
    // （`HashMap` の走査順は不定なので、そこから順序を作ってはいけない）。
    let mut index: HashMap<K, usize> = HashMap::new();
    let mut buckets: Vec<(K, Vec<T>)> = Vec::new();
    for item in items {
        let key = key_of(&item);
        match index.get(&key) {
            Some(&at) => buckets[at].1.push(item),
            None => {
                index.insert(key.clone(), buckets.len());
                buckets.push((key, vec![item]));
            }
        }
    }
    buckets.retain(|(_, items)| items.len() > 1);
    buckets
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(name: &str, size: u64) -> DuplicateCandidate {
        DuplicateCandidate {
            path: PathBuf::from(format!(r"C:\work\{name}")),
            name: name.to_string(),
            size,
            location: String::new(),
            source: 0,
            is_reference: false,
        }
    }

    fn names(items: &[DuplicateCandidate]) -> Vec<&str> {
        items.iter().map(|c| c.name.as_str()).collect()
    }

    /// 単独サイズは 1 バイトも読まずに落ちる。段階比較の一番効く部分。
    #[test]
    fn size_groups_drop_singletons() {
        let groups = group_by_size(vec![
            candidate("a.txt", 10),
            candidate("b.txt", 20),
            candidate("c.txt", 10),
        ]);
        assert_eq!(groups.len(), 1, "サイズ 20 の単独は落ちるべき: {groups:?}");
        assert_eq!(groups[0].0, 10);
        assert_eq!(names(&groups[0].1), ["a.txt", "c.txt"]);
    }

    /// 0 バイトどうしも重複として扱う（読む量はゼロ）。
    #[test]
    fn zero_byte_files_are_grouped() {
        let groups = group_by_size(vec![candidate("x", 0), candidate("y", 0)]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, 0);
    }

    /// 群の順序も群内の順序も入力順。**同じフォルダーを 2 回調べたら同じ画面になる**ことの担保で、
    /// `HashMap` の走査順をそのまま結果にすると崩れる。
    #[test]
    fn grouping_preserves_input_order() {
        let groups = group_by_size(vec![
            candidate("first", 30),
            candidate("second", 10),
            candidate("third", 30),
            candidate("fourth", 10),
        ]);
        assert_eq!(
            groups.iter().map(|(size, _)| *size).collect::<Vec<_>>(),
            vec![30, 10],
            "先に現れたサイズの群が先に来るべき"
        );
        assert_eq!(names(&groups[0].1), ["first", "third"]);
        assert_eq!(names(&groups[1].1), ["second", "fourth"]);
    }

    /// 打ち切った先頭ハッシュと読み切った全体ハッシュは、値が同じでも別の群になる。
    ///
    /// 同一視すると「先頭 64 KiB が同じ」を「内容が同じ」として報告してしまう。両者が同値に
    /// なるのは実際に起こりうる——サイズが陳腐化していて、同じサイズ群に長短が混ざった場合。
    #[test]
    fn truncated_and_complete_hashes_are_never_the_same_group() {
        let hex = "abc123";
        let groups = group_by_hash(vec![
            (
                candidate("head-only", 1_000_000),
                HashKey {
                    hex: hex.into(),
                    truncated: true,
                },
            ),
            (
                candidate("read-whole", 100),
                HashKey {
                    hex: hex.into(),
                    truncated: false,
                },
            ),
        ]);
        assert!(
            groups.is_empty(),
            "打ち切りの別は群を分けるべき（分けた結果どちらも単独になる）: {groups:?}"
        );
    }

    /// 同じ打ち切り状態で値が一致すれば同じ群。
    #[test]
    fn hash_groups_collect_equal_digests() {
        let key = |hex: &str| HashKey {
            hex: hex.into(),
            truncated: false,
        };
        let groups = group_by_hash(vec![
            (candidate("a", 1), key("aa")),
            (candidate("b", 1), key("bb")),
            (candidate("c", 1), key("aa")),
        ]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, key("aa"));
        assert_eq!(names(&groups[0].1), ["a", "c"]);
    }

    /// 1 件だけ残して消したときに空く量は「サイズ ×（件数 - 1）」。
    #[test]
    fn reclaimable_bytes_keeps_one_copy() {
        let group = DuplicateGroup {
            files: vec![
                candidate("a", 100),
                candidate("b", 100),
                candidate("c", 100),
            ],
            size: 100,
            hex: "x".into(),
        };
        assert_eq!(group.reclaimable_bytes(), 200);

        let scan = DuplicateScan {
            groups: vec![group],
            ..Default::default()
        };
        assert_eq!(scan.total_reclaimable_bytes(), 200);
    }

    /// 基準を含む群は基準をすべて残すので、空くのは非基準の件数ぶん（PR#2566 レビュー P3）。
    /// 独立した基準 2 件＋複製 1 件なら、回収できるのは複製 1 件だけ。
    #[test]
    fn reclaimable_bytes_keeps_every_reference() {
        let reference = |name: &str| DuplicateCandidate {
            is_reference: true,
            ..candidate(name, 100)
        };
        let group = DuplicateGroup {
            files: vec![reference("r1"), reference("r2"), candidate("copy", 100)],
            size: 100,
            hex: "x".into(),
        };
        assert_eq!(group.reclaimable_bytes(), 100);
    }

    /// 「重複はありません」と言い切れるのは、読めなかったものが 1 つも無いときだけ。
    ///
    /// 読めなかった対象は**重複でないことを確かめられていない**ので、言い切りは誤情報になる
    /// （#643 の「未検証を不一致に数えない」と同じ判断）。
    #[test]
    fn empty_result_is_conclusive_only_without_unreadable() {
        assert!(DuplicateScan::default().is_conclusively_empty());
        assert!(
            !DuplicateScan {
                unreadable_dirs: 1,
                ..Default::default()
            }
            .is_conclusively_empty()
        );
        assert!(
            !DuplicateScan {
                unreadable_files: 1,
                ..Default::default()
            }
            .is_conclusively_empty()
        );
    }

    /// 基準モードでは基準と非基準の両方を含む群だけを残す（全重複モードは 2 件以上）。
    #[test]
    fn keep_group_in_reference_mode_needs_reference_and_copy() {
        let reference = |name: &str| DuplicateCandidate {
            is_reference: true,
            ..candidate(name, 1)
        };
        let plain = |name: &str| candidate(name, 1);

        assert!(keep_group(false, &[plain("a"), plain("b")]));
        assert!(!keep_group(false, &[plain("a")]));
        assert!(keep_group(true, &[reference("r"), plain("a")]));
        assert!(
            !keep_group(true, &[reference("r1"), reference("r2")]),
            "基準だけの群は残さない"
        );
        assert!(
            !keep_group(true, &[plain("a"), plain("b")]),
            "基準を含まない群は残さない"
        );
        assert!(!keep_group(true, &[reference("r")]));
    }

    /// 入れ子の起点で同じパスが 2 回現れても 1 件に畳み、最初のものを残す。
    #[test]
    fn dedup_by_path_removes_nested_root_overlap() {
        let mut first = candidate("a", 1);
        first.location = "X/sub".into();
        let mut second = candidate("a", 1);
        second.location = "X/sub".into();
        second.source = 1;
        let out = dedup_by_path(vec![first.clone(), candidate("b", 1), second]);
        assert_eq!(names(&out), ["a", "b"]);
        assert_eq!(out[0], first, "先勝ちで入力順を保つ");
    }
}
