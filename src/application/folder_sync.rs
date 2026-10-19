//! フォルダー同期（#940）。2 ペインの左右フォルダーを再帰的に突き合わせ、差分を転送する。
//!
//! 判定そのものは [`folder_compare`](crate::application::folder_compare) を使う（#861 と共用）。
//! ここが足すのは「再帰」と「差分をどう転送へ落とすか」の 2 つで、Win32 にも FS にも依存しない。
//!
//! 走査（[`classify_level`]）と計画（[`SyncPlan::from_scan`]）を分けてあるのが要点で、
//! **走査結果はモード非依存**にしてある。プレビュー画面でミラー / 更新を切り替えても
//! 再走査は要らず、同じ [`SyncScan`] から計画を組み直すだけで済む。走査が 1 回きりなら
//! 「プレビューに出したものがそのまま実行される」という受け入れ基準が構造として保たれる
//! （2 回走査すると、その間にフォルダーが変わったときプレビューと実行がずれる）。
//!
//! 実際の列挙（`list_directory`）は [`SyncScanJob`] が担う。
//!
//! ジャンクション等の不透明な reparse point は左右どちらの側でも中へ降りない。左の実ディレクトリ
//! と組になった右のリンクも同じで（#2732）、降りるとミラーがリンク先——同期先の外——の
//! ファイルを消したり書き込んだりする。除外した件数は [`SyncScan::skipped_links`] に出す。
//!
//! # 判定のオプションと行ごとの上書き（#1383）
//!
//! - [`SyncOptions::ignore_date`] は**計画の段**（[`SyncPlan::build`]）で効く。走査し直さず
//!   プレビュー上で切り替えられる。
//! - [`SyncOptions::compare_content`] は**走査の段**で効く（同サイズの組の読み取りを伴う）。
//!   日付が同じでも中身が違いうるので、[`classify_level`] は両側に在る同種別のファイルを
//!   同一でも出し、[`resolve_content`] が内容比較の結果で「一致」の行を外す。したがって
//!   「内容一致」を表す値は持たない（外れた行がそれ）。読めなかった組は違うと倒さない。
//! - 行ごとの上書き（[`SyncOverrides`]）のキーは `(相対パス, 左に在るか)`。index でなく
//!   相対パスで持つのは、再走査をまたいで引き継ぐため。種別違いでは同じ相対パスの行が
//!   左側・右側の 2 本立つので、左に在るかで分ける。
//!
//! [`SyncScanJob`]: crate::application::job_manager::jobs::SyncScanJob

use std::collections::{HashMap, HashSet};

use crate::application::folder_compare::{
    ContentComparePair, ContentCompareResult, FolderIndex, ItemDiff,
};
use crate::domain::file_system::{FileItem, FileType, NameEquivalence};
use crate::domain::timestamp_tolerance::TimestampTolerance;
use crate::domain::virtual_path::VirtualPath;

/// 同期モード。どちらも「左（アクティブペイン）を正」として右を近づける片方向で、
/// 双方向（削除の伝播に前回状態の記録が要る）は将来スコープ。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum SyncMode {
    /// 更新: 右に無いもの・左が新しいもの・サイズが違うものをコピーする。削除はしない。
    ///
    /// 既定にしてあるのは、取り消しの効かない削除を伴わないため。ミラーは明示的に選ばせる。
    #[default]
    Update,
    /// ミラー: 右を左と同じ状態にする。更新の対象に加えて「右の方が新しい」ファイルも左で
    /// 上書きし、左に無い項目は右から削除する。
    Mirror,
}

/// 判定のオプション（#1383）。セッション内でだけ覚える（呼び出し側の責務）。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncOptions {
    /// 日付を無視（サイズ・内容だけで比べる）。計画の段で効く（再走査不要）。
    pub ignore_date: bool,
    /// 同サイズのファイル組の内容まで比べる。走査の段で効く（読み取りを伴う）。
    pub compare_content: bool,
}

/// 内容比較の結果（#1383）。
///
/// 「一致」は持たない: 内容一致の行は [`resolve_content`] が走査結果から外す。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ContentVerdict {
    /// 内容を比べていない（比較しなかった・読めなかった・サイズ違い等）。日付で判定する。
    #[default]
    NotCompared,
    /// 同サイズだが内容が違う。
    Differs,
}

/// 転送の向き。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum SyncDirection {
    /// 左 → 右（既定）。
    #[default]
    ToTarget,
    /// 右 → 左（行ごとの方向変更）。
    ToSource,
}

/// プレビューで利用者が行ごとに選んだ操作（#1383）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SyncChoice {
    /// 左を正として右へ（左のみ・差分はコピー、右のみは削除）。
    Forward,
    /// 右の内容を左へコピーする。
    Reverse,
    /// この行は何もしない。
    Skip,
}

/// 行ごとの上書き。キーは `(relative, source.is_some())`。
///
/// 種別違いでは同じ `relative` の行が左側・右側の 2 本立つので、bool で分ける。index でなく
/// 相対パスで持つのは再走査をまたいで引き継ぐため。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncOverrides(HashMap<(String, bool), SyncChoice>);

impl SyncOverrides {
    /// `entry` に対する上書き。無ければ `None`。
    pub fn get(&self, entry: &SyncEntry) -> Option<SyncChoice> {
        self.0.get(&entry.key()).copied()
    }

    /// `entry` の上書きを設定する。
    pub fn set(&mut self, entry: &SyncEntry, choice: SyncChoice) {
        self.0.insert(entry.key(), choice);
    }

    /// `entry` の上書きを外して既定へ戻す。
    pub fn clear(&mut self, entry: &SyncEntry) {
        self.0.remove(&entry.key());
    }

    /// 上書きが 1 件も無いか。
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// 1 行が実行時にどうなるか（プレビュー表示と計画の単一ソース）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RowAction {
    /// コピー。`overwrite` は宛先に既に同種別の相手が在るか。
    Copy {
        direction: SyncDirection,
        overwrite: bool,
    },
    /// 右側を削除する。
    Delete,
    /// 何もしない。
    Nothing,
}

/// 行が差分になった理由（表示用）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RowReason {
    SourceOnly,
    TargetOnly,
    ContentDiffers,
    SizeDiffers,
    SourceNewer,
    TargetNewer,
    /// 差分は無い（内容比較を経たが日付等も同じ、など）。
    Same,
}

/// 走査で見つかった 1 件の差分。モード非依存で、どちらのモードでも同じものが並ぶ。
///
/// 差分が無い項目（両側に在って同一）は含めない。プレビューは「これから起きること」の
/// 一覧であって、フォルダーの内容一覧ではないため。ただし内容比較（#1383）を伴う走査では
/// 同一に見えるファイル組も出し、[`resolve_content`] が一致を確かめて外す。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncEntry {
    /// 起点からの相対パス（表示用。区切りは `/`）。
    pub relative: String,
    /// ディレクトリか。丸ごとコピー / 丸ごと削除の対象になる。
    pub is_dir: bool,
    /// ファイルサイズ（左に在れば左、右だけなら右）。ディレクトリは 0。
    pub size: u64,
    /// 左の実パス。右にしか無い項目では `None`。
    pub source: Option<VirtualPath>,
    /// 右で突き合わされた同種別の相手の実パス。相手が居ない・種別違いなら `None`。
    pub target: Option<VirtualPath>,
    /// 右側の親ディレクトリ（＝ `source` のコピー先）。
    pub target_parent: VirtualPath,
    /// 左から見た差分。`source` が `None`（右にしか無い）のときは既定値。
    pub diff: ItemDiff,
    /// 左側の親ディレクトリ（逆向きコピーの宛先）。左パスの `parent()` から導かない
    /// （ID ベースの FS ではパスから親を導けない）。
    pub source_parent: VirtualPath,
    /// 右の相手のサイズ（右にしか無いなら右のサイズ。相手が居ない・ディレクトリなら 0）。
    /// 逆向きコピーの表示用。
    pub target_size: u64,
    /// 同名の相手が居るが種別が違う（左ファイル × 右ディレクトリ等）。
    pub kind_mismatch: bool,
    /// 右の相手が不透明な reparse point（シンボリックリンク等）。
    ///
    /// 右のみの行では reparse point を同期対象から外しているが、左の実体と組になった右の
    /// リンクは相手として残る。← や内容比較でリンク（の先）を読みに行かないよう、ここで
    /// 印を付けて [`can_reverse`](Self::can_reverse) と内容比較の対象から外す（#1383）。
    pub target_is_link: bool,
    /// 内容比較の結果。
    pub content: ContentVerdict,
}

impl SyncEntry {
    /// 上書きのキー（[`SyncOverrides`]）。
    pub fn key(&self) -> (String, bool) {
        (self.relative.clone(), self.source.is_some())
    }

    /// 差分になった理由（表示用）。
    pub fn reason(&self) -> RowReason {
        if self.source.is_none() {
            RowReason::TargetOnly
        } else if self.diff.missing {
            RowReason::SourceOnly
        } else if self.content == ContentVerdict::Differs {
            RowReason::ContentDiffers
        } else if self.diff.size_differs {
            RowReason::SizeDiffers
        } else if self.diff.newer {
            RowReason::SourceNewer
        } else if self.diff.older {
            RowReason::TargetNewer
        } else {
            RowReason::Same
        }
    }

    /// 右 → 左へ向きを変えられるか。相手（右の同種別）が居る行と右のみの行は可。
    /// 左にしか無い行は逆向き＝左の削除になるので不可、種別違いと右がリンクの行も不可。
    /// 左（同期元）へ書けるかはここでは見ない（FS を知らない層。プレビューが
    /// `source_writable` で塞ぐ）。
    pub fn can_reverse(&self) -> bool {
        self.target.is_some() && !self.kind_mismatch && !self.target_is_link
    }
}

/// 走査結果全体。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncScan {
    pub entries: Vec<SyncEntry>,
    /// 同期対象から外した reparse point（ジャンクション / シンボリックリンク）の件数。
    ///
    /// 黙って飛ばすと「同期したのに中身が違う」に見えるため、プレビューに件数を出して
    /// 気付けるようにする。
    pub skipped_links: usize,
    /// 列挙に失敗して走査できなかったフォルダーの件数（アクセス拒否・一時的な通信障害など）。
    ///
    /// その枝は左右どちらの差分にも入らない（＝コピーも削除も起きない）が、**プレビューは
    /// その分だけ不完全**になる。0 件でない限り必ず提示する。黙っていると、差分が他に無い
    /// ときに「差分はありません」と出て、読めなかった枝ごと同期済みだと誤解させる。
    pub unreadable: usize,
    /// 内容比較を経た走査か（[`resolve_content`] が立てる）。
    pub compared_content: bool,
    /// 内容比較で読めなかったファイル組の数。その組は違うと倒さず、日付で判定する。
    pub unreadable_files: usize,
}

/// 1 階層を突き合わせた結果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LevelOutcome {
    /// この階層で確定した差分。
    pub entries: Vec<SyncEntry>,
    /// 両側に在るディレクトリの対（`(左, 右, 相対パス)`）。走査側が次に降りる先。
    pub descend: Vec<(VirtualPath, VirtualPath, String)>,
    /// この階層で除外した reparse point の件数。
    pub skipped_links: usize,
}

/// 同期元と同期先が同じ場所、または一方が他方の配下か。
///
/// **重なったまま同期してはならない。** 例えば元 `C:\root\src` / 先 `C:\root` のミラーでは、
/// 先の一覧にある `src` が「右にしか無い」と分類され、実行は削除を先に流すので**同期元
/// そのものをごみ箱へ送ってから**コピーしようとする。逆向き（元 `C:\root` / 先
/// `C:\root\src`）でも、宛先を自分自身の配下へ複製する計画になる。
///
/// 判定は FS 上のパスで行い、名前の同一性は [`NameEquivalence::key`] に委ねる（#970 の規約）。
/// 呼び出し側は**同一 FS のときだけ**この判定を使うこと。別 FS なら文字列が一致しても
/// 別の場所であり、重なりは起こらない。
pub fn paths_overlap(source: &VirtualPath, target: &VirtualPath, case: NameEquivalence) -> bool {
    let source = case.key(&source.to_fs_path());
    let target = case.key(&target.to_fs_path());
    is_within(&source, &target) || is_within(&target, &source)
}

/// `inner` が `outer` 自身か、その配下か。
///
/// 末尾の区切りは落としてから比較する。落とさないと、ドライブ直下（`C:/`）を `outer` に
/// したとき `C:/src` の残りが `/` で始まらず、配下と判定できない。逆に境界を見ないと
/// `C:/root` と `C:/rootx` を親子と誤判定する。
fn is_within(inner: &str, outer: &str) -> bool {
    let outer = outer.trim_end_matches('/');
    let inner = inner.trim_end_matches('/');
    inner == outer || (inner.starts_with(outer) && inner[outer.len()..].starts_with('/'))
}

/// 1 階層分の左右一覧を突き合わせる。
///
/// 両側に在るディレクトリはこの階層では差分にせず [`LevelOutcome::descend`] へ回す
/// （中身の差分だけを見たいため）。片側にしか無いディレクトリは中へ降りず 1 件の差分として
/// 出す（丸ごとコピー / 丸ごと削除の方が往復も少なく、プレビューも読みやすい）。
///
/// `compare_content`（#1383）が真なら、両側に在る同種別のファイルを同一でも捨てずに出す
/// （日付が同じでも中身が違いうる。一致の行は [`resolve_content`] が外す）。
#[allow(clippy::too_many_arguments)]
pub fn classify_level(
    source_dir: &VirtualPath,
    target_dir: &VirtualPath,
    relative_prefix: &str,
    source_items: &[FileItem],
    target_items: &[FileItem],
    case: NameEquivalence,
    tolerance: TimestampTolerance,
    compare_content: bool,
) -> LevelOutcome {
    let source_index = index_of(source_items, case, tolerance);
    let target_index = index_of(target_items, case, tolerance);
    let mut out = LevelOutcome::default();
    // 右の相手そのものの引き（実名で引く。`Counterpart` はサイズも reparse の別も持たない）。
    let target_by_name: HashMap<&str, &FileItem> =
        target_items.iter().map(|i| (i.name.as_str(), i)).collect();

    for item in source_items {
        if item.file_type == FileType::ParentDir {
            continue;
        }
        // リンク等の reparse point は左右どちらの側でも同期対象から外す（中身を透過的に読める
        // tag——重複除去など——は実体なので同期する。#2402）。ジャンクションを辿ると
        // junction cycle で走査が終わらず、辿らずにコピーすると実体が複製されて元の
        // フォルダーより肥大するため、どちらも「同期しない」が安全側。
        if item.is_opaque_reparse_point() {
            out.skipped_links += 1;
            continue;
        }
        let is_dir = item.file_type.is_dir();
        let diff = target_index.diff_of(item);
        // 種別違い（左がファイル・右がディレクトリ等）は相手として扱わない。`diff_of` も
        // これを `missing` と判定するので、左はコピー対象・右は「右のみ」として別々に立つ。
        let raw_counterpart = target_index.counterpart_of(&item.name);
        let kind_mismatch = raw_counterpart.is_some_and(|c| c.is_dir != is_dir);
        let counterpart = raw_counterpart.filter(|c| c.is_dir == is_dir);
        let child_source = child_of(source_dir, item);
        let relative = join_relative(relative_prefix, &item.name);

        if is_dir && let Some(c) = counterpart {
            // 右の相手がジャンクション等の不透明な reparse point なら降りない（#2732）。
            // 降りるとリンク先の中身が差分に並び、ミラーがリンク先（同期先の外）のファイルを
            // 消したり書き込んだりする。件数は下の右側のループが `skipped_links` に数えるので
            // ここでは足さない（足すと二重に数える）。
            if target_by_name
                .get(c.name)
                .is_some_and(|t| t.is_opaque_reparse_point())
            {
                continue;
            }
            // 両側に在るディレクトリ。中身を見に行く。
            out.descend.push((
                child_source,
                target_dir.child_for_listing_item(&c.path.to_string_lossy(), c.name),
                relative,
            ));
            continue;
        }
        // 両側に在って同一のファイルは転送する理由が無い。ただし内容比較では、日付が同じでも
        // 中身が違いうるので捨てずに出す（一致の行は `resolve_content` が外す）。
        if diff.is_identical() && !(compare_content && !is_dir && counterpart.is_some()) {
            continue;
        }
        out.entries.push(SyncEntry {
            relative,
            is_dir,
            size: item.size,
            source: Some(child_source),
            target: counterpart
                .map(|c| target_dir.child_for_listing_item(&c.path.to_string_lossy(), c.name)),
            target_parent: target_dir.clone(),
            diff,
            source_parent: source_dir.clone(),
            target_size: counterpart
                .filter(|c| !c.is_dir)
                .and_then(|c| target_by_name.get(c.name))
                .map_or(0, |t| t.size),
            kind_mismatch,
            target_is_link: counterpart
                .and_then(|c| target_by_name.get(c.name))
                .is_some_and(|t| t.is_opaque_reparse_point()),
            content: ContentVerdict::NotCompared,
        });
    }

    for item in target_items {
        if item.file_type == FileType::ParentDir {
            continue;
        }
        // 中身を透過的に読める tag（重複除去など）は実体なので「右のみ」にも数える（#2402）。
        if item.is_opaque_reparse_point() {
            out.skipped_links += 1;
            continue;
        }
        // 左に同名（同種別）が居ないものだけが「右のみ」。種別違いも `missing` になるため、
        // 左のファイルと右のディレクトリは削除 1 件 + コピー 1 件へ分かれる。
        if !source_index.diff_of(item).missing {
            continue;
        }
        out.entries.push(SyncEntry {
            relative: join_relative(relative_prefix, &item.name),
            is_dir: item.file_type.is_dir(),
            size: item.size,
            source: None,
            target: Some(child_of(target_dir, item)),
            target_parent: target_dir.clone(),
            diff: ItemDiff::default(),
            source_parent: source_dir.clone(),
            target_size: item.size,
            kind_mismatch: source_index.counterpart_of(&item.name).is_some(),
            // 右のみの行に不透明な reparse point は来ない（上で `skipped_links` へ数えた）。
            target_is_link: false,
            content: ContentVerdict::NotCompared,
        });
    }
    out
}

/// 内容比較の対象にする行か（両側に在る同種別・同サイズのファイル）。
fn is_content_candidate(entry: &SyncEntry) -> bool {
    entry.source.is_some()
        && entry.target.is_some()
        && !entry.is_dir
        && !entry.kind_mismatch
        && !entry.target_is_link
        && !entry.diff.missing
        && !entry.diff.size_differs
}

/// 内容比較ジョブへ渡す組（#1383）。同サイズのファイル組だけ。
pub fn content_pairs(scan: &SyncScan) -> Vec<ContentComparePair> {
    scan.entries
        .iter()
        .filter(|e| is_content_candidate(e))
        .filter_map(|e| {
            Some(ContentComparePair {
                name: e.relative.clone(),
                own_path: e.source.as_ref()?.to_fs_path(),
                other_path: e.target.as_ref()?.to_fs_path(),
                size: e.size,
            })
        })
        .collect()
}

/// 内容比較の結果を走査結果へ反映する（#1383）。
///
/// 対象は [`content_pairs`] と同じ行。結果に「一致」とある行は外し、読めなかった行は
/// 違うと倒さない（日付でも同一なら外し、そうでなければ日付判定のまま残す）。
/// どちらにも無い行は内容が違うと確かめられたので [`ContentVerdict::Differs`]。
pub fn resolve_content(scan: &mut SyncScan, result: &ContentCompareResult) {
    let equal: HashSet<&std::path::PathBuf> = result.equal.iter().collect();
    let unreadable: HashSet<&std::path::PathBuf> = result.unreadable.iter().collect();
    let mut unreadable_files = 0;
    scan.entries.retain_mut(|entry| {
        if !is_content_candidate(entry) {
            return true;
        }
        let Some(own_path) = entry.source.as_ref().map(|s| s.to_fs_path()) else {
            return true;
        };
        if equal.contains(&own_path) {
            return false;
        }
        if unreadable.contains(&own_path) {
            unreadable_files += 1;
            return !entry.diff.is_identical();
        }
        entry.content = ContentVerdict::Differs;
        true
    });
    scan.unreadable_files += unreadable_files;
    scan.compared_content = true;
}

fn index_of(
    items: &[FileItem],
    case: NameEquivalence,
    tolerance: TimestampTolerance,
) -> FolderIndex {
    let mut index = FolderIndex::new(case, tolerance);
    for item in items {
        index.add(item);
    }
    index
}

/// 一覧の 1 項目から子パスを導く。ダブルクリック・ナビゲートと同一の導出規則を通す。
fn child_of(dir: &VirtualPath, item: &FileItem) -> VirtualPath {
    dir.child_for_listing_item(&item.path.to_string_lossy(), &item.name)
}

/// 表示用の相対パスを 1 段伸ばす。区切りは FS に依らず `/` に統一する。
fn join_relative(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

/// コピー 1 件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncCopy {
    /// コピー元の実パス（`direction` が `ToTarget` なら左、`ToSource` なら右）。
    pub source: VirtualPath,
    /// コピー先ディレクトリ（`ToTarget` なら右側の親、`ToSource` なら左側の親）。
    pub dest_dir: VirtualPath,
    pub relative: String,
    pub is_dir: bool,
    pub size: u64,
    /// 宛先側に既に同名（同種別）が在り、上書きになるか。プレビューの表示と事前承認の
    /// 振り分けに使う。
    pub overwrite: bool,
    /// 転送の向き。`ToSource` のとき `source` は右、`dest_dir` は左の親（#1383）。
    pub direction: SyncDirection,
}

/// 削除 1 件（ミラーのみ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncDelete {
    /// 削除する右側の実パス。
    pub target: VirtualPath,
    pub relative: String,
    pub is_dir: bool,
}

/// 実行する内容。プレビューに出すものと実行するものが同一であることを型で担保する。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncPlan {
    /// このプランを組んだモード。
    ///
    /// 実行そのものには要らない（プランは既にモードを織り込んだ結果）が、プレビューで
    /// 最後に選ばれたモードを呼び出し側が次回の初期値として覚えるために持たせる。
    pub mode: SyncMode,
    /// このプランを組んだ判定オプション（#1383）。`mode` と同じ理由で覚える。
    pub options: SyncOptions,
    /// 削除。ミラーで「右にしか無い」項目。
    pub deletes: Vec<SyncDelete>,
    /// コピー。
    pub copies: Vec<SyncCopy>,
}

impl SyncPlan {
    /// 走査結果とモードから実行内容を組み立てる（オプション・上書きなし）。
    ///
    /// 走査をやり直さないため、プレビューでのモード切り替えはこの関数を引き直すだけで済む。
    pub fn from_scan(scan: &SyncScan, mode: SyncMode) -> Self {
        Self::build(
            scan,
            mode,
            SyncOptions::default(),
            &SyncOverrides::default(),
        )
    }

    /// 走査結果・モード・オプション・行ごとの上書きから実行内容を組み立てる（#1383）。
    ///
    /// 各行の扱いは [`row_action`] が決める（プレビューの表示と同じ関数）。走査順に並べる。
    pub fn build(
        scan: &SyncScan,
        mode: SyncMode,
        options: SyncOptions,
        overrides: &SyncOverrides,
    ) -> Self {
        let mut plan = Self {
            mode,
            options,
            ..Self::default()
        };
        for entry in &scan.entries {
            match row_action(entry, mode, options, overrides) {
                RowAction::Nothing => {}
                RowAction::Delete => {
                    let Some(target) = &entry.target else {
                        continue;
                    };
                    plan.deletes.push(SyncDelete {
                        target: target.clone(),
                        relative: entry.relative.clone(),
                        is_dir: entry.is_dir,
                    });
                }
                RowAction::Copy {
                    direction,
                    overwrite,
                } => {
                    let copy = match direction {
                        SyncDirection::ToTarget => entry.source.as_ref().map(|source| SyncCopy {
                            source: source.clone(),
                            dest_dir: entry.target_parent.clone(),
                            relative: entry.relative.clone(),
                            is_dir: entry.is_dir,
                            size: entry.size,
                            overwrite,
                            direction,
                        }),
                        SyncDirection::ToSource => entry.target.as_ref().map(|target| SyncCopy {
                            source: target.clone(),
                            dest_dir: entry.source_parent.clone(),
                            relative: entry.relative.clone(),
                            is_dir: entry.is_dir,
                            size: entry.target_size,
                            overwrite,
                            direction,
                        }),
                    };
                    plan.copies.extend(copy);
                }
            }
        }
        plan
    }

    /// 実行する総件数（進捗の分母）。
    pub fn total(&self) -> usize {
        self.deletes.len() + self.copies.len()
    }

    /// 実行すべきものが 1 件も無いか。
    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

/// 1 行が実行時にどうなるか。上書きがあれば優先し、無ければモードの既定に従う。
///
/// 逆向き（Reverse）が許されない行（左のみ・種別違い）では上書きを無視して既定へ戻す。
/// 順向き（Forward）は右のみの行を更新モードでも削除する——利用者が明示したため。
pub fn row_action(
    entry: &SyncEntry,
    mode: SyncMode,
    options: SyncOptions,
    overrides: &SyncOverrides,
) -> RowAction {
    match overrides.get(entry) {
        Some(SyncChoice::Skip) => return RowAction::Nothing,
        Some(SyncChoice::Forward) => {
            return match (&entry.source, &entry.target) {
                (Some(_), target) => RowAction::Copy {
                    direction: SyncDirection::ToTarget,
                    overwrite: target.is_some(),
                },
                (None, Some(_)) => RowAction::Delete,
                (None, None) => RowAction::Nothing,
            };
        }
        Some(SyncChoice::Reverse) if entry.can_reverse() => {
            return RowAction::Copy {
                direction: SyncDirection::ToSource,
                overwrite: entry.source.is_some(),
            };
        }
        _ => {}
    }
    match (&entry.source, &entry.target) {
        (Some(_), target) => {
            if should_transfer(entry, mode, options) {
                RowAction::Copy {
                    direction: SyncDirection::ToTarget,
                    overwrite: target.is_some(),
                }
            } else {
                RowAction::Nothing
            }
        }
        (None, Some(_)) if mode == SyncMode::Mirror => RowAction::Delete,
        (None, _) => RowAction::Nothing,
    }
}

/// 左の項目を右へ転送すべきか。
///
/// ミラーだけが `older`（右の方が新しい）を含める。右を左の複製にするのが目的なので、
/// 右で加えられた変更は上書きされる。更新モードは逆に、右の新しい版を守るためこれを除く。
/// 内容が違うと確かめられた行（#1383）も同じ扱いで、更新モードは右が新しければ守る
/// （日付を無視するときは守らない）。日付を無視するときは新旧だけの差を転送しない。
fn should_transfer(entry: &SyncEntry, mode: SyncMode, options: SyncOptions) -> bool {
    let diff = entry.diff;
    if diff.missing || diff.size_differs {
        return true;
    }
    if entry.content == ContentVerdict::Differs {
        return match mode {
            SyncMode::Update => options.ignore_date || !diff.older,
            SyncMode::Mirror => true,
        };
    }
    if options.ignore_date {
        return false;
    }
    match mode {
        SyncMode::Update => diff.newer,
        SyncMode::Mirror => diff.newer || diff.older,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    const REPARSE: u32 = 0x0000_0400;

    fn file(name: &str, size: u64, mtime_secs: u64) -> FileItem {
        item(name, FileType::File, size, mtime_secs, 0)
    }

    fn dir(name: &str) -> FileItem {
        item(name, FileType::Directory, 0, 100, 0)
    }

    fn item(name: &str, file_type: FileType, size: u64, mtime_secs: u64, attrs: u32) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            file_type,
            size,
            Some(UNIX_EPOCH + Duration::from_secs(mtime_secs)),
            attrs,
        )
    }

    /// 一覧の `path` は列挙が返す絶対パスに合わせる（`child_for_listing_item` が
    /// 絶対パスをそのまま採るため、この形でないと実際の導出と食い違う）。
    fn under(dir: &str, mut items: Vec<FileItem>) -> Vec<FileItem> {
        for item in &mut items {
            item.path = PathBuf::from(dir).join(&item.name);
        }
        items
    }

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
    }

    fn left() -> VirtualPath {
        vpath(r"C:\src")
    }

    fn right() -> VirtualPath {
        vpath(r"D:\dst")
    }

    fn classify(source: Vec<FileItem>, target: Vec<FileItem>) -> LevelOutcome {
        classify_with(source, target, TimestampTolerance::default())
    }

    fn classify_with(
        source: Vec<FileItem>,
        target: Vec<FileItem>,
        tolerance: TimestampTolerance,
    ) -> LevelOutcome {
        classify_level(
            &left(),
            &right(),
            "",
            &under(r"C:\src", source),
            &under(r"D:\dst", target),
            NameEquivalence::IgnoreCase,
            tolerance,
            false,
        )
    }

    fn scan(source: Vec<FileItem>, target: Vec<FileItem>) -> SyncScan {
        let out = classify(source, target);
        SyncScan {
            entries: out.entries,
            skipped_links: out.skipped_links,
            ..SyncScan::default()
        }
    }

    #[test]
    fn overlapping_roots_are_detected_in_both_directions() {
        // 元が先の配下（元 C:\root\src / 先 C:\root）だと、ミラーは先の一覧にある `src` を
        // 「右のみ」として消しにかかる＝同期元が消える。逆向きも自分自身の配下への複製になる。
        let outer = vpath(r"C:\root");
        let inner = vpath(r"C:\root\src");
        for case in [NameEquivalence::IgnoreCase, NameEquivalence::Exact] {
            assert!(paths_overlap(&inner, &outer, case), "case={case:?}");
            assert!(paths_overlap(&outer, &inner, case), "case={case:?}");
            assert!(paths_overlap(&outer, &outer, case), "同一も重なり");
        }
    }

    #[test]
    fn sibling_roots_do_not_overlap() {
        // 名前が接頭辞になっているだけの兄弟を親子と誤判定しない。
        let case = NameEquivalence::IgnoreCase;
        assert!(!paths_overlap(
            &vpath(r"C:\root"),
            &vpath(r"C:\rootx"),
            case
        ));
        assert!(!paths_overlap(
            &vpath(r"C:\a\src"),
            &vpath(r"C:\b\dst"),
            case
        ));
    }

    #[test]
    fn drive_root_contains_its_children() {
        // 末尾の区切りを落とさないと `C:\` の配下を配下と判定できない。
        let case = NameEquivalence::IgnoreCase;
        assert!(paths_overlap(&vpath(r"C:\src"), &vpath(r"C:\"), case));
    }

    #[test]
    fn overlap_follows_the_name_equivalence_rule() {
        // 大小を区別する FS では `SRC` と `src` は別フォルダー。区別しない FS では同じ。
        let upper = vpath(r"C:\root\SRC");
        let lower = vpath(r"C:\root\src");
        assert!(paths_overlap(&upper, &lower, NameEquivalence::IgnoreCase));
        assert!(!paths_overlap(&upper, &lower, NameEquivalence::Exact));
    }

    fn relatives(plan: &SyncPlan) -> (Vec<&str>, Vec<&str>) {
        (
            plan.copies.iter().map(|c| c.relative.as_str()).collect(),
            plan.deletes.iter().map(|d| d.relative.as_str()).collect(),
        )
    }

    #[test]
    fn identical_items_produce_no_entry() {
        // 差分の無い項目はプレビューに出さない（プレビュー＝これから起きること）。
        let out = classify(vec![file("a.txt", 10, 100)], vec![file("a.txt", 10, 100)]);
        assert!(out.entries.is_empty());
        assert!(out.descend.is_empty());
    }

    #[test]
    fn missing_and_newer_items_become_entries() {
        let out = classify(
            vec![file("new.txt", 10, 100), file("upd.txt", 10, 300)],
            vec![file("upd.txt", 10, 100)],
        );
        assert_eq!(out.entries.len(), 2);
        assert!(out.entries[0].diff.missing);
        assert!(out.entries[0].target.is_none());
        assert!(out.entries[1].diff.newer);
        assert_eq!(
            out.entries[1].target,
            Some(VirtualPath::from_physical(PathBuf::from(r"D:\dst\upd.txt")))
        );
    }

    #[test]
    fn common_directories_are_descended_instead_of_transferred() {
        // 両側に在るディレクトリは丸ごと運ばず中身を比べる。
        let out = classify(vec![dir("sub")], vec![dir("sub")]);
        assert!(out.entries.is_empty());
        assert_eq!(
            out.descend,
            vec![(
                VirtualPath::from_physical(PathBuf::from(r"C:\src\sub")),
                VirtualPath::from_physical(PathBuf::from(r"D:\dst\sub")),
                "sub".to_string()
            )]
        );
    }

    #[test]
    fn one_sided_directories_are_transferred_whole() {
        // 片側にしか無いディレクトリは降りずに 1 件で扱う。
        let out = classify(vec![dir("only-left")], vec![dir("only-right")]);
        assert!(out.descend.is_empty());
        assert_eq!(out.entries.len(), 2);
        assert!(out.entries[0].is_dir && out.entries[0].diff.missing);
        assert_eq!(out.entries[1].relative, "only-right");
        assert!(out.entries[1].source.is_none());
    }

    #[test]
    fn descend_uses_the_actual_name_on_the_target_side() {
        // 大小非区別でも降りる先は右の実表記。左の表記で組み立てると実在しないパスになる。
        let out = classify(vec![dir("Sub")], vec![dir("SUB")]);
        assert_eq!(
            out.descend[0].1,
            VirtualPath::from_physical(PathBuf::from(r"D:\dst\SUB"))
        );
    }

    #[test]
    fn relative_paths_accumulate_with_slash() {
        let out = classify_level(
            &VirtualPath::from_physical(PathBuf::from(r"C:\src\a")),
            &VirtualPath::from_physical(PathBuf::from(r"D:\dst\a")),
            "a",
            &under(r"C:\src\a", vec![file("b.txt", 1, 100)]),
            &[],
            NameEquivalence::IgnoreCase,
            TimestampTolerance::default(),
            false,
        );
        assert_eq!(out.entries[0].relative, "a/b.txt");
    }

    #[test]
    fn kind_mismatch_splits_into_delete_and_copy() {
        // 左がファイル・右が同名ディレクトリ。ミラーは右を消してから左を置く。
        let scan = scan(vec![file("data", 10, 100)], vec![dir("data")]);
        assert_eq!(scan.entries.len(), 2);
        let plan = SyncPlan::from_scan(&scan, SyncMode::Mirror);
        assert_eq!(relatives(&plan), (vec!["data"], vec!["data"]));
        // 同名ディレクトリは「同種別の相手」ではないので上書きではない。
        assert!(!plan.copies[0].overwrite);
    }

    #[test]
    fn reparse_points_are_skipped_on_both_sides() {
        let out = classify(
            vec![
                item("junction", FileType::Directory, 0, 100, REPARSE),
                file("a.txt", 10, 100),
            ],
            vec![item("link", FileType::File, 0, 100, REPARSE)],
        );
        assert_eq!(out.skipped_links, 2);
        assert_eq!(out.entries.len(), 1);
        assert_eq!(out.entries[0].relative, "a.txt");
    }

    /// 左の実ディレクトリと組になった右のジャンクションへは降りず、差分にも出さない（#2732）。
    ///
    /// 件数は右側のループが 1 回だけ数える。
    /// 落ちる条件: 両側ディレクトリの分岐で右の reparse を見ない（`descend` が 1 件になる）／
    /// その分岐でも `skipped_links` を足す（2 になる）。
    #[test]
    fn a_junction_on_the_target_side_is_not_descended() {
        let out = classify(
            vec![dir("sub")],
            vec![item("sub", FileType::Directory, 0, 100, REPARSE)],
        );
        assert!(out.descend.is_empty(), "{:?}", out.descend);
        assert!(out.entries.is_empty(), "{:?}", out.entries);
        assert_eq!(out.skipped_links, 1);

        // 逆向き（左がジャンクション・右が実ディレクトリ）も降りず、右の実体を「右のみ」に
        // しない（ミラーで消さない）。
        let reversed = classify(
            vec![item("sub", FileType::Directory, 0, 100, REPARSE)],
            vec![dir("sub")],
        );
        assert!(reversed.descend.is_empty(), "{:?}", reversed.descend);
        assert!(reversed.entries.is_empty(), "{:?}", reversed.entries);
        assert_eq!(reversed.skipped_links, 1);

        // 対照: 右が実ディレクトリなら降りる。
        let plain = classify(vec![dir("sub")], vec![dir("sub")]);
        assert_eq!(plain.descend.len(), 1);
        assert_eq!(plain.skipped_links, 0);
    }

    /// 重複除去ファイル（reparse だが中身を透過的に読める）。
    fn dedup_file(name: &str, size: u64) -> FileItem {
        item(name, FileType::File, size, 100, REPARSE | 0x20).with_reparse_tag(0x8000_0013)
    }

    /// 左だけにある重複除去ファイルはコピー対象になり、スキップ数に数えない（#2402）。
    ///
    /// 落ちる条件: source 側の判定を `is_reparse_point()` に戻す。
    #[test]
    fn a_dedup_file_only_on_the_left_is_a_copy_entry() {
        let out = classify(vec![dedup_file("d.bin", 10)], vec![]);
        assert_eq!(out.skipped_links, 0);
        assert_eq!(out.entries.len(), 1);
        assert_eq!(out.entries[0].relative, "d.bin");
        assert!(out.entries[0].source.is_some());
        assert!(out.entries[0].diff.missing);
    }

    /// 右だけにある重複除去ファイルは「右のみ」の項目になり、スキップ数に数えない（#2402）。
    ///
    /// 落ちる条件: target 側の判定を `is_reparse_point()` に戻す。
    #[test]
    fn a_dedup_file_only_on_the_right_is_a_right_only_entry() {
        let out = classify(vec![], vec![dedup_file("d.bin", 10)]);
        assert_eq!(out.skipped_links, 0);
        assert_eq!(out.entries.len(), 1);
        assert_eq!(out.entries[0].relative, "d.bin");
        assert!(out.entries[0].source.is_none());
    }

    /// 読めない tag（AppExecLink）は従来どおり両側でスキップ数に数える（#2402）。
    #[test]
    fn an_app_exec_link_is_still_skipped_on_both_sides() {
        let app_exec = |name: &str| {
            item(name, FileType::Symlink, 0, 100, REPARSE | 0x20).with_reparse_tag(0x8000_001B)
        };
        let out = classify(vec![app_exec("a.exe")], vec![app_exec("b.exe")]);
        assert_eq!(out.skipped_links, 2);
        assert!(out.entries.is_empty());
    }

    #[test]
    fn parent_dir_is_never_synced() {
        let parent = item("..", FileType::ParentDir, 0, 100, 0);
        let out = classify(vec![parent.clone()], vec![parent]);
        assert!(out.entries.is_empty());
        assert!(out.descend.is_empty());
    }

    /// 許容差は `classify_level` を素通りして索引まで届く（#1485）。
    ///
    /// 同期は比較マークと**同じ索引**を通るので、片方だけに設定が届かない配線でも
    /// `folder_compare` のテストは緑のまま——ここで受け取った値が判定を変えることを見る。
    #[test]
    fn the_tolerance_reaches_the_index_through_classify_level() {
        let source = vec![file("a.txt", 10, 101)];
        let target = vec![file("a.txt", 10, 100)];

        // 既定（2 秒）では 1 秒差は差分にならない。
        assert!(
            classify(source.clone(), target.clone()).entries.is_empty(),
            "既定の許容差で 1 秒差が差分になった"
        );
        // 厳密にすると同じ 1 秒差が「新しい」になる。
        let strict = classify_with(source, target, TimestampTolerance::STRICT);
        assert_eq!(strict.entries.len(), 1);
        assert!(strict.entries[0].diff.newer);
    }

    #[test]
    fn update_mode_copies_missing_newer_and_size_differences() {
        let scan = scan(
            vec![
                file("new.txt", 10, 100),
                file("newer.txt", 10, 300),
                file("resized.txt", 20, 100),
                file("same.txt", 10, 100),
            ],
            vec![
                file("newer.txt", 10, 100),
                file("resized.txt", 10, 100),
                file("same.txt", 10, 100),
            ],
        );
        let plan = SyncPlan::from_scan(&scan, SyncMode::Update);
        assert_eq!(
            relatives(&plan),
            (vec!["new.txt", "newer.txt", "resized.txt"], vec![])
        );
        assert!(!plan.copies[0].overwrite);
        assert!(plan.copies[1].overwrite);
    }

    #[test]
    fn update_mode_keeps_the_newer_copy_on_the_target_side() {
        // 右の方が新しく同サイズ。更新モードは右の変更を守るため触らない。
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("a.txt", 10, 300)]);
        assert!(scan.entries[0].diff.older);
        assert!(SyncPlan::from_scan(&scan, SyncMode::Update).is_empty());
    }

    #[test]
    fn mirror_mode_overwrites_the_newer_copy_on_the_target_side() {
        // 同じ走査結果でも、ミラーは右を左の複製にするため上書きする。
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("a.txt", 10, 300)]);
        let plan = SyncPlan::from_scan(&scan, SyncMode::Mirror);
        assert_eq!(relatives(&plan), (vec!["a.txt"], vec![]));
        assert!(plan.copies[0].overwrite);
    }

    #[test]
    fn mirror_mode_deletes_target_only_items() {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("gone.txt", 5, 100)]);
        let plan = SyncPlan::from_scan(&scan, SyncMode::Mirror);
        assert_eq!(relatives(&plan), (vec!["a.txt"], vec!["gone.txt"]));
        assert_eq!(
            plan.deletes[0].target,
            VirtualPath::from_physical(PathBuf::from(r"D:\dst\gone.txt"))
        );
    }

    #[test]
    fn update_mode_never_deletes() {
        let scan = scan(vec![], vec![file("gone.txt", 5, 100), dir("gone-dir")]);
        assert_eq!(scan.entries.len(), 2);
        assert!(SyncPlan::from_scan(&scan, SyncMode::Update).is_empty());
    }

    #[test]
    fn copy_destination_is_the_target_side_parent() {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![]);
        let plan = SyncPlan::from_scan(&scan, SyncMode::Update);
        assert_eq!(
            plan.copies[0].source,
            left().join("a.txt").expect("配下を持つ場所")
        );
        assert_eq!(plan.copies[0].dest_dir, right());
    }

    #[test]
    fn totals_count_both_sides_of_the_plan() {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("gone.txt", 5, 100)]);
        assert_eq!(SyncPlan::from_scan(&scan, SyncMode::Mirror).total(), 2);
        assert_eq!(SyncPlan::from_scan(&scan, SyncMode::Update).total(), 1);
        assert!(SyncPlan::default().is_empty());
    }

    #[test]
    fn default_mode_is_the_one_without_deletions() {
        // 既定で削除を伴うモードにしない（取り消しの効かない操作を初期値にしない）。
        assert_eq!(SyncMode::default(), SyncMode::Update);
    }

    #[test]
    fn plan_remembers_the_mode_it_was_built_with() {
        // 呼び出し側が「最後に選ばれたモード」を次回の初期値にするために読む。
        let scan = scan(vec![file("a.txt", 10, 100)], vec![]);
        assert_eq!(
            SyncPlan::from_scan(&scan, SyncMode::Mirror).mode,
            SyncMode::Mirror
        );
        assert_eq!(
            SyncPlan::from_scan(&scan, SyncMode::Update).mode,
            SyncMode::Update
        );
    }

    // ---- #1383: オプション・内容比較・行ごとの上書き ----

    /// 内容比較つきで走査する（`compare_content = true`）。
    fn content_scan(source: Vec<FileItem>, target: Vec<FileItem>) -> SyncScan {
        let out = classify_level(
            &left(),
            &right(),
            "",
            &under(r"C:\src", source),
            &under(r"D:\dst", target),
            NameEquivalence::IgnoreCase,
            TimestampTolerance::default(),
            true,
        );
        SyncScan {
            entries: out.entries,
            ..SyncScan::default()
        }
    }

    fn result_of(equal: &[&str], unreadable: &[&str]) -> ContentCompareResult {
        let path = |n: &&str| PathBuf::from(format!(r"C:\src\{n}"));
        ContentCompareResult {
            equal: equal.iter().map(path).collect(),
            unreadable: unreadable.iter().map(path).collect(),
        }
    }

    fn build(scan: &SyncScan, mode: SyncMode, options: SyncOptions, o: &SyncOverrides) -> SyncPlan {
        SyncPlan::build(scan, mode, options, o)
    }

    fn entry<'a>(scan: &'a SyncScan, relative: &str, on_left: bool) -> &'a SyncEntry {
        scan.entries
            .iter()
            .find(|e| e.relative == relative && e.source.is_some() == on_left)
            .expect("行が在る")
    }

    #[test]
    fn ignore_date_drops_time_only_differences_in_both_modes() {
        let scan = scan(
            vec![
                file("newer.txt", 10, 300),
                file("older.txt", 10, 100),
                file("resized.txt", 20, 100),
            ],
            vec![
                file("newer.txt", 10, 100),
                file("older.txt", 10, 300),
                file("resized.txt", 10, 100),
            ],
        );
        let options = SyncOptions {
            ignore_date: true,
            ..SyncOptions::default()
        };
        for mode in [SyncMode::Update, SyncMode::Mirror] {
            let plan = build(&scan, mode, options, &SyncOverrides::default());
            assert_eq!(relatives(&plan), (vec!["resized.txt"], vec![]), "{mode:?}");
        }
        // 無視しなければ newer はコピーされる（対照）。
        let plain = build(
            &scan,
            SyncMode::Update,
            SyncOptions::default(),
            &SyncOverrides::default(),
        );
        assert_eq!(relatives(&plain).0, vec!["newer.txt", "resized.txt"]);
    }

    #[test]
    fn content_mode_emits_same_size_pairs_even_when_dates_match() {
        let same = || (vec![file("a.txt", 10, 100)], vec![file("a.txt", 10, 100)]);
        let (s, t) = same();
        assert!(classify(s, t).entries.is_empty());
        let (s, t) = same();
        let with = content_scan(s, t);
        assert_eq!(with.entries.len(), 1);
        assert!(with.entries[0].diff.is_identical());
        // ディレクトリは内容比較でも降りる扱いのまま（行にしない）。
        assert!(
            content_scan(vec![dir("d")], vec![dir("d")])
                .entries
                .is_empty()
        );
    }

    #[test]
    fn resolve_content_removes_equal_rows_and_marks_the_rest() {
        let mut scan = content_scan(
            vec![file("eq.txt", 10, 100), file("diff.txt", 10, 100)],
            vec![file("eq.txt", 10, 100), file("diff.txt", 10, 100)],
        );
        assert_eq!(content_pairs(&scan).len(), 2);
        resolve_content(&mut scan, &result_of(&["eq.txt"], &[]));
        assert!(scan.compared_content);
        assert_eq!(scan.entries.len(), 1);
        assert_eq!(scan.entries[0].relative, "diff.txt");
        assert_eq!(scan.entries[0].content, ContentVerdict::Differs);
        assert_eq!(scan.entries[0].reason(), RowReason::ContentDiffers);
    }

    #[test]
    fn resolve_content_does_not_treat_unreadable_as_different() {
        let mut scan = content_scan(
            vec![file("same.txt", 10, 100), file("newer.txt", 10, 300)],
            vec![file("same.txt", 10, 100), file("newer.txt", 10, 100)],
        );
        resolve_content(&mut scan, &result_of(&[], &["same.txt", "newer.txt"]));
        assert_eq!(scan.unreadable_files, 2);
        assert_eq!(scan.entries.len(), 1);
        assert_eq!(scan.entries[0].relative, "newer.txt");
        assert_eq!(scan.entries[0].content, ContentVerdict::NotCompared);
    }

    #[test]
    fn content_differs_respects_update_mode_protection_of_newer_target() {
        // 内容が違い、右の方が新しい。
        let mut scan = content_scan(vec![file("a.txt", 10, 100)], vec![file("a.txt", 10, 300)]);
        resolve_content(&mut scan, &ContentCompareResult::default());
        let none = SyncOverrides::default();
        let plain = SyncOptions::default();
        assert!(build(&scan, SyncMode::Update, plain, &none).is_empty());
        assert_eq!(
            relatives(&build(&scan, SyncMode::Mirror, plain, &none)).0,
            vec!["a.txt"]
        );
        let ignore = SyncOptions {
            ignore_date: true,
            ..plain
        };
        assert_eq!(
            relatives(&build(&scan, SyncMode::Update, ignore, &none)).0,
            vec!["a.txt"]
        );
    }

    #[test]
    fn reverse_choice_copies_target_into_source_parent() {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("a.txt", 20, 100)]);
        let mut o = SyncOverrides::default();
        o.set(&scan.entries[0], SyncChoice::Reverse);
        let plan = build(&scan, SyncMode::Update, SyncOptions::default(), &o);
        assert_eq!(plan.copies.len(), 1);
        let c = &plan.copies[0];
        assert_eq!(c.direction, SyncDirection::ToSource);
        assert_eq!(c.source, vpath(r"D:\dst\a.txt"));
        assert_eq!(c.dest_dir, left());
        assert!(c.overwrite);
        assert_eq!(c.size, 20);
    }

    #[test]
    fn reverse_on_target_only_copies_instead_of_deleting_even_in_update() {
        let scan = scan(vec![], vec![file("r.txt", 5, 100)]);
        let mut o = SyncOverrides::default();
        o.set(&scan.entries[0], SyncChoice::Reverse);
        for mode in [SyncMode::Update, SyncMode::Mirror] {
            let plan = build(&scan, mode, SyncOptions::default(), &o);
            assert!(plan.deletes.is_empty(), "{mode:?}");
            assert_eq!(plan.copies.len(), 1, "{mode:?}");
            assert_eq!(plan.copies[0].direction, SyncDirection::ToSource);
            assert!(!plan.copies[0].overwrite);
            assert_eq!(plan.copies[0].dest_dir, left());
            assert_eq!(plan.copies[0].size, 5);
        }
    }

    #[test]
    fn reverse_is_ignored_for_source_only_and_kind_mismatch() {
        let only_left = scan(vec![file("l.txt", 1, 100)], vec![]);
        let mismatch = scan(vec![file("data", 10, 100)], vec![dir("data")]);
        for scan in [&only_left, &mismatch] {
            let mut o = SyncOverrides::default();
            for e in &scan.entries {
                assert!(!e.can_reverse());
                o.set(e, SyncChoice::Reverse);
            }
            for mode in [SyncMode::Update, SyncMode::Mirror] {
                let with = build(scan, mode, SyncOptions::default(), &o);
                let without = build(
                    scan,
                    mode,
                    SyncOptions::default(),
                    &SyncOverrides::default(),
                );
                assert_eq!(with, without, "{mode:?}");
            }
        }
    }

    #[test]
    fn forward_on_target_only_deletes_even_in_update() {
        let scan = scan(vec![], vec![file("r.txt", 5, 100)]);
        let mut o = SyncOverrides::default();
        o.set(&scan.entries[0], SyncChoice::Forward);
        let plan = build(&scan, SyncMode::Update, SyncOptions::default(), &o);
        assert_eq!(relatives(&plan), (vec![], vec!["r.txt"]));
    }

    #[test]
    fn skip_choice_removes_the_row_from_the_plan() {
        let scan = scan(
            vec![file("a.txt", 10, 100), file("b.txt", 10, 100)],
            vec![file("gone.txt", 5, 100)],
        );
        let mut o = SyncOverrides::default();
        for e in &scan.entries {
            if e.relative == "a.txt" || e.relative == "gone.txt" {
                o.set(e, SyncChoice::Skip);
            }
        }
        let plan = build(&scan, SyncMode::Mirror, SyncOptions::default(), &o);
        assert_eq!(relatives(&plan), (vec!["b.txt"], vec![]));
        o.clear(entry(&scan, "a.txt", true));
        assert!(!o.is_empty());
        let plan = build(&scan, SyncMode::Mirror, SyncOptions::default(), &o);
        assert_eq!(relatives(&plan), (vec!["a.txt", "b.txt"], vec![]));
    }

    #[test]
    fn overrides_survive_mode_switch() {
        let scan = scan(vec![file("a.txt", 10, 100)], vec![file("r.txt", 5, 100)]);
        let mut o = SyncOverrides::default();
        o.set(entry(&scan, "a.txt", true), SyncChoice::Skip);
        o.set(entry(&scan, "r.txt", false), SyncChoice::Reverse);
        for mode in [SyncMode::Update, SyncMode::Mirror] {
            let plan = build(&scan, mode, SyncOptions::default(), &o);
            assert_eq!(relatives(&plan), (vec!["r.txt"], vec![]), "{mode:?}");
        }
    }

    #[test]
    fn kind_mismatch_is_flagged_on_both_rows() {
        let plain = scan(vec![file("x", 1, 100)], vec![file("y", 1, 100)]);
        assert!(plain.entries.iter().all(|e| !e.kind_mismatch));
        let scan = scan(vec![file("data", 10, 100)], vec![dir("data")]);
        assert_eq!(scan.entries.len(), 2);
        assert!(entry(&scan, "data", true).kind_mismatch);
        assert!(entry(&scan, "data", false).kind_mismatch);
    }

    /// 左の実体と組になった右のリンクは、← にも内容比較にも使わない（#1383）。
    ///
    /// 右のみのリンクは `skipped_links` で外れるが、組になった右のリンクは相手として残る。
    /// 落ちる条件: `target_is_link` を立てない／`can_reverse`・内容比較の候補が見ない。
    #[test]
    fn a_link_on_the_target_side_is_neither_reversible_nor_compared() {
        let out = classify_level(
            &left(),
            &right(),
            "",
            &under(r"C:\src", vec![file("a.txt", 10, 100)]),
            &under(
                r"D:\dst",
                vec![item("a.txt", FileType::File, 10, 100, REPARSE)],
            ),
            NameEquivalence::IgnoreCase,
            TimestampTolerance::default(),
            true,
        );
        assert_eq!(out.entries.len(), 1);
        let row = &out.entries[0];
        assert!(row.target_is_link);
        assert!(!row.can_reverse());
        let scan = SyncScan {
            entries: out.entries,
            ..SyncScan::default()
        };
        assert!(content_pairs(&scan).is_empty());

        // 対照: 右が実体なら ← も内容比較もできる。
        let plain = classify_level(
            &left(),
            &right(),
            "",
            &under(r"C:\src", vec![file("a.txt", 10, 100)]),
            &under(r"D:\dst", vec![file("a.txt", 10, 100)]),
            NameEquivalence::IgnoreCase,
            TimestampTolerance::default(),
            true,
        );
        assert!(plain.entries[0].can_reverse());
        assert_eq!(
            content_pairs(&SyncScan {
                entries: plain.entries,
                ..SyncScan::default()
            })
            .len(),
            1
        );
    }
}
