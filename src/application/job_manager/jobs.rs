use super::file_op;
use crate::application::file_hash::{FileHashEntry, HashAlgorithm, HashTarget, hash_stream};
use crate::application::file_signature::SignatureVerifier;
use crate::application::folder_size::{FolderSizeEntry, FolderSizeTarget, FolderSizeTotals};
use crate::application::unique_name::{
    name_exists, resolve_duplicate_name, resolve_duplicate_names, resolve_series_duplicate_names,
    resolve_unique_name,
};
use crate::domain::FileSystem;
use crate::domain::archive_format::CompressOptions;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, EmptyDirRemoval, FileTimestamps, ProgressInfo, ResourceKey,
    TransferSource, TrashedItem, is_same_filesystem, resource_key_of,
};
use crate::domain::job_ui::{
    ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide, JobUiDelegate,
    UnattendedPolicy,
};
use crate::domain::link::LinkIdentity;
use crate::domain::timestamp_tolerance::TimestampTolerance;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::{ItemOutcome, ItemOutcomeKind, TransferUndoInfo, cross_fs_copy_items};
use crate::domain::file_system::{NativeCopyOutcome, TransferDest};

/// copy/move 実行中に「実際に作られたトップレベル宛先」を集約し、Undo 可能か（`clean`）を
/// 判定する補助（#560）。ネイティブ捕捉・ストリーミング双方の結果を受け取り、最後に
/// [`JobContext::transfer_undo`] へ書き出す。
struct TransferUndoAccumulator {
    items: Vec<(PathBuf, PathBuf)>,
    /// [`items`](Self::items) と同順・同数の出所 FS（#2073）。
    item_src_fs: Vec<super::SourceFs>,
    clean: bool,
    /// この操作で 1 件でも上書きが起きたか（ネイティブ捕捉・ストリーミング双方）。上書きは
    /// Explorer 同様 OS が処理し旧内容は失われるため Undo 対象外で、#544 の部分失敗時の
    /// 部分 Undo 記録の抑止にも使う（#576）。
    overwrote: bool,
    /// 既存物へ着地した項目の出所（#2521）。`add_native` は `TransferDest::overwrote` から、
    /// `add_streaming` は `ItemOutcomeKind::Landed`（既存フォルダーへの結合・トップレベル
    /// ファイルの［上書き］, #2532）から積む。
    overwritten: Vec<PathBuf>,
    /// move の出所削除が失敗し「コピー済みだが出所も残る」中間状態が生じたか（#544 Phase 2）。
    /// true のとき完了済み項目は完全な move ではない（出所が残存）ため、失敗時の部分 Undo
    /// （dest を出所へ戻す）が現存する出所と衝突する。可逆 Move 記録を抑止するのに使う。
    move_source_retained: bool,
    /// アクセス権を調整した項目の**調整前**のアクセス権（#1583）。移動だけが埋める。
    acl_snapshots: Vec<crate::domain::acl::AclSnapshot>,
    /// 展開（`expand_descended`）が持ち帰った項目ごとの配置（#2033）。降下の指示が無ければ空。
    descended_placements:
        std::collections::HashMap<PathBuf, crate::domain::file_system::DescendedPlacement>,
    /// 跨 FS 転送が控えた配下の着地（#2531）。キーはトップレベル項目の出所。`Copied` /
    /// `Converted` / `Landed` だけが入る（`CopiedPartial` 等は宛先の木が出所と対応していない）。
    /// `Landed`（既存フォルダーへの結合, #2532）も配下は実際に運んでいるので、タグの追従に要る。
    descendant_items: std::collections::HashMap<PathBuf, Vec<super::DescendantLanding>>,
    /// 移動で出所が残ったトップレベル項目の `(出所 FS, 出所)`（#2543）。`mark_sources_retained`
    /// だけが積む。
    retained_sources: Vec<(super::SourceFs, PathBuf)>,
    /// `items` に載らない実変更があったか（#2633）。途中で失敗・中断した項目が宛先に作った・
    /// 書いた物を残したとき（`ItemOutcomeKind::Failed { wrote: true }`）に立つ。
    changed_any: bool,
    /// 移動の後始末（#2029）が実際に消した出所フォルダー（#2784）。
    removed_sources: Vec<super::RemovedSource>,
    /// 移動ジョブが `ensure_dest_subdir` で確かめた／作った宛先の中間フォルダー（#2784）。
    ensured_dirs: std::collections::HashMap<Vec<String>, PathBuf>,
}

impl TransferUndoAccumulator {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            item_src_fs: Vec::new(),
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            changed_any: false,
            removed_sources: Vec::new(),
            ensured_dirs: Default::default(),
        }
    }

    /// 宛先の下に確かめた／作った中間フォルダーを取り込む（#2784）。
    fn note_ensured_dirs(&mut self, dirs: std::collections::HashMap<Vec<String>, PathBuf>) {
        self.ensured_dirs = dirs;
    }

    /// 移動の後始末が実際に消した出所フォルダーを取り込む（#2784）。
    fn note_removed_sources(&mut self, removed: Vec<super::RemovedSource>) {
        self.removed_sources = removed;
    }

    /// 展開が持ち帰った項目ごとの配置を取り込む（#2033）。降下の指示が無ければ空で、
    /// そのときの記録は従来どおり投入時の配置を使う。
    fn note_descended(
        &mut self,
        placements: std::collections::HashMap<
            PathBuf,
            crate::domain::file_system::DescendedPlacement,
        >,
    ) {
        self.descended_placements = placements;
    }

    /// アクセス権の調整結果を取り込む（#1583）。
    ///
    /// **失敗した調整でも、そこまでに書き換えたぶんは受け取る**——書き換えてしまった項目を
    /// 履歴へ載せないと、Undo が「移動は戻したのに権限は調整されたまま」を作る。
    fn add_acl_snapshots(&mut self, snapshots: Vec<crate::domain::acl::AclSnapshot>) {
        self.acl_snapshots.extend(snapshots);
    }

    /// 出所が残ったトップレベル項目を記録する（#2531 / #2543）。変換して書き出した項目と、
    /// 出所の削除で消えなかった項目。
    ///
    /// 完了済み項目の出所が残るため、失敗時の部分 Undo を可逆 Move として記録しない（中間状態を
    /// 放置せず安全停止、#544 Phase 2）。**ジョブ全体の印（`move_source_retained`）はここから
    /// 導く**——別々に立てると片方だけ立つ経路ができる。
    ///
    /// 鍵は出所 FS と境界パスの対（別の接続先の同じパスを区別する）。`src_fs` は `srcs` の出所 FS。
    fn mark_sources_retained(&mut self, src_fs: &Arc<dyn FileSystem>, srcs: &[PathBuf]) {
        self.retained_sources.extend(
            srcs.iter()
                .map(|p| (super::SourceFs(src_fs.clone()), p.clone())),
        );
        if !srcs.is_empty() {
            self.move_source_retained = true;
        }
    }

    /// 複数の出所 FS にまたがる操作は「同一 FS で完結」していないため非可逆扱い。
    ///
    /// **数えるのはグループ数ではなく FS の異なり数**（#1645）。階層再現コピーはグループを
    /// `(出所 FS, 相対階層)` で切るので、出所が 1 つでもグループは複数になりうる。グループ数で
    /// 数えると、同一 FS で完結した転送が相対階層を持つだけで Undo 対象から落ちる。
    fn note_src_fs_count(&mut self, count: usize) {
        if count != 1 {
            self.clean = false;
        }
    }

    /// ネイティブ捕捉の結果（実宛先・上書き有無）を取り込む。上書きが起きた項目は逆操作で
    /// 旧内容を失うため非可逆扱い（clean=false）にする（#576）。
    ///
    /// **実績の左が投入した出所自身でないもの**は、無人モードが衝突したフォルダーへ降りて
    /// 運んだ子（`expand_colliding_folders`, #1448）で、既存フォルダーへの結合にあたる。確認
    /// ありの結合（`TransferDest::overwrote`）と同じく非可逆・上書き扱いにする（#2528）。件数だけで
    /// 見ると、降りた子がちょうど 1 件・スキップと相殺、のときに clean のまま通り、記録の項目が
    /// 子になって配置を引けず、Redo は宛先直下へ・移動の Undo は出所の直下へ落ちる。
    /// `overwritten`（項目単位の着地）には積まない——Redo / Undo の分割が降りた子を展開から外す。
    fn add_native(
        &mut self,
        src_fs: &Arc<dyn FileSystem>,
        paths: &[PathBuf],
        dests: Vec<TransferDest>,
    ) {
        if dests.len() != paths.len() {
            self.clean = false;
        }
        // 両側を同じ正規化へ通して比べる（ローカル FS は `item.src` を正規化済みで返す）。綴りの
        // 差で一致を外すと、降りていない転送まで黙って Undo 対象から落ちる。集合にするのは、
        // 1 万件の転送で件数の 2 乗の比較にしないため。
        let normalize = crate::domain::virtual_path::normalize_path_buf;
        let submitted: std::collections::HashSet<PathBuf> =
            paths.iter().map(|p| normalize(p)).collect();
        if dests
            .iter()
            .any(|d| !submitted.contains(&normalize(&d.src)))
        {
            self.clean = false;
            self.overwrote = true;
        }
        for d in dests {
            if d.overwrote {
                self.clean = false;
                self.overwrote = true;
                self.overwritten.push(d.src.clone());
            }
            self.items.push((d.src, d.dest));
            self.item_src_fs.push(super::SourceFs(src_fs.clone()));
        }
    }

    /// ストリーミングコピーの結果（`ItemOutcome`）を取り込む。完全コピー以外は非可逆。
    ///
    /// **既存物へ着地した項目**（`Landed`, #2532）は、`add_native` の `TransferDest::overwrote` と
    /// 同じく実績に載せたうえで非可逆・上書き扱いにし、項目単位の `overwritten` へ積む。載せない
    /// と、移動の Undo / Redo の分割（`split_move`）がこの項目を「済み」として向こう側の記録へ
    /// 移し、次の取り消しが利用者の既存フォルダーを中身ごと運ぶ。
    fn add_streaming(&mut self, src_fs: &Arc<dyn FileSystem>, outcomes: &[ItemOutcome]) {
        for o in outcomes {
            if let ItemOutcomeKind::Landed { .. } = o.kind {
                self.clean = false;
                self.overwrote = true;
                self.overwritten.push(o.src.clone());
            }
            match &o.kind {
                // 変換して書き出した項目（#1874）も**完全な転送として記録する**。宛先には
                // 運ぶべきものが残らず作られており、Copy の取り消し（＝作った `.docx` を消す）は
                // 何も失わない。Move で出所を消さないことは別の軸（`retained_sources`）が
                // 担う——ここで `clean` を落とすと、安全に取り消せるコピーまで Undo 対象外に
                // なる（PR#1884 レビュー P2）。
                ItemOutcomeKind::Copied { dest }
                | ItemOutcomeKind::Converted { dest }
                | ItemOutcomeKind::Landed { dest } => {
                    self.items.push((o.src.clone(), dest.clone()));
                    self.item_src_fs.push(super::SourceFs(src_fs.clone()));
                    if !o.descendants.is_empty() {
                        self.descendant_items
                            .insert(o.src.clone(), o.descendants.clone());
                    }
                }
                ItemOutcomeKind::CopiedPartial { .. } | ItemOutcomeKind::Skipped => {
                    self.clean = false;
                }
                // 途中まで運んで失敗した項目（#2633）は取り消せる記録に載せない——コピーは宛先に
                // 残した物の着地を実績に持たず（指せないものは消せない）、移動は出所が残るので
                // 戻すと衝突する。ただし宛先に残した物は実変更なので印だけ立て、Redo の系列を
                // 捨てさせる。
                ItemOutcomeKind::Failed { wrote } => {
                    self.clean = false;
                    self.changed_any |= wrote;
                }
            }
        }
    }

    /// 上書き発生を反映し、結果を `ctx` へ書き出す。
    fn finish(mut self, conflict: &ConflictResolver, ctx: &JobContext) {
        // ストリーミング経路（クラウド等）の上書きは ConflictResolver が記録する。上書きが
        // 起きた操作は完全コピーではない（clean=false）かつ Undo 対象外（overwrote=true, #576）。
        if conflict.overwrote() {
            self.clean = false;
            self.overwrote = true;
        }
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: self.items,
            clean: self.clean,
            overwrote: self.overwrote,
            overwritten: self.overwritten,
            move_source_retained: self.move_source_retained,
            changed_any: self.changed_any,
            deleted_paths: Vec::new(),
            acl_snapshots: self.acl_snapshots,
            descended_placements: self.descended_placements,
            descendant_items: self.descendant_items,
            retained_sources: self.retained_sources,
            item_src_fs: self.item_src_fs,
            deleted_src_fs: Vec::new(),
            removed_sources: self.removed_sources,
            ensured_dirs: self.ensured_dirs,
        });
    }
}

/// Move が**出所を削除してよい**項目（#1516 / #1874）。
///
/// 完全コピー（`Copied`）だけが対象。他は 1 件ずつ理由が違うが、答えは同じ「消さない」:
///
/// - `CopiedPartial`: 配下にスキップが残る。消すと未コピー項目を失う
/// - `Converted`: 書き出した `.docx` は Drive のネイティブ文書と**同一物ではない**。消すと
///   コメント・変更履歴・共同編集の状態が復元できない（Drive の削除はごみ箱を経由しない）
/// - `Skipped`: そもそも宛先に何も無い
/// - `Failed`: 運べていない子が出所に残る。宛先には失敗するまでに運んだ分が残りうる
///   （`wrote`、#2633）が、出所を消すと残りを失う
///
/// **関数に切り出しているのは、この写像がジョブを 1 本組まないと観測できなかったから。**
/// 種別を 1 つ足したときに「消してよい側」へ倒す間違いは、実アカウントのデータ損失に直結する
/// のに、`MoveJob` の中に埋まっていると変異が素通りする（PR#1884 レビュー P1 の隣にあった穴）。
/// 外部 D&D 側の同じ問い（`deletable_move_sources`）も独立した関数になっている。
fn sources_safe_to_delete(outcomes: Vec<ItemOutcome>) -> Vec<PathBuf> {
    outcomes
        .into_iter()
        .filter_map(|o| match o.kind {
            // 既存物へ着地した項目（#2532）も配下まで残らず運んでいる。着いた側が利用者の既存物
            // だというのは Undo の記録の話で、出所を消してよいかとは関係しない。
            ItemOutcomeKind::Copied { .. } | ItemOutcomeKind::Landed { .. } => Some(o.src),
            ItemOutcomeKind::Converted { .. }
            | ItemOutcomeKind::CopiedPartial { .. }
            | ItemOutcomeKind::Skipped
            | ItemOutcomeKind::Failed { .. } => None,
        })
        .collect()
}

/// Move で出所が残る項目のうち、**削除を試みる前から残ると分かっている**もの（#2543）。
///
/// [`sources_safe_to_delete`] と対。変換して書き出した項目（`Converted`）だけが該当する。
/// 出所の削除を試みて消えなかった項目は、削除の結果を見るまで分からないので、ここには入らない。
///
/// 網羅 `match` にしてあるのは対の関数と同じ理由——出所を残す種別を 1 つ足したときに、ここから
/// 漏れる変異をコンパイラに止めさせる（漏れるとその頂点のタグが剥がれる）。
fn sources_kept_by_conversion(outcomes: &[ItemOutcome]) -> Vec<PathBuf> {
    outcomes
        .iter()
        .filter_map(|o| match o.kind {
            ItemOutcomeKind::Converted { .. } => Some(o.src.clone()),
            ItemOutcomeKind::Copied { .. }
            | ItemOutcomeKind::Landed { .. }
            | ItemOutcomeKind::CopiedPartial { .. }
            | ItemOutcomeKind::Skipped
            | ItemOutcomeKind::Failed { .. } => None,
        })
        .collect()
}

/// 移動の検証（#2621）で、消してよい出所を**照合の結果で**絞る。戻り値は `(消す, 残す)`。
///
/// 照合は 1 ファイル単位だが、出所の削除はトップレベル単位（`delete_items_partial` へ渡すのは
/// 投入した項目）なので、**問題の行が 1 件でも属するトップレベルは丸ごと残す**——フォルダーの
/// 子が 1 件不一致なら、一致した兄弟ごとフォルダーを残す。行とトップレベルを結ぶのは
/// [`UnfinishedItem::top_src`]（パスの包含では結べない FS がある。同欄の doc）。
///
/// 照合の行に限らず、運ばれなかった行（[`UnfinishedItem`] 一般）で絞るのにも使う
/// （ボリュームをまたぐ検証つき移動。`MoveJob::move_by_verified_native_copy`）。
///
/// `verified` が偽（照合を最後まで終えなかった＝キャンセル）なら全部残す。照合していない
/// 項目の出所を消すと、壊れた宛先しか残らないことがある。
///
/// [`UnfinishedItem`]: crate::domain::file_system::UnfinishedItem
/// [`UnfinishedItem::top_src`]: crate::domain::file_system::UnfinishedItem::top_src
fn sources_cleared_by_verify(
    copied: Vec<PathBuf>,
    issues: &[crate::domain::file_system::UnfinishedItem],
    verified: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    if !verified {
        return (Vec::new(), copied);
    }
    // 両側を同じ正規化へ通して比べる（シェル転送の行は正規化済みの綴りで返ることがある。
    // `add_native` と同じ理由）。
    let normalize = crate::domain::virtual_path::normalize_path_buf;
    let flagged: std::collections::HashSet<PathBuf> =
        issues.iter().map(|i| normalize(&i.top_src)).collect();
    copied
        .into_iter()
        .partition(|p| !flagged.contains(&normalize(p)))
}

/// [`sources_cleared_by_verify`] をテストから呼ぶ口（モジュール外からは見えないため）。
#[cfg(test)]
pub(super) fn sources_cleared_by_verify_for_test(
    copied: Vec<PathBuf>,
    issues: &[crate::domain::file_system::UnfinishedItem],
    verified: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    sources_cleared_by_verify(copied, issues, verified)
}

/// [`sources_kept_by_conversion`] をテストから呼ぶ口（モジュール外からは見えないため）。
#[cfg(test)]
pub(super) fn sources_kept_by_conversion_for_test(outcomes: &[ItemOutcome]) -> Vec<PathBuf> {
    sources_kept_by_conversion(outcomes)
}

/// [`sources_safe_to_delete`] をテストから呼ぶ口（モジュール外からは見えないため）。
#[cfg(test)]
pub(super) fn sources_safe_to_delete_for_test(outcomes: Vec<ItemOutcome>) -> Vec<PathBuf> {
    sources_safe_to_delete(outcomes)
}

/// `add_streaming` の結果（記録した `(出所, 宛先)` と `clean`）をテストから読む口。
///
/// [`TransferUndoAccumulator`] はジョブの内部状態で、外から観測できるのは `JobContext` へ
/// 書き出した後だけ。**どの `ItemOutcomeKind` が Undo の記録に載るか**は結果へ直結する規則
/// （PR#1884 レビュー P2 で、変換したコピーが黙って落ちていた）なので、ジョブ 1 本を組まずに
/// この写像だけを固定できるようにしておく。
#[cfg(test)]
pub(super) fn undo_accumulation_for_test(
    src_fs: &Arc<dyn FileSystem>,
    outcomes: &[ItemOutcome],
) -> (Vec<(PathBuf, PathBuf)>, bool) {
    let mut acc = TransferUndoAccumulator::new();
    acc.add_streaming(src_fs, outcomes);
    (acc.items, acc.clean)
}

/// `add_streaming` が `descendant_items` へ写した結果だけを返す（#2531）。
#[cfg(test)]
pub(super) fn descendant_items_for_test(
    src_fs: &Arc<dyn FileSystem>,
    outcomes: &[ItemOutcome],
) -> std::collections::HashMap<PathBuf, Vec<super::DescendantLanding>> {
    let mut acc = TransferUndoAccumulator::new();
    acc.add_streaming(src_fs, outcomes);
    acc.descendant_items
}

/// `add_streaming` のあとに `mark_sources_retained` を呼んだ結果（`retained_sources` と
/// ジョブ全体の `move_source_retained`）をテストから読む口（#2543）。
#[cfg(test)]
pub(super) fn retained_after_marking_for_test(
    src_fs: &Arc<dyn FileSystem>,
    outcomes: &[ItemOutcome],
    retained: &[PathBuf],
) -> (Vec<(super::SourceFs, PathBuf)>, bool) {
    let mut acc = TransferUndoAccumulator::new();
    acc.add_streaming(src_fs, outcomes);
    acc.mark_sources_retained(src_fs, retained);
    (acc.retained_sources, acc.move_source_retained)
}

/// 転送後のアクセス権の調整を宛先 FS へ委ねる（#1583）。コピーと移動で同じ 1 本を通す。
///
/// **FS の種類を判定しない**——アクセス権を持たない FS（クラウド / 接続型）は
/// [`WritableFileSystem::adjust_transfer_acl`] の既定実装（何もしない）に乗っており、
/// ここで `is_local` のような検査を足すと、判定が FS 側とジョブ側の 2 か所に割れる。
/// 書き込みできない FS はそもそもこの経路に来ないが、来ても何も起きない側へ倒す。
///
/// [`WritableFileSystem::adjust_transfer_acl`]:
///     crate::domain::file_system::WritableFileSystem::adjust_transfer_acl
fn adjust_transfer_acl(
    dest_fs: &dyn FileSystem,
    dests: &[TransferDest],
    action: &crate::domain::acl::AclAction,
) -> (
    Vec<crate::domain::acl::AclSnapshot>,
    Result<(), crate::domain::error::AppError>,
) {
    if action.is_noop() {
        return (Vec::new(), Ok(()));
    }
    dest_fs
        .as_writable()
        .map(|w| w.adjust_transfer_acl(dests, action))
        .unwrap_or_else(|| (Vec::new(), Ok(())))
}

/// ネイティブ転送の**前**に、出所ツリーのフォルダーの更新日時を採る（#1486）。
///
/// 戻り値は `paths` と同じ並び。採らない（機能オフ / 宛先が受け付けない / 相対セグメント列で
/// 子を指せない）ときは空の `Vec` を返し、[`restore_native_dir_times`] 側が何もしない。
///
/// **転送の前に採るのは移動のため**。シェル任せの転送は途中経過を覗けず、移動し終えた時点で
/// 出所は消えている。コピーも同じ形に揃えてある——出所が転送中に書き換わっても、利用者が
/// 見ていた値がそのまま宛先に載る。
fn capture_native_dir_times(
    enabled: bool,
    src_fs: &dyn FileSystem,
    dest_fs: &dyn FileSystem,
    paths: &[PathBuf],
    cancellation_token: &AtomicBool,
) -> Vec<Vec<super::transfer_timestamps::SourceDirTime>> {
    if !enabled
        || !super::transfer_timestamps::dest_accepts_timestamps(dest_fs)
        || !super::transfer_timestamps::dest_addressable_by_path(dest_fs)
    {
        return Vec::new();
    }
    paths
        .iter()
        .map(|p| {
            super::transfer_timestamps::collect_source_dir_times(
                src_fs,
                p,
                Some(cancellation_token),
            )
        })
        .collect()
}

/// [`capture_native_dir_times`] で採った更新日時を、捕捉できた実宛先へ書き戻す（#1486）。
///
/// 対応付けは `TransferDest::src`（入力の `paths` の要素そのもの）で引く。**捕捉件数は
/// `paths` より少なくなりうる**（転送できなかった項目・捕捉非対応の FS）ので、`dests` の側から
/// 引いて、無い項目には何もしない。索引は先に 1 回だけ組む——`paths` を項目ごとに線形探索
/// すると、選択が数千件ある転送で件数の 2 乗のパス比較になる。
fn restore_native_dir_times(
    dest_fs: &dyn FileSystem,
    paths: &[PathBuf],
    captured: &[Vec<super::transfer_timestamps::SourceDirTime>],
    dests: &[TransferDest],
) {
    if captured.is_empty() {
        return;
    }
    let index: std::collections::HashMap<&PathBuf, usize> =
        paths.iter().enumerate().map(|(i, p)| (p, i)).collect();
    for d in dests {
        let Some(times) = index.get(&d.src).and_then(|i| captured.get(*i)) else {
            continue;
        };
        let pairs = super::transfer_timestamps::resolve_dest_paths(&d.dest, times);
        super::transfer_timestamps::apply_modified(dest_fs, &pairs);
    }
}

/// 宛先 FS が**自分で再現した**フォルダーへ、出所の更新日時を書き戻す（#1854）。
///
/// [`restore_native_dir_times`] と対になる、同じ目的の 2 本目。分かれているのは**実宛先を
/// 知っている場所が違う**からで、書き戻しの規約（深いほうから・ベストエフォート）は
/// [`transfer_timestamps::apply_modified`] の 1 本を共有する。
///
/// - 前走査の側は、相対セグメント列で子を指せる宛先だけが対象（合成パスが有効なアドレスに
///   なる FS）。設定は [`capture_native_dir_times`] が見ていて、オフなら空が返る。
/// - こちらは、サーバーサイド転送でフォルダーを受け付けず**器の作成＋配下のコピー**で階層を
///   再現する宛先（Google Drive。#1844）。器を作ったのは FS 自身なので実 id を持てる。
///
/// **`enabled` を明示で受ける**のは、採取が FS 側で無条件に行われるため——1 件も往復を増やさず
/// 採れる値なので FS には設定を渡しておらず、`reproduced` が空かどうかは関門にならない。
///
/// [`transfer_timestamps::apply_modified`]: super::transfer_timestamps::apply_modified
fn restore_reproduced_dir_times(
    enabled: bool,
    dest_fs: &dyn FileSystem,
    reproduced: &[(PathBuf, std::time::SystemTime)],
) {
    if !enabled {
        return;
    }
    super::transfer_timestamps::apply_modified(dest_fs, reproduced);
}

/// [`group_transfer_items`] のグループ: 出所 FS と宛先の相対階層が同じ `(パス, 表示名, 宛先名)` 群。
pub(super) struct TransferGroup {
    /// このグループの出所 FS。
    pub(super) fs: Arc<dyn FileSystem>,
    /// 宛先ディレクトリの下に切るサブフォルダーのセグメント列（#1645）。空 ＝ 宛先直下。
    pub(super) rel_dir: Vec<String>,
    /// `(パス, 表示名, 宛先名)` の組。表示名は進捗ダイアログ用（#467）、宛先名は集中複写 /
    /// 集中移動が畳んだ名前（#1479。`None` ＝ 出所の名前のまま）。
    pub(super) items: Vec<(PathBuf, String, Option<String>)>,
}

impl TransferGroup {
    /// 3 本の平行な列へ割る。**FS の入口が受け取る形はこの 3 本**なので、割る場所を 1 つに
    /// 閉じてある——呼び出し側で別々に組むと、片方だけ絞ったときに黙って並びがずれる
    /// （`transfer_items` が `srcs` と `intended` を 1 つの列から導いているのと同じ理由）。
    fn split(&self) -> (Vec<PathBuf>, Vec<String>, Vec<Option<String>>) {
        let mut paths = Vec::with_capacity(self.items.len());
        let mut names = Vec::with_capacity(self.items.len());
        let mut dest_names = Vec::with_capacity(self.items.len());
        for (path, name, dest_name) in &self.items {
            paths.push(path.clone());
            names.push(name.clone());
            dest_names.push(dest_name.clone());
        }
        (paths, names, dest_names)
    }
}

/// まだ一度も試されていないグループの項目を、未試行（`NotAttempted`）の行にする（#2638）。
///
/// グループは出所 FS ごとに順に転送し、失敗で止まる。止まった後のグループは**試す機会が
/// 無かった**——一覧（#1904）に載せないと再試行の入口が無い。`top_src` は項目自身（グループ内の
/// 項目はトップレベル）。`rel_dir` は空で足りる——再試行側（`retry_source`）が owner の
/// `rel_dir` を足し、`src == top_src` の行には owner の `dest_name` を引き継ぐ。
/// 名前は `TransferGroup` の表示名（フラット id 系ではパスから導けない）。
fn untried_group_rows(groups: &[TransferGroup], unfinished: &mut super::UnfinishedRows) {
    for g in groups {
        // 行の出所 FS はそのグループの FS（#2648）。
        unfinished.extend(
            &g.fs,
            g.items.iter().map(
                |(path, name, _)| crate::domain::file_system::UnfinishedItem {
                    top_src: path.clone(),
                    src: path.clone(),
                    name: name.clone(),
                    rel_dir: Vec::new(),
                    kind: crate::domain::file_system::UnfinishedKind::NotAttempted,
                    landed_name: None,
                },
            ),
        );
    }
}

/// ネイティブ転送（サーバーサイド / OS レベルの `copy_items` / `move_items`）を
/// 使えるかを判定する。同一インスタンスかつ src 側が `supports_native_transfer()`
/// を満たす場合のみ true。それ以外（別 FS・別アカウント・ネイティブ転送非対応）は
/// `cross_fs_copy_items` のストリーミング経路へフォールバックする。
fn use_native_transfer(src_fs: &dyn FileSystem, dest_fs: &dyn FileSystem) -> bool {
    is_same_filesystem(src_fs, dest_fs)
        && src_fs
            .as_writable()
            .is_some_and(|w| w.supports_native_transfer())
}

/// コピー/移動対象の項目を、**出所 FS のインスタンス同一性**（`is_same_filesystem` =
/// `Arc::ptr_eq`）と**宛先の相対階層**（[`TransferSource::rel_dir`], #1645）でグループ化する。
/// 各グループ内は同一 FS インスタンス・同一宛先なので、ネイティブ一括転送（`copy_items` /
/// `move_items`）かストリーミングかをグループ単位で振り分けられる。最初に現れた順序を保つ。
///
/// 各項目は `(パス, 表示名)` のペアで保持する。表示名は進捗ダイアログ用で、Google Drive の
/// ように `gdrive://{id}` パスから実名を導けない FS で使う（#467）。
pub(super) fn group_transfer_items(items: &[TransferSource]) -> Vec<TransferGroup> {
    group_items(items, true)
}

/// 項目を**出所 FS だけ**でグループ化する（#1757）。宛先を持たない操作（削除）用。
///
/// [`group_transfer_items`] との差は `rel_dir` を見ないこと。削除には宛先が無く、したがって
/// 「宛先の下に切るサブフォルダー」も無い——`rel_dir` で割ると、同じ FS の項目が
/// 意味の無い理由で複数グループに分かれ、`delete_items` の呼び出し回数だけが増える。
///
/// 実際には削除の項目列は `rel_dir` が空のまま作られるので現状は同じ結果になるが、
/// **そう作られていることに依存しない**——依存すると、削除の入口が階層再現の項目列を
/// 受け取れるようになった日に黙って挙動が変わる。
pub(super) fn group_by_src_fs(items: &[TransferSource]) -> Vec<TransferGroup> {
    group_items(items, false)
}

/// [`group_transfer_items`] / [`group_by_src_fs`] の実体。`split_by_rel_dir` が偽なら
/// 出所 FS だけでまとめる（グループの `rel_dir` は最初に現れた項目のもの）。
fn group_items(items: &[TransferSource], split_by_rel_dir: bool) -> Vec<TransferGroup> {
    let mut groups: Vec<TransferGroup> = Vec::new();
    for item in items {
        if let Some(group) = groups.iter_mut().find(|g| {
            is_same_filesystem(g.fs.as_ref(), item.fs.as_ref())
                && (!split_by_rel_dir || g.rel_dir == item.rel_dir)
        }) {
            group
                .items
                .push((item.path.clone(), item.name.clone(), item.dest_name.clone()));
        } else {
            groups.push(TransferGroup {
                fs: item.fs.clone(),
                rel_dir: item.rel_dir.clone(),
                items: vec![(item.path.clone(), item.name.clone(), item.dest_name.clone())],
            });
        }
    }
    groups
}

/// グループ列に現れる**出所 FS の異なり数**（[`TransferUndoAccumulator::note_src_fs_count`] 用）。
pub(super) fn distinct_src_fs_count(groups: &[TransferGroup]) -> usize {
    let mut seen: Vec<&Arc<dyn FileSystem>> = Vec::new();
    for group in groups {
        if !seen
            .iter()
            .any(|fs| is_same_filesystem(fs.as_ref(), group.fs.as_ref()))
        {
            seen.push(&group.fs);
        }
    }
    seen.len()
}

/// 宛先 `base` の下に相対階層 `rel_dir` を作り、**実際に作られた宛先**を返す（#1645）。
///
/// 作成回数を相対パスの実数に抑えるため、作った（または既にあった）プレフィックスを `cache` に
/// 覚える——中間フォルダーの作成はクラウドでも遅い（#445）。`rel_dir` が空なら `base` をそのまま
/// 返し、API を 1 回も呼ばない（＝従来経路のコストは変わらない）。
///
/// 作法は [`copy_one_item`](crate::application::job_manager) のディレクトリ作成と同じ:
/// **戻り値を次の親にする**（ID ベース FS では合成パスが無効 id になるため）。既存の同名
/// フォルダーは先に `resolve_existing` で拾う——ID ベース FS はこれが無いと毎回作ってしまい、
/// パスベース FS は `Ok(None)` を返すので `create_dir` の失敗を「既にある」と読んで合成パスで続ける。
pub(super) fn ensure_dest_subdir(
    dest_fs: &dyn FileSystem,
    base: &std::path::Path,
    rel_dir: &[String],
    cache: &mut std::collections::HashMap<Vec<String>, PathBuf>,
) -> Result<PathBuf, AppError> {
    if rel_dir.is_empty() {
        return Ok(base.to_path_buf());
    }
    let Some(w_dest_fs) = dest_fs.as_writable() else {
        return Err(unsupported_write_err());
    };
    let mut prefix: Vec<String> = Vec::with_capacity(rel_dir.len());
    let mut current = base.to_path_buf();
    for segment in rel_dir {
        prefix.push(segment.clone());
        if let Some(known) = cache.get(&prefix) {
            current = known.clone();
            continue;
        }
        let target = crate::domain::fs_boundary_path::join_child(&current, segment);
        current = match w_dest_fs.resolve_existing(&current, segment)? {
            Some(existing) => existing,
            None => match w_dest_fs.create_dir(&current, segment, None) {
                Ok(created) => created,
                // ID ベース FS は親 id が無いと先へ進めないため失敗を伝播する。境界パスの区間が
                // 同一性の FS（MEGA、#2763）も、合成パスを親にできないので同じ。
                Err(e)
                    if w_dest_fs.requires_create_before_write()
                        || w_dest_fs.reports_landed_identity() =>
                {
                    return Err(e);
                }
                // パスベース FS は「既にある」が最頻の失敗理由なので合成パスで続行する。
                Err(_) => target,
            },
        };
        cache.insert(prefix.clone(), current.clone());
    }
    Ok(current)
}

/// ジョブ実行時に渡されるコンテキスト。進捗・キャンセル・UI 委譲先を束ねる。
pub struct JobContext<'a> {
    /// 実行中のジョブの ID。`Concurrent` レーンのジョブが結果通知に自身の JobId を載せるために使う。
    pub job_id: super::JobId,
    pub progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),
    pub cancellation_token: &'a AtomicBool,
    /// 上書き競合などの UI 確認を委譲する先。
    pub ui: &'a dyn JobUiDelegate,
    /// 暗号化書庫の鍵の預かり所（#1397 / #2187）。閲覧側 provider へ配ったのと同じ `Arc` の
    /// 中身で、`run_job` が `JobManager` の持つものを載せる。`None` は「この経路は鍵を尋ねない」
    /// ——テストが `JobContext` を直に組むときの省略用で、本番の `run_job` は常に `Some`。
    /// ジョブは `ctx.ui` と束ねて [`JobArchivePassword`](crate::application::archive_password::JobArchivePassword)
    /// を組む（束ねる場所は `JobArchivePassword` の 1 つ。ここで尋ねる判断をしない）。
    pub archive_password: Option<&'a crate::application::archive_password::ArchivePassword>,
    /// copy/move ジョブが「実際に作られた宛先」を記録して返す出力枠（#560）。
    /// `run_job` が実行後に取り出し、完了通知へ載せる。それ以外のジョブは触らない。
    pub transfer_undo: std::cell::RefCell<Option<super::TransferUndoInfo>>,
    /// copy/move ジョブが「**運ばれなかった項目**」を記録して返す出力枠（#1904）。
    /// `transfer_undo` と同じ形で `run_job` が取り出し、完了通知へ載せる。
    ///
    /// `transfer_undo` に相乗りさせないのは、**残る条件が違う**から。Undo の記録は可逆な
    /// 転送でしか作られない（上書きが 1 件でもあれば丸ごと落ちる）が、一覧は上書きした
    /// 転送でも出す必要がある——というより、**そういう転送でこそ何が運ばれなかったかを
    /// 見たい**。同じ枠に入れると、片方の都合でもう片方が消える。
    pub transfer_report: std::cell::RefCell<Option<super::TransferReport>>,
}

/// ジョブを実行するレーン。`JobManager` が振り分けに使用する。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobLane {
    /// 投入順の待ち行列で捌く（ファイル操作全般。書き込みを跨いで順序を保つ）。
    ///
    /// 既定は 1 件ずつの直列。並列化（#1475）を設定で選ぶと、[`FileJob::resource_keys`] が
    /// 交わらないジョブどうしだけが並走し、交わるジョブは投入順のまま直列になる。
    Exclusive,
    /// ジョブごとにスレッドを生成して並列実行する（読み取り系、および読み取り主体で他の
    /// ファイル操作をブロックすべきでない走査向け）。進捗ダイアログの有無はレーンではなく
    /// `op_type` で決まる（`ApplyViewPropsJob` / `SyncScanJob` は本レーンでもダイアログを出す）。
    Concurrent,
}

/// バックエンドで実行される 1 操作分のジョブ。
///
/// 各操作種別ごとに実装が存在し、`execute` 内で対応する `FileSystem` 操作を呼び出す。
/// KIO の `CopyJob` / `DeleteOrTrashJob` 等に相当する。
pub trait FileJob: Send {
    /// 完了通知 (`AppMessage::FileOpComplete`) に載せる操作種別 (`file_op::*`)。
    fn op_type(&self) -> usize;

    /// ジョブを実行する。
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError>;

    /// 実行レーン。デフォルトは `Exclusive`（投入順の待ち行列）。
    ///
    /// ファイル操作はクラウドストレージ等で時間がかかり得るため、書き込み系はすべて
    /// `Exclusive` を採用する。読み取り系（一覧取得・ツリー展開・ロール解決・並べ替え計算・
    /// プレビュー生成・ショートカット解決）と、読み取り主体の走査（ビュー設定のサブツリー
    /// 適用・フォルダー同期の走査）は `Concurrent` を返す。
    fn lane(&self) -> JobLane {
        JobLane::Exclusive
    }

    /// このジョブが触る資源のキー（#1475）。`Exclusive` レーンの並列化で、**交わらない
    /// ジョブどうしだけ**が並走する。`Concurrent` レーンでは読まれない。
    ///
    /// 既定は [`ResourceKey::All`]＝他のあらゆるジョブと競合する（並列化を選んでも直列のまま）。
    /// 宣言するのは、触る場所が投入時に全部分かっている転送系（コピー / 移動 / 複製 /
    /// 圧縮 / 展開）だけで、リネーム・削除・作成・同期の適用・ごみ箱からの復元は既定のまま
    /// ——復元先はごみ箱の中を読むまで分からず、それ以外は速いので並走させる利益が薄い。
    ///
    /// **宣言するなら送信元と宛先の両方を載せる。** 片方だけだと、同じ場所を反対向きに触る
    /// 2 本が並走する。解決できなかった場所は [`resource_key_of`] が `All` へ倒す。
    fn resource_keys(&self) -> Vec<ResourceKey> {
        vec![ResourceKey::All]
    }

    /// 永続操作ログ（#1449）に載せる「操作の対象」。
    ///
    /// 記録するのは**ファイル・フォルダーの実体を変えうるジョブだけ**で、そのジョブは `Some` を返す。
    /// 一覧・走査・計算など**読むだけのジョブ（と内部用のジョブ）は `None`**。
    /// 新しいジョブを足すとき「記録するか」の判断を省けないよう、**既定実装は持たせていない**。
    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects>;

    /// 実行後の実績（`ctx.transfer_undo`）で [`log_subjects`](Self::log_subjects) の宣言を確かめ直す。
    ///
    /// 既定は「実績の左が項目のパスと一致したら、行き先を実績の右にする」
    /// （[`OperationSubjects::apply_landed`](crate::application::operation_log::OperationSubjects::apply_landed)）。
    /// 改名の衝突回避・コピーの別名着地・ごみ箱内の行き先がこれで実績になる。実績の左が項目の
    /// パスでないジョブ（作成系の `(親, 作ったもの)`）は自分で上書きする。
    fn land_subjects(
        &self,
        subjects: &mut crate::application::operation_log::OperationSubjects,
        landed: &TransferUndoInfo,
    ) {
        subjects.apply_landed(&landed.items);
    }
}

/// 同期のコピー 1 件の書き込み先を、操作ログの `to` に載せる文字列にする（#1449）。
///
/// **ID 方式（Google Drive / Box）では子のパスを合成しない。** `join` は子を未解決の
/// `(名前, "")` として足すので、`to_fs_path()` は子の**名前**を id の位置に置いた断片を返し、
/// 宛先フォルダーの id も実体の id も残らない（PR レビュー P2）。書き込む前には子の id は
/// 分からないので、宛先フォルダーの表示パスに子の名前を続け、括弧の中に宛先フォルダーの
/// 正規 URL（id の連鎖を持つ）を添える——検索は表示名で当たり、どのフォルダーへ入ったかは
/// id で追える。それ以外の FS は子の境界パスそのもの。
fn sync_copy_destination(
    dest_dir: &crate::domain::virtual_path::VirtualPath,
    name: &str,
) -> Option<String> {
    if dest_dir.is_id_based() {
        return Some(format!(
            "{}/{} ({})",
            dest_dir.address_bar_path(),
            name,
            dest_dir.to_canonical_url()
        ));
    }
    dest_dir
        .join(name)
        .map(|to| to.to_fs_path().to_string_lossy().into_owned())
}

/// 転送系ジョブの `log_subjects`（#1449）: 各項目の表示名とパス、宛先フォルダー。
///
/// 表示名は [`TransferSource::name`]（パスから導かない。フラット id 系 FS でパスは id になる）。
fn transfer_subjects(
    items: &[TransferSource],
    dest: Option<&std::path::Path>,
) -> Option<crate::application::operation_log::OperationSubjects> {
    use crate::application::operation_log::{OperationSubjects, SubjectItem};
    Some(OperationSubjects::new(
        items
            .iter()
            .map(|i| SubjectItem::of(i.name.clone(), &i.path)),
        dest,
    ))
}

/// 転送系ジョブの `resource_keys`（#1475）: 各項目の `(FS, パス)` と宛先の `(FS, パス)`。
///
/// **項目ごとに解く。親フォルダーからは推定しない。** 同じ親を持つ兄弟でも、マウントされた
/// フォルダー / ジャンクションは別のボリュームに解決される（`C:\root\ordinary` は `C:`、
/// `C:\root\mount` は `D:`。`GetVolumePathNameW` はジャンクションを辿った先を返す）。親単位で
/// 使い回すと一方のボリュームが予約集合から抜け、そこを使う別の転送が並走する
/// （PR#2072 レビュー P2）。
///
/// 使い回してよいのは**共有（`Share`）を同じドライブレターで引いたとき**だけ。割り当て済み
/// ドライブは 1 レター ＝ 1 共有で、`L:\a` も `L:\b` も `WNetGetUniversalNameW` の答えの
/// 先頭 2 セグメント（＝共有）が同じになる——ここは推定ではなく、レターの対応が 1 つである
/// ことから決まる。数千件の選択を項目ごとに `WNetGetUniversalNameW`（この開発機の NAS で
/// 1 回 0.3〜3ms）へ回すとディスパッチャがその間塞がるので、この 1 点だけ畳む。ローカル
/// ボリュームの解決（`GetVolumePathNameW` 系）は実 I/O を伴わないので項目ごとに払う。
///
/// 返す集合は重複を畳んである（`scheduler::conflicts` で同じ資源とみなすものは 1 つ）。
/// 畳まなくても正しさは変わらないが、保持中のキーとの線形比較が項目数ぶん増える。
///
/// **`All` は畳む側ではなく畳まれる側を全部飲み込む。** 1 か所でも解決できなければジョブ全体が
/// 「他の全てと競合する」でなければならない（解決失敗は安全側へ倒す規約）。`conflicts` で
/// 「既にある」を判定すると `All` は何とでも競合するので、先に別のキーが入っていると **`All` の
/// ほうが捨てられる**——2026-09-13 の実機検証で `subst` ドライブへの宛先がこの形で消え、
/// `Share` だけを持つジョブとして並走した。
fn transfer_keys<'a>(
    items: impl Iterator<Item = (&'a dyn FileSystem, &'a std::path::Path)>,
    dest_fs: &'a dyn FileSystem,
    dest: &'a std::path::Path,
) -> Vec<ResourceKey> {
    // (FS の番地, ドライブレター) → その FS でそのレターが解決された共有。
    let mut shares_by_drive: Vec<(usize, [u8; 2], ResourceKey)> = Vec::new();
    let mut keys: Vec<ResourceKey> = Vec::new();
    let mut unresolved = false;
    let mut push = |key: ResourceKey| {
        if matches!(key, ResourceKey::All) {
            unresolved = true;
        } else if !keys.iter().any(|k| super::scheduler::conflicts(k, &key)) {
            keys.push(key);
        }
    };
    // 宛先も項目と同じ手順で解く（同じレターの共有なら使い回せる）。
    for (fs, path) in items.chain(std::iter::once((dest_fs, dest))) {
        let fs_addr = fs as *const dyn FileSystem as *const () as usize;
        let drive = drive_letter_of(path);
        let cached = drive.and_then(|d| {
            shares_by_drive
                .iter()
                .find(|(addr, letter, _)| *addr == fs_addr && *letter == d)
                .map(|(_, _, key)| key.clone())
        });
        let key = match cached {
            Some(key) => key,
            None => {
                let key = resource_key_of(fs, path);
                if let (Some(d), ResourceKey::Share(_)) = (drive, &key) {
                    shares_by_drive.push((fs_addr, d, key.clone()));
                }
                key
            }
        };
        push(key);
    }
    if unresolved {
        return vec![ResourceKey::All];
    }
    keys
}

/// `X:\...` の形のパスのドライブレター（大文字小文字を畳んだ 2 バイト）。UNC・相対・
/// クラウドの id はここに当たらず `None`。
fn drive_letter_of(path: &std::path::Path) -> Option<[u8; 2]> {
    let text = path.to_str()?;
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some([bytes[0].to_ascii_uppercase(), b':'])
    } else {
        None
    }
}

/// 件数ベースのジョブ（属性一括変更・ブロック解除）の進捗を 1 件分通知する（#939）。
/// どちらもローカル FS 限定でフラット ID パスが来ない。クラウドへ届くジョブは
/// [`report_named_item_progress`] を使う（#2674）。
///
/// 進捗を通知しないと進捗ダイアログ（＝キャンセルボタン）が生成されず、大量件数を中断できない。
/// バイト量は扱わないため 0 のままとし、件数のみで進捗を表す。
fn report_item_progress(ctx: &JobContext, total: usize, processed: usize, path: &std::path::Path) {
    let current_item_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    report_named_item_progress(ctx, total, processed, current_item_name);
}

/// 表示名が分かっている場合の [`report_item_progress`]（#1427）。
///
/// パスから名前を導けない FS があるため、呼び出し側が実名を持っているならそれを使う
/// ——フラット ID のクラウド（Google Drive / Box）では `file_name()` が file id になり、
/// 進捗ダイアログに `1a2B3c…` と出る。
pub(super) fn report_named_item_progress(
    ctx: &JobContext,
    total: usize,
    processed: usize,
    current_item_name: String,
) {
    (ctx.progress)(ProgressInfo {
        total_items: total,
        processed_items: processed,
        total_bytes: 0,
        processed_bytes: 0,
        current_item_name,
        byte_scope: ByteProgressScope::Item,
    });
}

/// 一括変更ジョブ（属性/タイムスタンプ）が「実際に適用できた対象」を Undo 基盤へ運ぶ（#939）。
///
/// **成否に関わらず**書き出すのが要点で、途中キャンセル・部分失敗のときに適用済み分だけを
/// 取り消せるようにする。これを載せないと、半分だけ変更された状態が履歴に残らず、次の Undo が
/// 「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。`run_job` が `execute` の戻り値に
/// 関わらず `ctx.transfer_undo` を `take()` して完了通知へ載せる契約に乗っている。
///
/// `TransferUndoInfo.items` は copy/move 用の `(src, dest)` 対の枠なので、対象が 1 パスしかない
/// 本ジョブでは同じパスを両側に入れて「適用できたパス」の集合として使う。
fn write_applied_subset(ctx: &JobContext, applied: Vec<PathBuf>, clean: bool) {
    *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
        virtual_trash_fs: None,
        trash_gone: Vec::new(),
        removed_sources: Default::default(),
        ensured_dirs: Default::default(),
        virtual_trashed: Vec::new(),
        links: Default::default(),
        items: applied.into_iter().map(|p| (p.clone(), p)).collect(),
        clean,
        // 属性/タイムスタンプ変更は上書きも move の出所残存も伴わない。
        overwrote: false,
        overwritten: Vec::new(),
        move_source_retained: false,
        changed_any: false,
        deleted_paths: Vec::new(),
        deleted_src_fs: Vec::new(),
        acl_snapshots: Vec::new(),
        descended_placements: std::collections::HashMap::new(),
        descendant_items: Default::default(),
        retained_sources: Default::default(),
        item_src_fs: Vec::new(),
    });
}

/// 生成ジョブが「実際に作った 1 件」を Undo 基盤へ運ぶ（#1079）。
///
/// `TransferUndoInfo.items` は copy/move 用の `(src, dest)` 対の枠なので、生成では
/// `(親ディレクトリ, 生成物の実パス)` を 1 対だけ入れて使う（#939 の一括変更が同じ枠を
/// 「適用できたパス」の集合として再利用しているのと同じ扱い）。**成功時のみ**書き出す
/// ——生成物が無いのに Undo レコードを積むと、`Z` が存在しないパスを削除しにいく。
fn write_created_item(ctx: &JobContext, parent: &std::path::Path, created: PathBuf) {
    *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
        virtual_trash_fs: None,
        trash_gone: Vec::new(),
        removed_sources: Default::default(),
        ensured_dirs: Default::default(),
        virtual_trashed: Vec::new(),
        links: Default::default(),
        items: vec![(parent.to_path_buf(), created)],
        clean: true,
        // 生成は上書きも move の出所残存も伴わない。
        overwrote: false,
        overwritten: Vec::new(),
        move_source_retained: false,
        changed_any: false,
        deleted_paths: Vec::new(),
        deleted_src_fs: Vec::new(),
        acl_snapshots: Vec::new(),
        descended_placements: std::collections::HashMap::new(),
        descendant_items: Default::default(),
        retained_sources: Default::default(),
        item_src_fs: Vec::new(),
    });
}

/// [`write_created_item`] の複数件版（#1365）。`(項目のキー, その項目が属する根)` を項目ごとに
/// 載せる（#2492）。根は値の重複を除いた並び（複数の項目が同じ根に属しうる）。
/// キーは [`create_dirs_entry_key`]。
fn write_created_items(ctx: &JobContext, items: Vec<(PathBuf, PathBuf)>, clean: bool) {
    *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
        virtual_trash_fs: None,
        trash_gone: Vec::new(),
        removed_sources: Default::default(),
        ensured_dirs: Default::default(),
        virtual_trashed: Vec::new(),
        links: Default::default(),
        items,
        clean,
        overwrote: false,
        overwritten: Vec::new(),
        move_source_retained: false,
        changed_any: false,
        deleted_paths: Vec::new(),
        deleted_src_fs: Vec::new(),
        acl_snapshots: Vec::new(),
        descended_placements: std::collections::HashMap::new(),
        descendant_items: Default::default(),
        retained_sources: Default::default(),
        item_src_fs: Vec::new(),
    });
}

fn unsupported_write_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support write operations",
    ))
}

fn unsupported_compress_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support compression operations",
    ))
}

fn unsupported_extract_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support extraction operations",
    ))
}

fn unsupported_link_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support link creation",
    ))
}

pub struct CreateDirJob {
    /// 作成先の**親**（FS 境界パス）。名前と連結せずに持つ（#1855）——フラット id 系では
    /// 連結した綴りから親 id を割り戻せない（Drive は名前に `/` `\` を許す）。
    pub parent_path: PathBuf,
    /// 作るフォルダーの名前。区切りを含んでいてもここでは弾かない——受け付けるかは FS が決める。
    pub name: String,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for CreateDirJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_DIR
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let created = w.create_dir(&self.parent_path, &self.name, self.hwnd)?;
        // **実際に作られた場所**を完了通知へ載せる（#1412）。
        // [`WritableFileSystem::create_dir`] の規約どおり、この中へ子を入れる側は合成した
        // `{親}/{名前}` ではなくこの値を親に使わなければならない——ローカルは正規化後のパス
        // （ドライブ相対 `X:new` → `X:\new`, #958）、id ベースのクラウドは新しく振られた id で、
        // どちらも投入時には分からない。作成に続けて選択項目を移動する経路（#1412）が
        // 宛先としてこれを引く。
        //
        // 履歴側も、記録する `OperationRecord::Create` をこの値で確定する（#2344。
        // `undo_controller::build_create_dir_record`）。管理者の権限が要る場所ではシェルの
        // 作り直しで `名前 (2)` になりうるので、`(親, 実パス)` の対の形を変えないこと。
        write_created_item(ctx, &self.parent_path, created);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let path = crate::domain::fs_boundary_path::join_child(&self.parent_path, &self.name);
        Some(OperationSubjects::new(
            [SubjectItem::of(self.name.clone(), &path)],
            None,
        ))
    }

    /// 実績は `(親, 作ったもの)`（`write_created_item`）なので、既定の照合は当たらない。
    /// 合成した `{親}/{名前}` は、id ベースのクラウドでは存在しないパスで、ローカルでもシェルの
    /// 作り直し（`名前 (2)`, #2344）で別の既存フォルダーを指しうる。作ったもので置き換える
    /// （`CreateFileJob` と同じ。PR レビュー P2）。
    fn land_subjects(
        &self,
        subjects: &mut crate::application::operation_log::OperationSubjects,
        landed: &TransferUndoInfo,
    ) {
        if let Some((_, created)) = landed.items.first()
            && let Some(item) = subjects.items.first_mut()
        {
            let path = created.to_string_lossy().into_owned();
            // 名前はパスから導かない（id ベースのクラウドでは id になる）。宣言した名前を残す。
            item.path = path;
        }
    }
}

/// 一括フォルダー作成ジョブの結果（#1365）。完了トーストの材料で、ジョブが書き、
/// presentation が完了通知の受信時に読む（`Arc<Mutex<_>>` で共有する）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateDirsOutcome {
    /// 新規に作ったフォルダーの総数（中間を含む）。
    pub created: usize,
    /// 葉まで既に在った項目の数。
    pub skipped: usize,
    /// 失敗した項目。`(項目の表示（セグメントを `\` で連結）, エラー文言)`。
    pub failed: Vec<(String, String)>,
    /// 項目が 1 つだけで、それを末端まで解決できたときの**各段の実パス**（親に近い順。作った・
    /// 既にあったを問わない）。1 項目の階層入力（`a\b\c`）に続く「開く」「選択項目を移動」が
    /// 宛先に使う——Undo の根（`transfer_undo`）は最上位の新しい段なので、宛先には使えない。
    ///
    /// 末端だけでなく中間の段も持つのは、id ベースのクラウド（Google Drive / Box）の場所が
    /// **祖先ごとに実 id を持つ鎖**だから。中間を名前で組むと、`..` やパンくずで戻った先が
    /// 存在しない id を列挙する。
    pub chain: Option<Vec<PathBuf>>,
}

/// 1 項目（親からの階層セグメント列）を作った結果。
struct CreateDirsEntryResult {
    /// この項目で新規に作った段の数。
    created: usize,
    /// 最初に新規になった段のパス（その下の段は一緒に消えるので数えない）。
    root: Option<PathBuf>,
    /// 失敗の原因。途中まで作れていても `created` / `root` は有効。
    error: Option<AppError>,
    /// 解決できた段の実パス（親に近い順）。失敗した項目では途中までしか無い。
    chain: Vec<PathBuf>,
}

/// 複数の階層パスをまとめて作るジョブ（#1365）。`entries` の各項目は親からのセグメント列。
///
/// 段ごとに「既にあるか」を `resolve_existing` → `try_exists` で確かめ、無い段だけ
/// `create_dir` する。**次の段の親には `create_dir` の戻り値を使う**——合成パスは id ベースの
/// FS では無効（[`CreateDirJob`] の同種の注意を参照）。1 項目の失敗は他の項目を止めない。
pub struct CreateDirsJob {
    /// 作成先の**親**（FS 境界パス）。
    pub parent_path: PathBuf,
    pub entries: Vec<Vec<String>>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// 結果の受け渡し先。ジョブ終了時（成否・キャンセルを問わず）に書く。
    pub outcome: Arc<std::sync::Mutex<CreateDirsOutcome>>,
}

impl CreateDirsJob {
    fn create_entry(
        &self,
        w: &dyn crate::domain::file_system::WritableFileSystem,
        segments: &[String],
    ) -> CreateDirsEntryResult {
        let mut result = CreateDirsEntryResult {
            created: 0,
            root: None,
            error: None,
            chain: Vec::with_capacity(segments.len()),
        };
        let mut current = self.parent_path.clone();
        for seg in segments {
            match self.step(w, &current, seg) {
                Ok((next, is_new)) => {
                    if is_new {
                        result.created += 1;
                        if result.root.is_none() {
                            result.root = Some(next.clone());
                        }
                    }
                    result.chain.push(next.clone());
                    current = next;
                }
                Err(e) => {
                    result.error = Some(e);
                    break;
                }
            }
        }
        result
    }

    /// `dir` の下の `seg` を解決する。戻り値は `(その段のパス, 新規に作ったか)`。
    fn step(
        &self,
        w: &dyn crate::domain::file_system::WritableFileSystem,
        dir: &std::path::Path,
        seg: &str,
    ) -> Result<(PathBuf, bool), AppError> {
        if let Some(p) = w.resolve_existing(dir, seg)? {
            // id ベースの FS（Google Drive / Box）は同名の**ファイル**も返す。フォルダーで
            // なければ、その下へは作れない（下の `try_exists` の分岐と同じ扱い）。
            if !self.fs.get_item(&p)?.is_dir() {
                return Err(AppError::AlreadyExists(seg.to_string()));
            }
            return Ok((p, false));
        }
        let target = crate::domain::fs_boundary_path::join_child(dir, seg);
        if self.fs.try_exists(&target)? {
            // 同名のファイルがあるなら、その下へは作れない。
            if !self.fs.get_item(&target)?.is_dir() {
                return Err(AppError::AlreadyExists(seg.to_string()));
            }
            return Ok((target, false));
        }
        match w.create_dir(dir, seg, self.hwnd) {
            Ok(created) => Ok((created, true)),
            // パスベースの FS では合成パスが有効なので、競合で先に作られていても続けられる。
            // id ベース（作成前に実体が要る FS）では合成パスが無効なので失敗にする。
            Err(AppError::AlreadyExists(_)) if !w.requires_create_before_write() => {
                Ok((target, false))
            }
            Err(e) => Err(e),
        }
    }
}

/// `path` が `base` 自身かその配下か（大文字小文字を区別しない）。
///
/// 解釈時の重複除去は大文字小文字を区別しないが、`A | a\b` は別項目として残り、2 つめの項目は
/// 既存の `A` を**入力の綴り** `a` で辿る。`Path::starts_with` は大文字小文字を区別するので、
/// `…\a\b` を `…\A` の配下と見られず根が入れ子になる（Undo が先に `A` を消して `a\b` を見失う）。
fn is_within_ignoring_case(path: &std::path::Path, base: &std::path::Path) -> bool {
    let lower = |p: &std::path::Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    lower(path).starts_with(lower(base))
}

/// 一括作成の項目（親からのセグメント列）の**同一性キー**（#2492）。`parent` へ各セグメントを
/// [`join_child`](crate::domain::fs_boundary_path::join_child) で順に繋いだパス。
///
/// 実在パスではない——シェルの作り直し（#2344）で実パスは `A (2)` などになりうるし、id ベースの
/// FS では合成パスは無効。ジョブが実績へ載せる側と、履歴が項目を引く側で同じ値を作るためだけの
/// キーで、そこ以外では使わない。
pub(crate) fn create_dirs_entry_key(parent: &std::path::Path, segments: &[String]) -> PathBuf {
    segments.iter().fold(parent.to_path_buf(), |p, s| {
        crate::domain::fs_boundary_path::join_child(&p, s)
    })
}

impl FileJob for CreateDirsJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_DIRS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let mut outcome = CreateDirsOutcome::default();
        let mut roots: Vec<PathBuf> = Vec::new();
        // `(項目のキー, その項目が属する根)`。何も作らず根にも属さない項目は載せない。
        let mut items: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut first_error: Option<AppError> = None;
        let mut cancelled = false;
        for segments in &self.entries {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            let r = self.create_entry(w, segments);
            outcome.created += r.created;
            // 前の項目が作った根の配下（`a` の後の `a\b`）は根に数えない。Undo は根ごとに
            // ごみ箱へ送るので、入れ子のまま載せると先に `a` が消えた後で `a\b` を探して失敗する。
            let owner = match r.root {
                Some(root) => match roots
                    .iter()
                    .find(|known| is_within_ignoring_case(&root, known))
                {
                    Some(known) => Some(known.clone()),
                    None => {
                        roots.push(root.clone());
                        Some(root)
                    }
                },
                // 何も新規に作らなかった項目（`a\x` の後の `a`）も、辿った段が既知の根の配下なら
                // その根に属する。
                None => r
                    .chain
                    .iter()
                    .find_map(|p| roots.iter().find(|known| is_within_ignoring_case(p, known)))
                    .cloned(),
            };
            if let Some(owner) = owner {
                items.push((create_dirs_entry_key(&self.parent_path, segments), owner));
            }
            if self.entries.len() == 1 && r.error.is_none() {
                outcome.chain = Some(r.chain);
            }
            match r.error {
                Some(e) => {
                    outcome.failed.push((segments.join("\\"), e.to_string()));
                    first_error.get_or_insert(e);
                }
                None if r.created == 0 => outcome.skipped += 1,
                None => {}
            }
        }
        // 実績は成否・キャンセルに関わらず書く。途中までの作成も履歴に残さないと、
        // 次の Undo が 1 つ前の操作を取り消してしまう（厳密逆順の破れ）。
        if !items.is_empty() {
            write_created_items(ctx, items, outcome.failed.is_empty());
        }
        *self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = outcome;
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.entries.iter().map(|segments| {
            let path = create_dirs_entry_key(&self.parent_path, segments);
            SubjectItem::of(segments.join("\\"), &path)
        });
        Some(OperationSubjects::new(items, None))
    }

    /// 既定の照合を使わない。実績は `(項目のキー, その項目を持つ最上位の新しいフォルダー)` で、
    /// 右は「着地した先」ではない——既定のままだと `C:\w\a\b → C:\w\a` のように、行き先へ
    /// 最上位のフォルダーを書いてしまう。項目のパスは宣言（投入時に確定した段の列）のまま残す。
    fn land_subjects(
        &self,
        _subjects: &mut crate::application::operation_log::OperationSubjects,
        _landed: &TransferUndoInfo,
    ) {
    }
}

/// 空ファイルを 1 つ作るジョブ。一意名（`New File (2)` …）の解決も**このジョブが行う**。
///
/// 解決は `exists` / `resolve_existing` の呼び出しで、クラウド FS では同期化された HTTP に
/// なる。#541 で presentation 側（UI スレッド）へ出していたが、SharePoint では site/drive
/// 解決込みで 1 回の判定が複数往復し、同名が増えるほどループするため UI が数秒固まっていた
/// （#1079）。ワーカースレッドへ戻したうえで、**実際に作られたパスを完了通知へ載せる**
/// （[`write_created_item`]）ことで、#541 の要件「Undo が生成物を特定できる」を保つ。
/// 合成パスではなく FS が返した実パスなので、id 系クラウド（Box/GD）でも正確になった。
pub struct CreateFileJob {
    pub parent_path: PathBuf,
    /// 作成するファイルの**基底名**（通常 `New File`）。同名が既にあれば `(2)`, `(3)` … を
    /// 付けて衝突を避ける。Redo（#541）も解決済みの名前を基底として渡すため、Undo 後に
    /// 同名が再び現れていれば安全側で採番される。
    pub base_name: String,
    pub fs: Arc<dyn FileSystem>,
    /// シェルが確認・昇格の UI を出すときの親ウィンドウ（#2344）。
    pub hwnd: Option<isize>,
}

impl FileJob for CreateFileJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FILE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let name = resolve_unique_name(&self.base_name, |n| {
            name_exists(self.fs.as_ref(), &self.parent_path, n)
        });
        let created = w.create_file(&self.parent_path, &name, self.hwnd)?;
        write_created_item(ctx, &self.parent_path, created);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // 一意名の解決は実行時（I/O を伴う）なので、ここでは基底名で宣言し、実際に作った
        // ものは `land_subjects` で差し替える。
        let path = crate::domain::fs_boundary_path::join_child(&self.parent_path, &self.base_name);
        Some(OperationSubjects::new(
            [SubjectItem::of(self.base_name.clone(), &path)],
            None,
        ))
    }

    /// 実績は `(親, 作ったもの)`（`write_created_item`）なので、既定の照合は当たらない。
    /// 作ったもの（`New File (2).txt` のような実際の名前）で項目を置き換える。
    fn land_subjects(
        &self,
        subjects: &mut crate::application::operation_log::OperationSubjects,
        landed: &TransferUndoInfo,
    ) {
        if let Some((_, created)) = landed.items.first()
            && let Some(item) = subjects.items.first_mut()
        {
            *item = crate::application::operation_log::SubjectItem::named_by_path(created);
        }
    }
}

/// シェルの「新規作成」テンプレートからファイルを生成するジョブ（#884）。ローカル物理パス専用
/// （テンプレートの実体書き込みは `infrastructure::shell_new` が `std::fs` で行う）。`dest` は
/// 呼び出し側で一意化済みのフルパス。
pub struct CreateFromTemplateJob {
    pub template: crate::domain::shell_new::ShellNewTemplate,
    pub dest: PathBuf,
}

impl FileJob for CreateFromTemplateJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FROM_TEMPLATE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        match crate::infrastructure::shell_new::create_from_template(&self.template, &self.dest) {
            Ok(()) => Ok(()),
            Err(e) => {
                // 作りかけを消せずに残したら、生成物として実績へ載せる（失敗でも履歴が拾えるように。
                // `record_template_result` と同じ理由。PR#2694 レビュー P2 の再指摘）。
                if e.left_behind
                    && let Some(parent) = self.dest.parent()
                {
                    write_created_item(ctx, parent, self.dest.clone());
                }
                Err(e.error)
            }
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.dest)],
            None,
        ))
    }
}

/// 一括ファイル作成（#2678）の 1 件の結果を、実績（`items`）と完了トーストの材料（`outcome`）へ
/// 振り分ける。失敗ならその失敗を返す。
///
/// **失敗でも作りかけを残した項目は実績へ載せる**（`TemplateCreateError::left_behind`）。後始末の
/// 削除まで失敗した宛先は実在しうる自分の生成物で、載せないと変更が履歴から漏れ、全件がこの形で
/// 失敗したときに次の Undo が 1 つ前の別の操作を取り消す（PR#2694 レビュー P2 の再指摘）。載せた
/// 項目は Undo がごみ箱へ送る。失敗の数え方は変えない（トーストは失敗として知らせる）。
pub(crate) fn record_template_result(
    result: Result<(), crate::infrastructure::shell_new::TemplateCreateError>,
    dest: &std::path::Path,
    items: &mut Vec<(PathBuf, PathBuf)>,
    outcome: &mut CreateFilesOutcome,
) -> Result<(), AppError> {
    match result {
        Ok(()) => {
            outcome.created += 1;
            items.push((dest.to_path_buf(), dest.to_path_buf()));
            Ok(())
        }
        Err(e) => {
            if e.left_behind {
                items.push((dest.to_path_buf(), dest.to_path_buf()));
            }
            let name = dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            outcome.failed.push((name, e.error.to_string()));
            Err(e.error)
        }
    }
}

/// 一括ファイル作成ジョブの結果（#2678）。完了トーストの材料で、ジョブが書き、
/// presentation が完了通知の受信時に読む（`Arc<Mutex<_>>` で共有する）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateFilesOutcome {
    /// 新規に作ったファイルの数。
    pub created: usize,
    /// 失敗した項目。`(名前, エラー文言)`。
    pub failed: Vec<(String, String)>,
}

/// ShellNew テンプレートから、確定済みの名前列でファイルを一括作成するジョブ（#2678）。
/// ローカル物理パス専用（[`CreateFromTemplateJob`] と同じ）。既存の名前は上書きせず
/// （`create_from_template` が失敗を返す）、その項目だけ失敗に数えて続行する。
pub struct CreateFilesFromTemplateJob {
    pub template: crate::domain::shell_new::ShellNewTemplate,
    pub parent: PathBuf,
    pub names: Vec<String>,
    pub outcome: Arc<std::sync::Mutex<CreateFilesOutcome>>,
}

impl FileJob for CreateFilesFromTemplateJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FILES_FROM_TEMPLATE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut outcome = CreateFilesOutcome::default();
        let mut items: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut first_error: Option<AppError> = None;
        let mut cancelled = false;
        for name in &self.names {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            let dest = self.parent.join(name);
            let result =
                crate::infrastructure::shell_new::create_from_template(&self.template, &dest);
            if let Err(e) = record_template_result(result, &dest, &mut items, &mut outcome) {
                first_error.get_or_insert(e);
            }
        }
        // 実績は成否・キャンセルに関わらず書く（途中までの作成も履歴に残す。`CreateDirsJob` と同じ）。
        if !items.is_empty() {
            write_created_items(ctx, items, outcome.failed.is_empty() && !cancelled);
        }
        *self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = outcome;
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .names
            .iter()
            .map(|name| SubjectItem::of(name.clone(), &self.parent.join(name)));
        Some(OperationSubjects::new(items, None))
    }
}

/// ショートカット（`.lnk`）を生成するジョブ（#590）。`items` は `(リンク先, 生成する .lnk のフルパス)`。
/// ローカル物理パス専用。COM はワーカースレッドの `ComScope` で初期化済み。
pub struct CreateShortcutsJob {
    pub items: Vec<(PathBuf, PathBuf)>,
}

impl FileJob for CreateShortcutsJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_SHORTCUTS
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        for (target, lnk) in &self.items {
            crate::infrastructure::shortcut::create_shortcut(target, lnk)?;
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .items
            .iter()
            .map(|(_target, lnk)| SubjectItem::named_by_path(lnk));
        Some(OperationSubjects::new(items, None))
    }
}

/// 1 件のリンクをどこへ置くか（衝突解決の結果）。
enum LinkPlacement {
    /// この名前で新しく作る（衝突なし、または「両方残す」の別名）。
    Fresh(String),
    /// 既存の項目を置き換える（「上書き」）。`existing` は置き換える項目の境界パス。
    Replace {
        existing: PathBuf,
        /// 既存が reparse point でない実フォルダーか。実フォルダーだけは `remove_empty_dir`
        /// で消す（空でなければ失敗＝木を消さない）。
        existing_is_plain_dir: bool,
    },
}

/// 作ったリンクのパスと、作成直後の控え（取れなければ `None`。#2369）。
type LinkPlaced = (PathBuf, Option<LinkIdentity>);

/// 既存の項目をリンクで置き換える。**作成が失敗しても既存を失わない順序**で行う
/// （PR#2095 レビュー P1）。
///
/// 1. 既存を一時名（`{名前}.replaced`, 既存と衝突しない）へ改名して退避する。
/// 2. 空いた名前でリンクを作る。失敗したら退避を元の名前へ戻してエラーを返す
///    ——`create_link` は特権不足（1314）・別ボリューム（17）・通常の I/O で普通に失敗する
///    ので、先に既存を消す順序では「上書きを選んだだけで既存が消え、宛先に何も残らない」。
/// 3. 退避を消す。実フォルダーは `remove_empty_dir`（空でなければ失敗）、それ以外
///    （ファイル・ファイルリンク・ジャンクション / フォルダーへのシンボリックリンク）は
///    昇格しない恒久削除（[`delete_permanently_without_elevation`]。#2368）——reparse point を
///    こちらへ回すのは `remove_empty_dir` が #1402 の安全弁で reparse point を拒むからで、
///    恒久削除はリンク自体だけを消す（`reparse_point_tests`）。
///    消せなければ作ったリンクを消し、退避を元の名前へ戻してエラーを返す（中身のある
///    フォルダーは木を消さずに残る）。
///
/// 戻し（2・3 の巻き戻し）が失敗した場合は、元の失敗を [`AppError::LinkReplaceKeptAside`] で
/// 包んで返す（#2359）。既存は一時名で残るので失われはしないが、元の失敗（例「アクセスが
/// 拒否されました」）だけを返すと、利用者は自分のファイルが一時名に変わったことを知る手段が
/// 無い。戻し先が埋まるのは現実に起きる——ジャンクションの器を消せずに残したとき（実測。
/// `local_filesystem::link::create_junction`）や、巻き戻しの間に他のプロセスが同じ名前を
/// 作ったとき。戻しは上書きしない改名（`MoveFileExW`）なので、埋まっていれば
/// `AlreadyExists` で失敗する（シェル経由だった頃は `FOF_RENAMEONCOLLISION` で黙って
/// `名前 (2)` になっていた）。
///
/// # 巻き戻しで消せなかったリンク（#2362）
///
/// 3 の巻き戻しで作ったリンク自体も消せなかったときは、リンクが元の名前を塞ぐので戻しは必ず
/// 失敗し、同じく既存の一時名を知らせる。**このリンクは実在するので、エラーの 2 要素目で
/// 呼び出し側へ返す**——呼び出し側は Undo の実績（`created`）へ載せ、取り消せるようにする。
/// 返さないと、利用者の手元に「Undo できないリンク」が残る。返すのは削除が失敗し、戻しも
/// 失敗し、元の名前にあるものが作ったリンク自身だと照合できた（[`LinkPresence::InPlace`]）か、
/// 照会が失敗して判定できない（[`LinkPresence::Unknown`]）が作成直後の控えはあるときだけ——
/// 戻せたならその名前にあるのは既存で、消えた後に他のプロセスが作った項目でもありうるから。
/// 判定不能でも控えがあれば載せ、Undo 時に控えと再照合する（#2369）。控えが無い判定不能は
/// 同一性を確かめる手段が無いので載せない。返す控えは `LinkIdentity` で、成功時のリンクの控えと
/// 同じ形で返す。Undo はリンクを消すだけで、既存は一時名のまま残る
/// （一時名はエラーで知らせてある）。返すときは、エラーの `link_left` にもリンクを消せなかった
/// 理由を入れ、元の名前にあるのが作ったリンク（判定不能なら「残っている可能性」）であることを
/// 文言で知らせる（#2365・#2369。Undo で消せるかは呼び出し側が Redo かどうかで
/// `undoable` に確定する。#2380）。
///
/// 到達は実測済み（`elevation_probe::probe_link_replace_both_deletes_fail`）: 親が「作成は
/// できるが削除はできない」ACL で既存だけに明示の権限がある場所では、作ったリンクは親の ACE を
/// 継承して DELETE を持たず、昇格しない削除なので消せない（`ItemsNotDeletedAccessDenied`。
/// 以前はシェルの昇格確認が出た。#2368）。そこへ退避の後に他のプロセスが退避を共有削除なしで
/// 開くと、3 も `ItemsNotDeletedInUse` で失敗する。
///
/// # 退避と戻しは昇格させない（#2347）
///
/// 改名は [`rename_without_elevation`] で行う。リンクの作成は直接 API で昇格できない
/// （`docs/dev/specs/operations/elevation.md` §6）ので、シェル経由の改名で退避すると、管理者の
/// 権限が要る場所では「確認と UAC（退避）→ 作成がアクセス拒否 → 確認と UAC（戻し）」となり、
/// 利用者が 2 回承認しても何も起きない（戻しを拒めば既存が一時名のまま残る）。昇格しない
/// 改名なら退避の時点でアクセス拒否になり、既存に触れずに止まる。
///
/// 代償: 保護されていない場所でも、既存を他のプロセスが開いていて改名できないときはシェルの
/// 再試行 UI を出さずに失敗する（使用中なら保持者を名指しする。#1348）。
///
/// 退避の削除と、巻き戻しで作ったリンクを撤去する削除も同じ理由で昇格させない（#2368）。
/// どちらも [`delete_permanently_without_elevation`] で行う。通常の恒久削除は、アクセス拒否で
/// 残った項目をシェルの昇格確認（UAC）つきで再試行するが、承認してもリンクは作れないので
/// ここでは意味が無い。1 パス目（シェル経由）は同じなので、reparse point はリンク自体だけを
/// 消し、使用中なら保持者を名指しする点は変わらない。
///
/// [`rename_without_elevation`]: crate::domain::file_system::WritableFileSystem::rename_without_elevation
/// [`delete_permanently_without_elevation`]: crate::domain::file_system::WritableFileSystem::delete_permanently_without_elevation
#[allow(clippy::too_many_arguments)]
fn replace_existing_with_link(
    w: &dyn crate::domain::file_system::WritableFileSystem,
    dest_fs: &dyn FileSystem,
    dest_dir: &std::path::Path,
    dest_name: &str,
    existing: &std::path::Path,
    existing_is_plain_dir: bool,
    target: &std::path::Path,
    kind: crate::domain::link::LinkKind,
) -> Result<LinkPlaced, (AppError, Option<(PathBuf, LinkIdentity)>)> {
    let backup_name = resolve_unique_name(&format!("{dest_name}.replaced"), |n| {
        name_exists(dest_fs, dest_dir, n)
    });
    w.rename_without_elevation(existing, &backup_name)
        .map_err(|e| (e, None))?;
    let backup = crate::domain::fs_boundary_path::join_child(dest_dir, &backup_name);
    // 退避を元の名前へ戻し、利用者へ返すエラーを決める。戻せなければ、既存がどの名前で
    // 残っているかを `cause` に添える。
    let restore = |why: &str, cause: AppError| -> AppError {
        match w.rename_without_elevation(&backup, dest_name) {
            Ok(()) => cause,
            Err(e) => {
                log::error!(
                    "リンク作成の置き換えを巻き戻せない（{why}）: {} を {} へ戻せず: {e}（元の失敗: {cause}）",
                    backup.display(),
                    dest_name
                );
                AppError::LinkReplaceKeptAside {
                    name: dest_name.to_string(),
                    kept_as: backup_name.clone(),
                    cause: std::sync::Arc::new(cause),
                    link_left: None,
                }
            }
        }
    };

    let link = match w.create_link(dest_dir, dest_name, target, kind) {
        Ok(link) => link,
        Err(e) => return Err((restore("リンクの作成に失敗", e), None)),
    };
    // 巻き戻しでリンクを消せなかったとき、元の名前にあるのがこのリンク自身かを照合するための
    // 控え（#2362）。取れなければ `None`（照合できない＝判定不能として扱う）。Undo 時の
    // 再照合にも使うので成功時も返す（#2369）。
    let created = dest_fs
        .get_item(&link)
        .ok()
        .as_ref()
        .and_then(LinkIdentity::of);

    let removed = if existing_is_plain_dir {
        match w.remove_empty_dir(&backup) {
            Ok(EmptyDirRemoval::Removed) => Ok(()),
            Ok(EmptyDirRemoval::Unsupported) => Err(AppError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "File system cannot replace a directory with a link",
            ))),
            Err(e) => Err(e),
        }
    } else {
        w.delete_permanently_without_elevation(std::slice::from_ref(&backup))
    };
    if let Err(e) = removed {
        let link_removal_error = match w
            .delete_permanently_without_elevation(std::slice::from_ref(&link))
        {
            Ok(()) => None,
            Err(undo_err) => {
                log::error!(
                    "リンク作成の置き換えを巻き戻せない（既存を消せなかった）: 作ったリンク {} を消せず: {undo_err}",
                    link.display()
                );
                Some(undo_err)
            }
        };
        let mut err = restore("既存を消せなかった", e);
        // 戻せたならその名前にあるのは既存なので、リンクとして載せると Undo が既存をごみ箱へ
        // 送る。戻せなかったときだけ、そこにあるのが作ったリンク自身かを確かめる。
        let presence = if link_removal_error.is_some()
            && matches!(err, AppError::LinkReplaceKeptAside { .. })
        {
            Some(link_presence(dest_fs, &link, created.as_ref()))
        } else {
            None
        };
        // 判定不能でも控えがあれば載せる（Undo 時に再照合する。#2369）。控えが無ければ載せない。
        let survivor = match (presence, created) {
            (Some(LinkPresence::InPlace | LinkPresence::Unknown), Some(identity)) => {
                Some((link, identity))
            }
            _ => None,
        };
        // 残ったリンクは実績に載るので、元の名前にあるのが作ったリンク（判定不能なら残って
        // いる可能性）であることと、消せなかった理由を文言にも添える（#2365・#2369）。載らない
        // ときは添えない。Undo で消せるかは Redo かどうかで決まる（Redo の失敗は履歴に載らない）ので、
        // 呼び出し側が `undoable` を確定する（#2380）。
        if survivor.is_some()
            && let (AppError::LinkReplaceKeptAside { link_left, .. }, Some(undo_err)) =
                (&mut err, link_removal_error)
        {
            *link_left = Some(crate::domain::error::LeftLink {
                cause: std::sync::Arc::new(undo_err),
                undoable: true,
                confirmed: presence == Some(LinkPresence::InPlace),
            });
        }
        return Err((err, survivor));
    }
    Ok((link, created))
}

/// 巻き戻しで撤去に失敗したリンクが、元の名前にまだ残っているか（#2362・#2369）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkPresence {
    /// 作成直後の控えと一致する項目がある（作ったリンク自身）。
    InPlace,
    /// 確かに無い、または別の項目に入れ替わっている。
    Gone,
    /// 判定できない（照会自体が失敗した・控えが無い）。
    Unknown,
}

/// 巻き戻しで撤去に失敗したリンクが、元の名前に残っているかを照合する（#2362・#2369）。
///
/// **削除の `Err` は「消えていない」の証明にならない**（シェルの失敗は残存の確認より先に返る。
/// `crud::run_delete_into`）。消えた後に他のプロセスが同じ名前で作った項目を載せると、Undo が
/// それをごみ箱へ送る（Undo は記録したパスを再照合しない）。そこで作成直後に控えた `created` と
/// 今の項目を [`LinkIdentity::matches`] で照合する:
///
/// - 同じ項目 → [`LinkPresence::InPlace`]。
/// - 確かに無い（`PathNotFound`）・別の項目 → [`LinkPresence::Gone`]。
/// - 照会自体が失敗した・控えが無い（今の項目を照合できない）→ [`LinkPresence::Unknown`]。
///   呼び出し側は、控えがあれば Undo 時の再照合に委ねて実績へ載せる（#2369）。
fn link_presence(
    dest_fs: &dyn FileSystem,
    link: &std::path::Path,
    created: Option<&LinkIdentity>,
) -> LinkPresence {
    let now = match dest_fs.get_item(link) {
        Ok(now) => now,
        Err(e) => {
            if matches!(e.root_cause(), AppError::PathNotFound(_)) {
                return LinkPresence::Gone;
            }
            log::warn!(
                "巻き戻しで残ったリンクの照会に失敗（残っているか判定できない）: {}: {e}",
                link.display()
            );
            return LinkPresence::Unknown;
        }
    };
    match created {
        Some(created) if created.matches(&now) => LinkPresence::InPlace,
        Some(_) => LinkPresence::Gone,
        None => LinkPresence::Unknown,
    }
}

/// リンク（シンボリックリンク / ハードリンク / ジャンクション）を作るジョブ（#1342）。
///
/// 実績は**成否に関わらず**書く（`run_job` が `execute` の戻り値に関わらず
/// `ctx.transfer_undo` を取り出す契約に乗る。理由は [`BatchRenameJob`] と同じ——途中失敗でも
/// そこまでに作ったリンクは実在するので、Undo 基盤に渡さないと取り消せなくなる）。
///
/// Overwrite は既存がファイル・リンク（reparse point）・空フォルダーのときだけ置き換え、中身のある
/// フォルダーは失敗させる（木を消さない）。置き換えは [`replace_existing_with_link`] が
/// **作成が失敗しても既存を失わない順序**で行い、リンク先そのものを置き換える要求は
/// [`AppError::LinkReplacesSource`] で断る。
pub struct CreateLinksJob {
    pub items: Vec<TransferSource>,
    pub dest_dir: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub mode: crate::domain::link::LinkMode,
    pub unattended: Option<UnattendedPolicy>,
    pub timestamp_tolerance: TimestampTolerance,
    /// 失敗した回の実績（作れたリンク・巻き戻しで残ったリンク）が Undo 履歴に載るか（#2365）。
    /// 通常の作成は載る（`undo_controller::build_link_record`）。Redo は載らない——失敗した
    /// Redo は記録を redo 側へ戻すだけ（`split_history_outcome`）。載らないのに残ったリンクを
    /// 「元に戻すで消せる」と案内すると、Undo は何もしないか別の操作を取り消す。
    pub failure_recorded_for_undo: bool,
}

impl FileJob for CreateLinksJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_LINKS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.dest_fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        if !w.supports_link_creation() {
            return Err(unsupported_link_err());
        }

        let mut conflict = ConflictResolver::for_policy(
            ctx.ui,
            self.items.len() > 1,
            self.unattended,
            self.timestamp_tolerance,
        );

        let total = self.items.len();
        let mut created: Vec<(PathBuf, PathBuf)> = Vec::new();
        // 作ったリンクの作成直後の控え（#2369）。取れなかったリンクはキーが無い。
        let mut identities: std::collections::HashMap<PathBuf, LinkIdentity> =
            std::collections::HashMap::new();
        let mut overwrote = false;
        // 置き換えに成功したリンクのパス（#2380）。
        let mut overwritten: Vec<PathBuf> = Vec::new();
        let mut error = None;

        for (i, item) in self.items.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                error = Some(AppError::OperationCancelled);
                break;
            }
            report_named_item_progress(ctx, total, i, item.name.clone());

            let dest_name: &str = item.dest_name.as_deref().unwrap_or(&item.name);

            let source_item = match item.fs.get_item(&item.path) {
                Ok(fi) => fi,
                Err(e) => {
                    error = Some(e);
                    break;
                }
            };
            let is_dir = source_item.is_dir();

            let placement = if name_exists(self.dest_fs.as_ref(), &self.dest_dir, dest_name) {
                let existing =
                    crate::domain::fs_boundary_path::join_child(&self.dest_dir, dest_name);
                let dest_item = self.dest_fs.get_item(&existing).ok();
                let info = if conflict.needs_conflict_info() {
                    let source = ConflictSide::of(&source_item);
                    let dest = dest_item.as_ref().map(ConflictSide::of).unwrap_or_default();
                    let info = ConflictInfo::new(dest_name, source, dest);
                    match &dest_item {
                        Some(fi) => info.with_dest_name(fi.name.clone()),
                        None => info,
                    }
                } else {
                    ConflictInfo::named(dest_name)
                };
                match conflict.resolve(&info) {
                    ConflictResolution::Overwrite => {
                        // **リンク先そのものは置き換えない**（PR#2095 レビュー P1）。1 ペインの
                        // 宛先初期値は出所のフォルダー自身なので、既定のまま「上書き」を選ぶと
                        // `existing` が選択元になる——ハードリンクなら元を消して作成に失敗し、
                        // シンボリックリンクなら元が自己参照リンクに化ける。名前の同一視は
                        // FS に委ねる（`canonicalize_path` が実際の綴りへ寄せる）。
                        let same_fs = is_same_filesystem(item.fs.as_ref(), self.dest_fs.as_ref());
                        if same_fs
                            && self.dest_fs.canonicalize_path(&existing)
                                == item.fs.canonicalize_path(&item.path)
                        {
                            error = Some(AppError::LinkReplacesSource(dest_name.to_string()));
                            break;
                        }
                        LinkPlacement::Replace {
                            existing,
                            existing_is_plain_dir: dest_item
                                .as_ref()
                                .is_some_and(|fi| fi.is_dir() && !fi.is_reparse_point()),
                        }
                    }
                    ConflictResolution::KeepBoth => {
                        LinkPlacement::Fresh(resolve_duplicate_name(dest_name, |n| {
                            name_exists(self.dest_fs.as_ref(), &self.dest_dir, n)
                        }))
                    }
                    ConflictResolution::Skip => continue,
                    ConflictResolution::Cancel => {
                        error = Some(AppError::OperationCancelled);
                        break;
                    }
                }
            } else {
                LinkPlacement::Fresh(dest_name.to_string())
            };

            let kind = self.mode.kind_for(is_dir);
            let outcome = match placement {
                LinkPlacement::Fresh(link_name) => w
                    .create_link(&self.dest_dir, &link_name, &item.path, kind)
                    .map(|link| {
                        let identity = self
                            .dest_fs
                            .get_item(&link)
                            .ok()
                            .as_ref()
                            .and_then(LinkIdentity::of);
                        (link, identity)
                    }),
                LinkPlacement::Replace {
                    existing,
                    existing_is_plain_dir,
                } => {
                    match replace_existing_with_link(
                        w,
                        self.dest_fs.as_ref(),
                        &self.dest_dir,
                        dest_name,
                        &existing,
                        existing_is_plain_dir,
                        &item.path,
                        kind,
                    ) {
                        // 置き換えに成功したときだけ「上書きした」と数える。失敗した回は既存を
                        // 元の名前（戻せなければ一時名）に残してあるので、何も失っていない。
                        Ok(placed) => {
                            overwrote = true;
                            // 置き換えたのがこのジョブ自身の作ったリンク（同名の出所を 2 つ
                            // 選んだ）なら、失ったのは自分の作ったものだけで、今あるリンクを消せば
                            // 元に戻る。戻せない上書きには数えない（#2380）。綴りの違う同名
                            // （大文字小文字）は一致しないので上書きに数える＝取り消さない側へ倒れる。
                            if !created.iter().any(|(_, link)| *link == placed.0) {
                                overwritten.push(placed.0.clone());
                            }
                            Ok(placed)
                        }
                        // 巻き戻しで消せずに残ったリンクは実在するので、失敗でも実績に載せて
                        // Undo で消せるようにする（#2362）。
                        Err((mut e, survivor)) => {
                            // 同じ名前で先に置き換えが成功していると、そのパスは履歴から外れる
                            // （`build_link_record`）ので、残ったリンクも Undo では消せない。
                            let mut recorded = self.failure_recorded_for_undo;
                            if let Some((link, identity)) = survivor {
                                recorded &= !overwritten.contains(&link);
                                identities.insert(link.clone(), identity);
                                created.push((item.path.clone(), link));
                            }
                            // 残ったリンクは、別の名前の置き換えたリンクとは別に履歴へ載る
                            // （`build_link_record` は置き換えた分だけを外す。#2380）。Redo の
                            // 失敗はそもそも Undo 履歴に載らないので、文言で「元に戻すで
                            // 消せる」と約束しない（#2365、セルフレビュー M1・PR#2378 P2）。
                            if !recorded
                                && let AppError::LinkReplaceKeptAside {
                                    link_left: Some(left),
                                    ..
                                } = &mut e
                            {
                                left.undoable = false;
                            }
                            Err(e)
                        }
                    }
                }
            };
            match outcome {
                Ok((link, identity)) => {
                    // 同じパスの先のリンク（同名の出所で置き換えたこのジョブ自身のリンク）の
                    // 控えを残さない。控えが取れなかったときに古い控えが残ると、Undo の照合が
                    // 今あるリンクを「入れ替わった」と判定して消さずに履歴から外す（#2380、
                    // PR#2400 P2）。
                    match identity {
                        Some(identity) => identities.insert(link.clone(), identity),
                        None => identities.remove(&link),
                    };
                    created.push((item.path.clone(), link));
                }
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
        }

        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: super::LinkUndoFacts {
                identities,
                settled: Vec::new(),
                overwritten,
            },
            items: created,
            clean: error.is_none() && !overwrote,
            overwrote,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        });

        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, Some(&self.dest_dir))
    }
}

pub struct RenameJob {
    pub target: PathBuf,
    pub new_name: String,
    /// 新しい名前が何か（Undo の戻し先は `RestoreName`。#2366）。
    pub intent: crate::domain::file_system::RenameIntent,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RenameJob {
    fn op_type(&self) -> usize {
        file_op::RENAME
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        // 1 件の `rename_batch` として走らせ、FS が実際の宛先を知っていれば受け取る（#2353）。
        // ローカルは衝突回避でシェルが `b (2).txt` を付けることがあり、計画上の名前で Undo すると
        // 衝突した他人のファイルを改名してしまう。既定実装は `rename` を呼ぶだけで挙動は同じ。
        let outcome = w.rename_batch(
            &[(self.target.clone(), self.new_name.clone())],
            self.intent,
            self.hwnd,
            None,
            None,
        );
        // FS が実宛先を知らなければ載せない（計画上のパスをここで作らない。UI 側が計画値を使う）。
        if outcome.renamed.contains(&0)
            && let Some(actual) = outcome.actual_paths.get(&0)
        {
            *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
                virtual_trash_fs: None,
                trash_gone: Vec::new(),
                removed_sources: Default::default(),
                ensured_dirs: Default::default(),
                virtual_trashed: Vec::new(),
                links: Default::default(),
                items: vec![(self.target.clone(), actual.clone())],
                clean: outcome.error.is_none(),
                overwrote: false,
                overwritten: Vec::new(),
                move_source_retained: false,
                changed_any: false,
                deleted_paths: Vec::new(),
                deleted_src_fs: Vec::new(),
                acl_snapshots: Vec::new(),
                descended_placements: std::collections::HashMap::new(),
                descendant_items: Default::default(),
                retained_sources: Default::default(),
                item_src_fs: Vec::new(),
            });
        }
        match outcome.error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // 改名前の表示名はジョブが持たないので、新しい名前を `name` に使う。
        let to = match self.target.parent() {
            Some(parent) => crate::domain::fs_boundary_path::join_child(parent, &self.new_name),
            None => PathBuf::from(&self.new_name),
        };
        Some(OperationSubjects::new(
            [SubjectItem::renamed(
                self.new_name.clone(),
                &self.target,
                &to,
            )],
            None,
        ))
    }
}

/// 一括リネームを 1 ジョブとして実行する（#934, 親 #43）。事前に算出した [`RenamePlan`] の
/// 実行対象（`Ok`）項目を [`batch_rename::apply_plan`] でまとめて改名し、部分失敗でも改名できた
/// 分を残す（#544。自動ロールバックしない）。失敗で止まるか残りを続けるかは FS による——ローカルは
/// 1 回のシェル操作で、利用者がスキップすれば残りを続ける（#2346）。
///
/// Undo スタックへの「1 バッチ = 1 操作」記録は呼び出し口（ダイアログ #935）が
/// [`batch_rename::apply_plan`] の逆操作リストを流用して担うため、本ジョブは実行のみに
/// 徹する（成否のみを完了通知へ載せる）。
pub struct BatchRenameJob {
    pub plan: crate::application::batch_rename::RenamePlan,
    /// 新しい名前が何か（Undo の戻し先は `RestoreName`。#2366）。
    pub intent: crate::domain::file_system::RenameIntent,
    pub fs: Arc<dyn FileSystem>,
    /// 昇格確認（シェルの「管理者の権限が必要です」）の親窓（#2346）。
    pub hwnd: Option<isize>,
}

impl FileJob for BatchRenameJob {
    fn op_type(&self) -> usize {
        file_op::BATCH_RENAME
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 進捗を通知しないと進捗ダイアログが生成されず、そこにあるキャンセルボタンも出ない
        // （＝大量件数の一括リネームを中断できない）ため、必ず ctx.progress を渡す。
        let outcome = crate::application::batch_rename::apply_plan(
            &self.fs,
            &self.plan,
            self.intent,
            self.hwnd,
            Some(ctx.cancellation_token),
            Some(ctx.progress),
        );
        // 実際に改名できた `(旧パス, 新パス)` を Undo 基盤へ運ぶ（#935）。**成否に関わらず**
        // 書き出すのが要点で、途中キャンセル・部分失敗のときに成功分を 1 バッチとして
        // 取り消せるようにする。これを載せないと、半分改名された状態が履歴に残らず、次の
        // Undo が「その 1 つ前の操作」を取り消してしまう（厳密逆順の破れ）。
        //
        // これは `run_job` が `execute` の戻り値に関わらず `ctx.transfer_undo` を `take()` して
        // 完了通知へ載せる契約に乗っている（copy/move が `?` より前に `undo.finish()` を通すのと
        // 同じ理由）。ここを「成功時のみ運ぶ」に変えると、本ジョブのキャンセル対応も同時に壊れる。
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: outcome
                .undo
                .entries
                .iter()
                .map(|e| (e.old_path.clone(), e.new_path.clone()))
                .collect(),
            clean: outcome.error.is_none(),
            // rename は上書きせず（衝突はプランで除外済み）、move の出所残存とも無縁。
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        });
        match outcome.error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .plan
            .applicable()
            .map(|e| SubjectItem::renamed(e.old_name.clone(), &e.old_path, &e.new_path));
        Some(OperationSubjects::new(items, None))
    }
}

/// 一括変更ジョブ（属性・タイムスタンプ）の結末を 1 つのエラーへ畳む（#2668 / #2672）。
///
/// `failures` は `(表示名, エラー)`。`untried` は接続を失って試さなかった項目の表示名で、
/// 変更できなかった項目として名前の末尾に足す（原因の同一性 `mixed` には入れない）。
/// `wrap` は `(names, cause, mixed)` から集計エラーを作る。
pub(super) fn bulk_change_result(
    single: bool,
    mut failures: Vec<(String, AppError)>,
    untried: Vec<String>,
    cancelled: bool,
    wrap: fn(String, Arc<AppError>, bool) -> AppError,
) -> Result<(), AppError> {
    // 失敗を優先する。キャンセルで未処理の項目は利用者自身の操作の結果なので通知しない。
    // 対象が 1 件なら、どの項目かは利用者に分かっているので包まず元のエラー（と元の重大度）を
    // 返す。名前一覧が要るのは複数対象のときだけ。
    if single && let Some((_, e)) = failures.pop() {
        return Err(e);
    }
    if !failures.is_empty() {
        // 原因の同一性は差し込み後の内容で比べる。`message_key` だけだと、OS のコードが違う
        // `Io` どうし（消えた／使用中）が同じ原因として 1 つの文に畳まれる。
        let first = failures[0].1.as_detail();
        let mixed = failures.iter().any(|(_, e)| e.as_detail() != first);
        let names = crate::domain::error::summarize_names(
            failures
                .iter()
                .map(|(n, _)| n.clone())
                .chain(untried.iter().cloned()),
        );
        let cause = failures.remove(0).1;
        return Err(wrap(names, Arc::new(cause), mixed));
    }
    if cancelled {
        return Err(AppError::OperationCancelled);
    }
    Ok(())
}

/// パスの末尾要素を表示名にする（なければパス全体）。クラウドのフラット ID パスでは末尾が
/// ID になるので、表示名を運べる経路はそちらを使う。
fn path_display_name(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// 複数対象の属性を一括変更するジョブ（#939）。
///
/// 各 `(パス, 属性値, mask)` は「そのパスの属性のうち `mask` のビットだけを属性値の値にする」。
/// `mask` の外のビットは適用時点の実際の属性を保つ——一覧や Undo 記録の値が古くても、操作が
/// 触らなかった圧縮・暗号化を巻き込まないため（#1464）。Undo/Redo も、その操作が変えたビット
/// だけを mask にして同じジョブを呼ぶ。
///
/// 失敗した項目は飛ばして続行し、集計して返す（#2668）。Undo は適用できた分だけ。
pub struct ChangeAttributesJob {
    pub entries: Vec<(PathBuf, u32, u32)>,
    pub fs: Arc<dyn FileSystem>,
}

impl FileJob for ChangeAttributesJob {
    fn op_type(&self) -> usize {
        file_op::CHANGE_ATTRIBUTES
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let total = self.entries.len();
        let mut applied: Vec<PathBuf> = Vec::new();
        let mut failures: Vec<(String, AppError)> = Vec::new();
        let mut cancelled = false;
        for (i, (path, attributes, mask)) in self.entries.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            report_item_progress(ctx, total, i, path);
            match w.set_attributes_masked(path, *attributes, *mask) {
                Ok(()) => applied.push(path.clone()),
                Err(e) => failures.push((path_display_name(path), e)),
            }
        }
        write_applied_subset(ctx, applied, failures.is_empty() && !cancelled);
        bulk_change_result(
            self.entries.len() == 1,
            failures,
            Vec::new(),
            cancelled,
            |names, cause, mixed| AppError::AttributesNotChanged {
                names,
                cause,
                mixed,
            },
        )
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .entries
            .iter()
            .map(|(path, _, _)| SubjectItem::named_by_path(path));
        Some(OperationSubjects::new(items, None))
    }
}

/// 選択項目の `Zone.Identifier`（Mark of the Web）を一括削除するジョブ（#1373）。
pub struct UnblockJob {
    /// 投入側が選択から採った起点。ファイルはそれ自身、フォルダーは配下を再帰。
    pub roots: Vec<PathBuf>,
    pub fs: Arc<dyn FileSystem>,
    /// 実際に消したストリーム数（`remove_zone_identifier` が `Ok(true)` を返した件数）。
    pub removed: Arc<std::sync::atomic::AtomicUsize>,
}

impl UnblockJob {
    /// `dir` 配下を深さ優先で走査し、対象パスを `targets` へ積む（`ApplyViewPropsJob::walk`
    /// と同じ形）。フォルダー自身も対象に入れるが、reparse point のフォルダーには降りない
    /// （junction cycle 回避）。
    ///
    /// **列挙の失敗（アクセス拒否等）は起点でも配下でも `error` に控えて走査を続ける**。
    /// `ApplyViewPropsJob::walk` のように配下の失敗を黙って飛ばすと、その枝の子孫は 1 件も
    /// `targets` に入らないままジョブが成功し、完了側が「解除しました」の成功トーストを出す
    /// ——利用者はその枝の `Zone.Identifier` が残ったことを知れない（PR#2180 レビュー P1）。
    /// 戻り値が `Err` になるのはキャンセルだけ。
    fn walk(
        &self,
        dir: &std::path::Path,
        ctx: &JobContext,
        targets: &mut Vec<PathBuf>,
        error: &mut Option<AppError>,
    ) -> Result<(), AppError> {
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = crate::domain::file_system::VecSink::default();
        match self
            .fs
            .list_directory(dir, &mut sink, Some(ctx.cancellation_token))
        {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // 読めなかった枝は控えて続行する（結果は失敗になる）。
            Err(e) => {
                *error = Some(e);
                return Ok(());
            }
        }
        for item in sink.items {
            if item.file_type == crate::domain::file_system::FileType::ParentDir {
                continue;
            }
            targets.push(item.path.clone());
            // 総数は走査完了まで未知のため、単一ダイアログ（件数バー無し）で見つけた件数を
            // 出す（`ApplyViewPropsJob::walk` と同じ形。total_items=1・processed_items>0 で
            // reveal）。
            (ctx.progress)(ProgressInfo {
                total_items: 1,
                processed_items: targets.len(),
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: crate::fl!("unblock-progress-collecting", count = targets.len()),
                byte_scope: ByteProgressScope::Item,
            });
            // reparse point（directory junction / symlink / volume mount point）は再帰しない。
            if item.is_dir() && !item.is_reparse_point() {
                self.walk(&item.path, ctx, targets, error)?;
            }
        }
        Ok(())
    }
}

impl FileJob for UnblockJob {
    fn op_type(&self) -> usize {
        file_op::UNBLOCK_ITEMS
    }

    /// 削除は Undo 対象外（`Zone.Identifier` を再作成する意味の無い操作）なので、属性/
    /// タイムスタンプ変更ジョブと違い `write_applied_subset` は呼ばない——ロールバックでき
    /// ない操作の「どこまで進んだか」を Undo 履歴に混ぜない。エラーが出ても中断せず、
    /// 集めた対象を最後まで処理する（1 件の失敗で他の対象の解除まで止める理由が無い）。
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        if !w.supports_zone_identifier_removal() {
            return Err(AppError::Unsupported);
        }

        // 1. 収集: ファイルはそれ自身、フォルダーは配下を再帰（フォルダー自身も対象）。
        //
        // 列挙失敗（アクセス拒否等）は起点でも配下でも**ここでジョブを止めず、黙りもしない**。
        // 起点は複数あり、1 つが読めないからといって他の起点や、そのフォルダー自身のストリームまで
        // 解除しない理由が無い（`ApplyViewPropsJob::walk` が起点の失敗で止まるのは起点が
        // 1 つだから）。失敗は `error` に控えて削除フェーズへ進み、結果として返す（成功トーストを
        // 出さない）。キャンセルだけは即座に抜ける。
        let mut targets: Vec<PathBuf> = Vec::new();
        let mut error = None;
        for root in &self.roots {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                return Err(AppError::OperationCancelled);
            }
            match self.fs.get_item(root) {
                Ok(item) if item.is_dir() => {
                    targets.push(root.clone());
                    if !item.is_reparse_point() {
                        self.walk(root, ctx, &mut targets, &mut error)?;
                    }
                }
                // `get_item` が `Err` のとき／ファイルのときは、そのパスだけを対象にする。
                // 消えていれば削除側が `Ok(false)` を返すだけ。
                _ => targets.push(root.clone()),
            }
        }

        // 2. 削除: 中断せず最後まで続け、最後に見たエラー（収集フェーズのものも含む）を返す。
        let total = targets.len();
        for (i, path) in targets.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                error = Some(AppError::OperationCancelled);
                break;
            }
            report_item_progress(ctx, total, i, path);
            match w.remove_zone_identifier(path) {
                Ok(true) => {
                    self.removed
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Ok(false) => {}
                Err(e) => error = Some(e),
            }
        }
        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.roots.iter().map(|p| SubjectItem::named_by_path(p));
        Some(OperationSubjects::new(items, None))
    }
}

/// 削除ジョブ（#563 / #862 / #1757 / #1764）。
///
/// # なぜ項目ごとに FS を持つのか
///
/// 横断集約一覧（`tag://{id}`, #1318）の 1 回の選択は、ローカルとクラウドに**またがりうる**。
/// [`TransferSource`] を受けて [`group_by_src_fs`] で束ね直し、FS ごとに一括削除を呼ぶ
/// ——copy/move が #1644 で取った形と同じ。単一 FS の呼び出し元は
/// [`TransferSource::all_from`] で作るので、従来経路のコストも呼び出し回数も変わらない。
pub struct DeleteJob {
    /// 削除対象。項目ごとに `(パス, 表示名, 出所 FS)` を持つ。表示名は進捗ダイアログ用（#467）。
    /// `rel_dir` は削除では意味を持たない（宛先が無い）ので見ない。
    pub items: Vec<TransferSource>,
    pub hwnd: Option<isize>,
    /// ごみ箱を経由しない恒久削除か（#862）。true なら復元手段が残らないため、完了通知に
    /// 復元の材料（ごみ箱内パス）は載らない——載るのは「実体が消えた」という印だけで、
    /// それを頼りに履歴へ `Opaque` が積まれる（#1757 / #1758）。
    pub permanent: bool,
    /// 仮想ごみ箱の方針（#1434）。`Some` のとき、通常削除のうち FS が
    /// [`supports_virtual_trash`](crate::domain::file_system::WritableFileSystem::supports_virtual_trash)
    /// を宣言した項目は、シェルのごみ箱でも恒久削除でもなくローカルの退避フォルダーへ移す。
    /// **恒久削除（`permanent`）には効かない**——利用者が「戻せなくてよい」と選んだ操作。
    pub virtual_trash: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
}

impl DeleteJob {
    /// グループの項目を「仮想ごみ箱へ退避する分」と「従来どおり消す分」へ分ける（#1434）。
    /// 退避フォルダーの配下は退避しない（ポータブル運用で退避先がリムーバブルにあるとき、
    /// 退避フォルダーの中身を消すと自分自身へ入れ子に退避してしまう）。
    fn split_virtual(
        &self,
        writable: &dyn crate::domain::file_system::WritableFileSystem,
        paths: Vec<PathBuf>,
        names: Vec<String>,
    ) -> (Vec<PathBuf>, Vec<String>, Vec<PathBuf>, Vec<String>) {
        let Some(policy) = self.virtual_trash.as_ref().filter(|_| !self.permanent) else {
            return (Vec::new(), Vec::new(), paths, names);
        };
        let (mut vp, mut vn, mut rp, mut rn) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (path, name) in paths.into_iter().zip(names) {
            // 退避フォルダーの配下も祖先も退避しない。祖先を退避すると、退避フォルダーごと
            // 自分自身の配下へ運ぼうとする（ポータブル運用で exe のフォルダーを消したとき）。
            if writable.supports_virtual_trash(&path)
                && !crate::domain::virtual_trash::is_under_root(&path, &policy.root)
                && !crate::domain::virtual_trash::is_under_root(&policy.root, &path)
            {
                vp.push(path);
                vn.push(name);
            } else {
                rp.push(path);
                rn.push(name);
            }
        }
        (vp, vn, rp, rn)
    }
}

impl FileJob for DeleteJob {
    fn op_type(&self) -> usize {
        file_op::DELETE_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 削除は FS ごとに束ね直して呼ぶが、**成否も実績もグループ単位では閉じない**。
        // 途中で失敗しても、そこまでに消えたものは消えている——`?` で先に抜けると実績が
        // 履歴へ載らず、直後の `Z` が一つ前の無関係な操作を取り消す（#1720 / #1758）。
        // 可変借用を閉じたクロージャでループを回し、結果を捕捉してから書く。
        //
        // FS 境界の `delete_items` は「`Ok` なら全件」の契約で、**グループ内の部分失敗を
        // 表せない**。実績同梱の `delete_items_partial` を呼ぶのはそのため（#1764）。
        //
        // `trashed` と `changed_any` は役割が違う（#1757）:
        //
        // - `trashed` … **復元の材料**。ごみ箱内パスを捕捉できるローカル FS だけが返す。
        // - `deleted` … **消えたものの同一性**。材料を持たない削除でも埋まり、履歴の絞り込みと
        //   タグ追従がこれを読む。
        // - `changed_any` … **実変更の印**。同一性を名指しできない実変更でも立つ。「消えたか」を
        //   捕捉件数で測ると、成功したクラウド削除が「何も起きなかった」に化ける。
        let mut trashed: Vec<(PathBuf, PathBuf)> = Vec::new();
        // 仮想ごみ箱（#1434）へ退避した `(元パス, 退避先)`。`trashed` と枠を分けるのは、戻し方が
        // 違うから（あちらはシェルの `undelete`、こちらは退避先からの戻し転送）。
        let mut virtual_trashed: Vec<(PathBuf, PathBuf)> = Vec::new();
        let virtual_trash_fs = self
            .virtual_trash
            .as_ref()
            .filter(|_| !self.permanent)
            .map(|p| super::SourceFs(p.local_fs.clone()));
        let mut deleted_paths: Vec<PathBuf> = Vec::new();
        // `deleted_paths` と同順・同数の出所 FS（#2073）。
        let mut deleted_src_fs: Vec<super::SourceFs> = Vec::new();
        let mut changed_any = false;
        let groups = group_by_src_fs(&self.items);
        // 出所 FS が複数なら、逆操作（`restore_items`）を 1 つの FS へは投げられない。
        // 判定は投入側（`PendingDelete::from_sources`）にもあるが、二重に倒しておく
        // （`TransferUndoAccumulator::note_src_fs_count` と同じ扱い）。**捕捉件数は見ない**
        // ——実績分だけを記録する形になったので、取りこぼしはここではなく
        // `build_delete_record` の突き合わせが吸収する（#1764）。
        let clean = groups.len() == 1;
        let result = (|| -> Result<(), AppError> {
            for group in groups {
                let fs = group.fs.clone();
                // 削除に宛先は無いので宛先名も無い（#1479）。
                let (paths, names, _) = group.split();
                let Some(writable) = fs.as_writable() else {
                    return Err(unsupported_write_err());
                };
                let (vpaths, vnames, paths, names) = self.split_virtual(writable, paths, names);
                if let Some(policy) = self.virtual_trash.as_ref()
                    && !vpaths.is_empty()
                {
                    let (outcome, vresult) = super::virtual_trash_jobs::trash_into_virtual(
                        ctx, policy, &fs, &vpaths, &vnames, self.hwnd,
                    );
                    // 部分削除のフォルダー（配下の一部が消えた）も実変更。記録には載らないが、
                    // 履歴を飛び越えさせない（#1757 の柱）。
                    changed_any |= !outcome.trashed.is_empty() || outcome.partial;
                    for (src, _) in &outcome.trashed {
                        deleted_paths.push(src.clone());
                        deleted_src_fs.push(super::SourceFs(fs.clone()));
                    }
                    virtual_trashed.extend(outcome.trashed);
                    vresult?;
                }
                if paths.is_empty() {
                    continue;
                }
                let (outcome, group_result) = if self.permanent {
                    // 恒久削除（#862）。ごみ箱内パスは生まれないため復元の材料は無く、
                    // 呼び出し側（UI）も Undo 文脈を登録しない。**失っても「失った」ことは
                    // 記録する**（#1757 / #541 の柱）。
                    writable.delete_items_permanently_partial(
                        &paths,
                        Some(&names),
                        self.hwnd,
                        Some(ctx.progress),
                        Some(ctx.cancellation_token),
                    )
                } else {
                    writable.delete_items_partial(
                        &paths,
                        Some(&names),
                        self.hwnd,
                        Some(ctx.progress),
                        Some(ctx.cancellation_token),
                    )
                };
                changed_any |= outcome.deleted_any;
                deleted_src_fs.extend(std::iter::repeat_n(
                    super::SourceFs(fs.clone()),
                    outcome.deleted.len(),
                ));
                deleted_paths.extend(outcome.deleted);
                trashed.extend(outcome.trashed.into_iter().map(|t| (t.src, t.trash)));
                group_result?;
            }
            Ok(())
        })();
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            links: Default::default(),
            item_src_fs: Vec::new(),
            items: trashed,
            clean,
            // delete は上書き・move 出所残存いずれも無い（#544）。
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any,
            deleted_paths,
            deleted_src_fs,
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            virtual_trash_fs: virtual_trash_fs.filter(|_| !virtual_trashed.is_empty()),
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed,
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, None)
    }
}

/// リンク作成の Undo（作ったリンクをごみ箱へ送る。#2369）。
///
/// op_type は削除と同じ `DELETE_ITEMS`。実体が「ごみ箱へ送って消える」という点で削除そのもので、
/// 完了通知の扱い（履歴の絞り込み・タグ追従が `deleted_paths` を読む）を既存の削除に乗せるため。
///
/// 消す前に、控え（[`LinkIdentity`]）がある項目は今の項目と照合する（ジョブ側で行うので UI を
/// 塞がない）。同じ項目なら送る。別の項目に入れ替わっていた・確かに無いものは消さずに片付いた
/// 扱い（`links.settled`）。照会が失敗したものは消さず、`settled` にも入れない（接続が戻って
/// から再度 Undo で消せる）。控えが無い項目は照合せずに送る（従来どおり）が、確かに無ければ
/// 片付いた扱いにする。
///
/// 削除そのものが失敗したら、その失敗を返す（入れ替わり・保留の通知より優先する）。保留した
/// 項目は記録に残るので次の Undo で再び照合され、入れ替わっていた項目は片付いた扱いで redo 側へ
/// 移る——どちらも状態は失わず、失うのは今回の文言だけ。
pub struct UndoLinksJob {
    pub items: Vec<(PathBuf, Option<LinkIdentity>)>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for UndoLinksJob {
    fn op_type(&self) -> usize {
        file_op::DELETE_ITEMS
    }

    /// 実績は成否に関わらず書く（`DeleteJob` と同じ。途中で失敗しても消えた分は消えている）。
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut to_delete: Vec<PathBuf> = Vec::new();
        let mut absent: Vec<PathBuf> = Vec::new();
        let mut replaced: Vec<PathBuf> = Vec::new();
        let mut held: Vec<PathBuf> = Vec::new();
        let mut cancelled = false;
        for (i, (link, identity)) in self.items.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                // 残りは確かめていないので消さず、片付いた扱いにもしない。
                held.extend(self.items[i..].iter().map(|(p, _)| p.clone()));
                cancelled = true;
                break;
            }
            // 控えの無い項目も照会する。不在の判定に同一性は要らず、確かに無いものを削除へ
            // 渡すと失敗で終わって片付かない——投入前の存在確認を外した（`target_paths`）ので、
            // ここで拾わないと記録が undo の先頭で失敗し続け、古い操作へ届かなくなる（#561）。
            match (identity, self.fs.get_item(link)) {
                (_, Err(e)) if matches!(e.root_cause(), AppError::PathNotFound(_)) => {
                    absent.push(link.clone());
                }
                // 控えが無ければ照合できないので従来どおり送る（照会の失敗も削除に判定を任せる）。
                (None, _) => to_delete.push(link.clone()),
                (Some(identity), Ok(now)) if identity.matches(&now) => {
                    to_delete.push(link.clone());
                }
                (Some(_), Ok(_)) => replaced.push(link.clone()),
                (Some(_), Err(e)) => {
                    log::warn!(
                        "リンクの Undo: 照会に失敗したので消さずに残す: {}: {e}",
                        link.display()
                    );
                    held.push(link.clone());
                }
            }
        }

        let mut trashed: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut deleted_paths: Vec<PathBuf> = Vec::new();
        let mut deleted_src_fs: Vec<super::SourceFs> = Vec::new();
        let mut changed_any = false;
        let mut delete_result: Result<(), AppError> = Ok(());
        if !to_delete.is_empty() {
            if let Some(writable) = self.fs.as_writable() {
                let names: Vec<String> = to_delete.iter().map(|p| item_file_name(p)).collect();
                let (outcome, result) = writable.delete_items_partial(
                    &to_delete,
                    Some(&names),
                    self.hwnd,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                );
                changed_any = outcome.deleted_any;
                deleted_src_fs.extend(std::iter::repeat_n(
                    super::SourceFs(self.fs.clone()),
                    outcome.deleted.len(),
                ));
                deleted_paths = outcome.deleted;
                trashed.extend(outcome.trashed.into_iter().map(|t| (t.src, t.trash)));
                delete_result = result;
            } else {
                delete_result = Err(unsupported_write_err());
            }
        }

        let mut settled = deleted_paths.clone();
        settled.extend(absent);
        settled.extend(replaced.iter().cloned());
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: super::LinkUndoFacts {
                identities: std::collections::HashMap::new(),
                settled,
                overwritten: Vec::new(),
            },
            item_src_fs: Vec::new(),
            items: trashed,
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any,
            deleted_paths,
            deleted_src_fs,
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
        });

        delete_result?;
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        if replaced.is_empty() && held.is_empty() {
            return Ok(());
        }
        let names = |paths: &[PathBuf]| {
            crate::domain::error::summarize_names(paths.iter().map(|p| item_file_name(p)))
        };
        Err(AppError::LinkUndoIncomplete {
            replaced: names(&replaced),
            held: names(&held),
        })
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .items
            .iter()
            .map(|(link, _)| SubjectItem::named_by_path(link));
        Some(OperationSubjects::new(items, None))
    }
}

/// パスの末尾の名前（表示・進捗用）。取れなければパス全体。
fn item_file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// ごみ箱に送られた項目を元のパスへ復元するジョブ（Delete の Undo 逆操作。#541）。
///
/// 復元はシェルを持つ FS（ローカル）なら `ShellActionFileSystem::restore_items`
/// （IContextMenu 経由）、無ければサーバー側ごみ箱を ID のまま戻せる FS
/// （`supports_trash_restore`。Google Drive, #2712）の `restore_trashed` で行う。
/// どちらの能力も無い FS では未対応エラーを返す。
pub struct RestoreItemsJob {
    /// 復元の鍵（`restore_trashed` では [`TrashedItem::trash`]、シェル経路ではごみ箱内パス）。
    pub paths: Vec<PathBuf>,
    /// `paths` と同順の削除前の元パス（`restore_trashed` の [`TrashedItem::src`]）。長さが
    /// 合わない記録では `src` に鍵をそのまま入れる（`trash == src` 相当）。シェル経路は使わない。
    pub origins: Vec<PathBuf>,
    /// `paths` と同順の表示名（`restore_trashed` の進捗用。#467）。長さが合わない記録では `None`。
    pub names: Option<Vec<String>>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RestoreItemsJob {
    fn op_type(&self) -> usize {
        file_op::RESTORE_ITEMS
    }

    /// シェル経路の実績は捨ててよい。この経路は削除の Undo 専用で、履歴は投入時の pending 文脈が
    /// 決める（`apply_completion` が消費するので `Opaque` へは落ちない。#1784）。
    ///
    /// `restore_trashed` 経路（#2712）は項目別の実績を `transfer_undo` へ載せる——戻せた分を
    /// Redo へ移し、ごみ箱にも無い分を記録から外すため（`split_trash_restore_undo`）。
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        if let Some(s) = self.fs.as_shell_actionable() {
            return s.restore_items(&self.paths, self.hwnd).1;
        }
        match self.fs.as_writable() {
            Some(w) if w.supports_trash_restore() => {
                // **削除の逆順に戻す**（#2713）。親と子を同じ削除に入れると子が先に消えるので、
                // 同じ順で戻すと親がまだごみ箱に居て子の復元が 404 になり（OneDrive 個人用）、
                // 「もう戻せない」として記録から落ちる。実績は鍵で照合するので順は結果に影響しない。
                //
                // `origins` の長さが合わないとき（`subset` が揃えるので通常は来ない）は `src` に鍵を
                // 入れる。これで戻せるのは鍵が元パスそのものの FS（Google Drive / Box）だけで、
                // 他は事前確認か復元で失敗して記録に残る。
                let items: Vec<TrashedItem> = self
                    .paths
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(i, trash)| TrashedItem {
                        src: if self.origins.len() == self.paths.len() {
                            self.origins[i].clone()
                        } else {
                            trash.clone()
                        },
                        trash: trash.clone(),
                    })
                    .collect();
                let names: Option<Vec<String>> = self
                    .names
                    .as_ref()
                    .map(|n| n.iter().rev().cloned().collect());
                let (outcome, result) = w.restore_trashed(
                    &items,
                    names.as_deref(),
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                );
                *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
                    // 履歴の照合（`split_trash_restore_undo`）は鍵で行うので `(鍵, 鍵)`。
                    items: outcome
                        .restored
                        .iter()
                        .map(|p| (p.clone(), p.clone()))
                        .collect(),
                    clean: true,
                    changed_any: !outcome.restored.is_empty(),
                    trash_gone: outcome.gone,
                    ..Default::default()
                });
                result
            }
            _ => Err(unsupported_write_err()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // 表示名はクラウドのフラット id ではパスから導けないので、運ばれていればそれを使う。
        let names = self.names.as_ref().filter(|n| n.len() == self.paths.len());
        let items = self.paths.iter().enumerate().map(|(i, path)| match names {
            Some(names) => SubjectItem::of(names[i].clone(), path),
            None => SubjectItem::named_by_path(path),
        });
        Some(OperationSubjects::new(items, None))
    }
}

/// ごみ箱の全項目を元のパスへ復元するジョブ（#1326）。
///
/// [`RestoreItemsJob`] と分けているのは対象の決め方が違うため——あちらは削除時に捕捉した
/// パスの集合、こちらは**実行時点のごみ箱の中身**が対象になる。UI 側で列挙してからパスを
/// 渡す形にすると、その列挙（実測 3300 件超）が UI スレッドで走る（#1571）。
pub struct RestoreAllItemsJob {
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RestoreAllItemsJob {
    fn op_type(&self) -> usize {
        file_op::RESTORE_ITEMS
    }

    /// **実績を完了通知へ載せる**（#1784）。この経路は [`RestoreItemsJob`] と違い pending 文脈を
    /// 持たないので、履歴に積むかどうかは完了通知の側が決める。そこで `success` を実変更の
    /// 代理にできない——このコマンドは**空のごみ箱でも実行できる**（`needs_recycle_bin`）し、
    /// `undelete` は衝突ダイアログをキャンセルされても `Ok` を返す。判定は
    /// `UndoController::has_mutation_evidence` が `changed_any` だけを見る形になっている。
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(shell) = self.fs.as_shell_actionable() else {
            return Err(unsupported_write_err());
        };
        let (outcome, result) = shell.restore_all_items(self.hwnd);
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            // 逆操作を持たない（`Opaque`）ので材料は要らない。運ぶのは実変更の印だけ。
            items: Vec::new(),
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: outcome.restored_any,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        // 対象は実行時のごみ箱の中身で、投入時には分からない。
        Some(crate::application::operation_log::OperationSubjects::default())
    }
}

pub struct CopyJob {
    /// コピー対象。項目ごとに `(パス, 表示名, 出所 FS)` を持ち、複数 FS 跨ぎの選択にも対応する。
    pub items: Vec<TransferSource>,
    pub dest: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// 転送後にコピー先のアクセス権へ加える調整（#1583）。設定から解いた値で、既定は
    /// [`AclAction::SystemDefault`](crate::domain::acl::AclAction::SystemDefault)＝何もしない。
    pub acl: crate::domain::acl::AclAction,
    /// 作られたフォルダーの更新日時を出所へ揃えるか（#1486）。設定から解いた値で、既定は
    /// `false`（現行挙動＝転送時刻になる）。
    pub preserve_dir_timestamps: bool,
    /// 無人モードの既定動作（#1448）。設定から解いた値で、`None` は現行挙動＝衝突のたびに確認。
    pub unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
    /// 更新日時を「同時刻」とみなす許容差（#1485）。上書き確認ダイアログの「新しい」印に効く。
    /// 無人モードの「新しい方を残す」は**これを見ない**（`domain::job_ui::keep_newer` 参照）。
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// コピー後に出所と宛先を読み直して照合するか（#1387）。
    pub verify: bool,
}

impl FileJob for CopyJob {
    fn op_type(&self) -> usize {
        file_op::COPY_ITEMS
    }

    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            self.items
                .iter()
                .map(|item| (item.fs.as_ref(), item.path.as_path())),
            self.dest_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 運ばれなかった項目の一覧（#1904）。**成否に関わらず ctx へ書き出す**——
        // 失敗した転送でこそ「どれが残ったか」が要る。**展開より前に用意する**のは、
        // 降下（#1984）が降りなかった reparse point と列挙に失敗したフォルダーをここへ
        // 載せるため——載せないと、配下を集めるはずの機能が黙って一部を取りこぼす。
        let mut unfinished = super::UnfinishedRows::new();

        // マークしたフォルダーの配下を 1 ファイル 1 項目へ展開する（#1984）。**グループ分けの
        // 前**に置くのが要点で、理由は `flatten_descend` モジュールのドキュメントにある。
        // 降下の指示が無ければ項目列はそのまま返る＝従来の転送のコストは変わらない。
        let expansion = super::flatten_descend::expand_descended(
            &self.items,
            ctx.progress,
            ctx.cancellation_token,
            &mut unfinished,
            &crate::infrastructure::item_metadata::MetadataResolver,
        )?;
        // copy では出所が残るのが正しいので、開いた出所フォルダー（#2029）は使わず捨てる
        // ——後始末（`remove_emptied_sources`）を呼ぶのは `MoveJob` だけ。
        let super::flatten_descend::DescendExpansion {
            items,
            placements,
            opened: _,
            ensure_dirs,
        } = expansion;

        // 包含マスク付きの転送が 1 件も運ばずに終わるか（#2577）。取りこぼしが無いのに空なら、
        // 承認した転送が何もしなかったことを UI がトーストで知らせる（`TransferReport::nothing_matched`）。
        let nothing_matched = self.items.iter().any(|s| s.include_mask().is_some())
            && items.is_empty()
            && unfinished.is_empty();

        // ジョブ全体で 1 つの ConflictResolver を共有し、「すべて上書き/スキップ」を全グループへ及ぼす。
        // 無人モード（#1448）ならリゾルバが方針で即答し、delegate へは一度も尋ねない。
        //
        // **件数は展開後**（#1984）。フォルダー 1 件を投入した集中複写でも、実際に運ぶのが
        // 50 ファイルなら「すべてに適用」を出さねばならない——投入時の件数で見ると、
        // 利用者は 50 回同じ確認に答えることになる。
        let mut conflict = ConflictResolver::for_policy(
            ctx.ui,
            items.len() > 1,
            self.unattended,
            self.timestamp_tolerance,
        );

        // Undo 基盤（#560）向けに「実際に作られた宛先」を集約する。複数 src_fs グループに
        // またがる場合は同一 FS で完結していないため非可逆扱いにする。
        let mut undo = TransferUndoAccumulator::new();
        undo.note_descended(placements);
        let groups = group_transfer_items(&items);
        undo.note_src_fs_count(distinct_src_fs_count(&groups));
        // 階層再現（#1645）で作った中間フォルダーの作成先キャッシュ。ジョブ全体で共有し、
        // 共通プレフィックスを 1 回だけ作る。
        let mut dir_cache = std::collections::HashMap::new();
        // コピー後の検証（#1387）の対象。グループごとに、実際に書かれたファイルの対を集める。
        // クロージャの外で持つので、転送が途中で失敗しても運べたぶんは残る。
        let mut verify_targets: Vec<crate::application::copy_verify::VerifyTargets> = Vec::new();

        // 途中失敗しても完了済みの宛先を Undo 基盤へ運べるよう、結果に関わらず最後に
        // `undo.finish()` を通す（#544）。`?` で早期 return すると finish を飛ばして部分成果を
        // 失うため、可変借用を閉じたクロージャでループを実行し、結果を捕捉してから finish する。
        // 転送ループが**着手した**グループ数（`ensure_dest_subdir` を通った時点で数える）。失敗で
        // 止まったとき、これ以降のグループは一度も試されていない（#2638）。
        let reached = std::cell::Cell::new(0usize);
        let result = (|| -> Result<(), AppError> {
            // 除外の展開（#1406）で中身が全部除外されたフォルダーは運ぶ項目を持たないので、
            // グループより先に宛先へ器だけ作る（作成先はグループと同じキャッシュで共有する）。
            for rel_dir in &ensure_dirs {
                ensure_dest_subdir(self.dest_fs.as_ref(), &self.dest, rel_dir, &mut dir_cache)?;
            }
            for (gi, group) in groups.iter().enumerate() {
                let src_fs = group.fs.clone();
                let rel_dir = group.rel_dir.clone();
                // このグループの実宛先。相対階層が空なら `self.dest` そのもの（従来経路）。
                let dest = ensure_dest_subdir(
                    self.dest_fs.as_ref(),
                    &self.dest,
                    &rel_dir,
                    &mut dir_cache,
                )?;
                reached.set(gi + 1);
                let (paths, names, dest_names) = group.split();
                if use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref()) {
                    // フォルダーの更新日時は転送**前**に採る（#1486。理由は関数のドキュメント）。
                    let dir_times = capture_native_dir_times(
                        self.preserve_dir_timestamps,
                        src_fs.as_ref(),
                        self.dest_fs.as_ref(),
                        &paths,
                        ctx.cancellation_token,
                    );
                    // 同一インスタンスのネイティブ転送。ローカル FS は実宛先と上書き有無を捕捉して
                    // 返し（Undo 可能）、クラウド等は空 Vec を返す（捕捉非対応＝Undo 対象外）。
                    // `add_native` が件数不一致・上書き・降下（既存フォルダーへの結合, #2528）を非可逆と判定する。
                    //
                    // **失敗しても実績を先に取り込む**（#1720）。`?` で先に抜けると、実際に転送
                    // された項目が履歴へ載らず、直後の Undo が一つ前の無関係な操作を取り消す。
                    // 下のストリーミング経路（`(outcomes, res)`）と同じ形。
                    let (outcome, res) = src_fs
                        .as_writable()
                        .map(|w| {
                            w.copy_items_partial(
                                &paths,
                                Some(&names),
                                Some(&dest_names),
                                &dest,
                                self.hwnd,
                                &mut conflict,
                                Some(ctx.progress),
                                Some(ctx.cancellation_token),
                                self.verify,
                            )
                        })
                        .unwrap_or_else(|| {
                            (NativeCopyOutcome::default(), Err(unsupported_write_err()))
                        });
                    let NativeCopyOutcome {
                        dests,
                        reproduced_dir_times,
                        unfinished: not_transferred,
                        verify_pairs,
                        server_copied,
                    } = outcome;
                    unfinished.extend(&src_fs, not_transferred);
                    // コピー後の検証の対象（#1387）。着地を名指せない転送（サーバー内コピー）は
                    // 「未検証」として報せる。
                    // - `Some(list)`: FS が控えた**実際に送った項目だけ**。衝突でスキップした
                    //   項目まで積むと、運んでいないものが問題の行になる。転送が途中で失敗しても
                    //   送れた分は報せる（`res` の成否は問わない）。
                    // - `None`: 控えない FS。安全側に倒し、転送が成功したなら `paths` 全件を
                    //   「未検証」にする（スキップも含むが、黙って成功させるよりよい）。`Err` なら
                    //   積まない——転送前の失敗も `None` を返すので送った分と区別できない。
                    if self.verify {
                        match verify_pairs {
                            Some(pairs) => verify_targets.push(
                                crate::application::copy_verify::VerifyTargets::Pairs {
                                    src_fs: src_fs.clone(),
                                    pairs,
                                },
                            ),
                            None => {
                                let (srcs, names): (Vec<PathBuf>, Vec<String>) = match server_copied
                                {
                                    Some(list) => {
                                        // 表示名は `paths` と同じ並びの `names` から位置で引く。
                                        let names = list
                                            .iter()
                                            .filter_map(|c| {
                                                paths
                                                    .iter()
                                                    .position(|p| p == c)
                                                    .map(|i| names[i].clone())
                                            })
                                            .collect();
                                        (list, names)
                                    }
                                    None if res.is_ok() => (paths.clone(), names.clone()),
                                    None => (Vec::new(), Vec::new()),
                                };
                                if !srcs.is_empty() {
                                    verify_targets.push(
                                        crate::application::copy_verify::VerifyTargets::NotVerifiable {
                                            src_fs: src_fs.clone(),
                                            srcs,
                                            names,
                                        },
                                    );
                                }
                            }
                        }
                    }
                    // アクセス権の調整（#1583）は**転送し終えた実績に対して**行う。転送が
                    // 途中で失敗していても、運べたぶんの宛先はもう存在するので同じ扱い。
                    let (_snapshots, acl_res) =
                        adjust_transfer_acl(self.dest_fs.as_ref(), &dests, &self.acl);
                    // 権限と同じく**運び終えた実績に対して**。フォルダーの更新日時は子を書いた
                    // 時点で進むので、シェルが全部書き終えたここが最初に効く位置（#1486）。
                    restore_native_dir_times(self.dest_fs.as_ref(), &paths, &dir_times, &dests);
                    // 宛先 FS が階層を再現した経路（#1854）。上書きの後始末（一時名からの改名）も
                    // `copy_items_partial` の中で終わっているので、**改名が進めた日時をここが
                    // 上書きし直す**向きになる（Google Drive の改名は更新日時を動かす。#1845）。
                    restore_reproduced_dir_times(
                        self.preserve_dir_timestamps,
                        self.dest_fs.as_ref(),
                        &reproduced_dir_times,
                    );
                    undo.add_native(&src_fs, &paths, dests);
                    // 転送のエラーを優先して伝播する。「宛先に無い」のほうが先に直すべき話で、
                    // 権限の食い違いは運べた項目についてしか言えない。
                    res.and(acl_res)?;
                } else {
                    // 異なる FS 間、またはネイティブ転送非対応の同一 FS はストリーミングでコピー。
                    // 名前は cross_fs 側が FileItem から取得するため不要。
                    //
                    // 書庫から外へのコピーは利用者が明示的に始めた経路なので鍵を尋ねてよい
                    // （#2187）。ネイティブ転送腕（上の `use_native_transfer` 側）には渡さない
                    // ——あちらは `as_writable()` を要求する。書庫（ZIP）は #1477 で書けるようになったが
                    // `supports_native_transfer = false` なので、ネイティブ転送腕へは来ない。
                    let password_source = ctx.archive_password.map(|store| {
                        crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
                    });
                    let src_fs_for_undo = src_fs.clone();
                    let verify_cell = std::cell::RefCell::new(Vec::new());
                    let (outcomes, not_transferred, res) = cross_fs_copy_items(
                        paths,
                        Some(&names),
                        Some(&dest_names),
                        src_fs,
                        dest,
                        self.dest_fs.clone(),
                        ctx.progress,
                        Some(ctx.cancellation_token),
                        &mut conflict,
                        self.preserve_dir_timestamps,
                        password_source
                            .as_ref()
                            .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource),
                        self.verify.then_some(&verify_cell),
                    );
                    undo.add_streaming(&src_fs_for_undo, &outcomes);
                    unfinished.extend(&src_fs_for_undo, not_transferred);
                    // 失敗したグループでも、そこまでに書いた対は `res?` より前に積む。
                    if self.verify {
                        verify_targets.push(
                            crate::application::copy_verify::VerifyTargets::Pairs {
                                src_fs: src_fs_for_undo,
                                pairs: verify_cell.into_inner(),
                            },
                        );
                    }
                    res?;
                }
            }
            Ok(())
        })();

        // 後続のグループは一度も試されていない（#2638）。失敗で止まったなら未試行として一覧へ
        // 載せる。**キャンセルは載せない**（#2632 と同じ規約——利用者が止めたもの）。判定は
        // 検証より前の、転送ループの `result`。個々の `?` ではなく合流点で 1 回だけ。
        if let Err(e) = &result
            && !matches!(e, AppError::OperationCancelled)
        {
            untried_group_rows(&groups[reached.get()..], &mut unfinished);
        }

        undo.finish(&conflict, ctx);
        // コピー後の検証（#1387）。**転送の後**、運べたぶんに対して行う。転送が途中で失敗して
        // いても、書けたファイルは比べる（失敗はそれ自体が一覧と結果で報される）。キャンセル
        // されたなら検証もしない——利用者は止めたかった。
        //
        // 検証のキャンセルはジョブのキャンセルとして返す。Undo の記録は上の `finish` で既に
        // 済んでいるので、運んだものは取り消せるまま残る。
        let result = if self.verify && !matches!(result, Err(AppError::OperationCancelled)) {
            let password_source = ctx.archive_password.map(|store| {
                crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
            });
            let (issues, verify_res) = crate::application::copy_verify::verify_targets(
                verify_targets,
                self.dest_fs.as_ref(),
                password_source
                    .as_ref()
                    .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource),
                Some(ctx.cancellation_token),
                ctx.progress,
            );
            unfinished.append(issues);
            result.and(verify_res)
        } else {
            result
        };
        // 一覧は Undo の記録とは**別の枠**へ書く（#1904）。`undo.finish` は上書きが 1 件でも
        // あれば記録を落とすが、一覧はそういう転送でこそ出す必要がある。
        //
        // `sources` は**展開後**の項目列（#1984）。降下集約は入口でフォルダーを配下の
        // ファイルへ展開するので、そこから先のトップレベルは投入時の列に居ない——一覧の
        // 再試行が owner を引き当てられるよう、ジョブが実際に扱った列を渡す。
        let (unfinished, unfinished_src_fs) = unfinished.into_parts();
        *ctx.transfer_report.borrow_mut() = Some(super::TransferReport {
            unfinished,
            unfinished_src_fs,
            sources: items,
            nothing_matched,
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, Some(&self.dest))
    }
}

/// 書庫の自己移動（#1477）を断る。`MoveJob` の FS 跨ぎ（ストリーミング）の腕が、転送の前に呼ぶ。
///
/// 次のどちらかに当たる出所があれば `Err`（1 件も運ばない）——
///
/// 1. 宛先が物理書庫で、出所が**その書庫ファイル自身またはそれを含むフォルダー**。書庫を
///    エントリとして書き込んだ後に出所（物理書庫）を消して、書庫ごと失う。
/// 2. 出所と宛先が**同じ書庫**（別インスタンスでもよい）で、出所の親が宛先と同じ（その場への
///    移動）、または宛先が出所自身・その配下。自分自身を同じエントリへ書いた後に出所を消すと、
///    唯一のエントリが消える。宛先で別の名前になる項目（`dest_name`）は、その場での改名なので
///    親が同じでも断らない。
fn refuse_archive_self_move(
    src_fs: &dyn FileSystem,
    dest_fs: &dyn FileSystem,
    paths: &[PathBuf],
    names: &[String],
    dest_names: &[Option<String>],
    dest: &std::path::Path,
) -> Result<(), AppError> {
    use crate::domain::error::ErrorDetail;
    use crate::domain::file_system::{is_same_store, physical_path_contains};
    let Some(archive) = dest_fs.backing_file() else {
        return Ok(());
    };
    if paths.iter().any(|p| physical_path_contains(p, archive)) {
        return Err(AppError::ArchiveError(ErrorDetail::key(
            "error-detail-archive-move-into-itself",
        )));
    }
    if !is_same_store(src_fs, dest_fs) {
        return Ok(());
    }
    // 書庫内パスは先頭末尾の区切りを落として `/` 区切りにそろえる。
    let norm = |p: &std::path::Path| {
        p.to_string_lossy()
            .replace('\\', "/")
            .trim_matches('/')
            .to_string()
    };
    let dest_norm = norm(dest);
    let onto_itself = paths.iter().enumerate().any(|(i, p)| {
        let src_norm = norm(p);
        let parent = src_norm.rsplit_once('/').map_or("", |(parent, _)| parent);
        let renamed = match (dest_names.get(i), names.get(i)) {
            (Some(Some(dn)), Some(n)) => dn != n,
            _ => false,
        };
        (parent == dest_norm && !renamed)
            || dest_norm == src_norm
            || dest_norm.starts_with(&format!("{src_norm}/"))
    });
    if onto_itself {
        return Err(AppError::ArchiveError(ErrorDetail::key(
            "error-detail-move-onto-itself",
        )));
    }
    Ok(())
}

pub struct MoveJob {
    /// 移動対象。項目ごとに `(パス, 表示名, 出所 FS)` を持ち、複数 FS 跨ぎの選択にも対応する。
    pub items: Vec<TransferSource>,
    pub dest: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// 転送後に移動先のアクセス権へ加える調整（#1583）。前向きの移動は設定から解いた値、
    /// **Undo の戻し転送は [`AclAction::Restore`]** が入る（同じ 1 本の経路で書き戻す）。
    ///
    /// [`AclAction::Restore`]: crate::domain::acl::AclAction::Restore
    pub acl: crate::domain::acl::AclAction,
    /// 作られたフォルダーの更新日時を出所へ揃えるか（#1486）。規約は [`CopyJob`] と同じ。
    pub preserve_dir_timestamps: bool,
    /// 無人モードの既定動作（#1448）。規約は [`CopyJob`] と同じ。**Undo の戻し転送は常に
    /// `None`**（取り消しが 2 度目の破壊にならないように）。
    pub unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
    /// 更新日時の許容差（#1485）。規約は [`CopyJob`] と同じ。
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// 出所を消す前に出所と宛先を照合し、一致した項目だけ出所を消すか（#2621）。**Undo の戻し
    /// 転送は常に `false`**。
    pub verify: bool,
}

impl MoveJob {
    /// 検証つきの移動で、出所 FS のネイティブ移動が中身を書き直す（＝コピーと削除になる）か
    /// （#2621）。真なら [`move_by_verified_native_copy`](Self::move_by_verified_native_copy) へ回す。
    fn rewrites_on_native_move(
        &self,
        src_fs: &Arc<dyn FileSystem>,
        paths: &[PathBuf],
        dest: &std::path::Path,
    ) -> bool {
        self.verify
            && src_fs
                .as_writable()
                .is_some_and(|w| w.native_move_rewrites_data(paths, dest))
    }

    /// ボリュームをまたぐネイティブ移動を「シェルでコピー → 照合 → 一致した出所だけ削除」で
    /// 行う（#2621）。
    ///
    /// コピーはシェルに任せる（OS の上書き確認・結合はコピーと同じ）。消してよいのは**宛先に
    /// 着いた**トップレベルのうち、運ばれなかった行（スキップ・失敗・不明）にも照合の問題の
    /// 行にも属さないものだけ。フォルダーの子が 1 件スキップされたなら、そのフォルダーの出所は
    /// 残す（シェルの［スキップ］は成功で返るので、結末は項目別の行で見る）。
    #[allow(clippy::too_many_arguments)]
    fn move_by_verified_native_copy(
        &self,
        ctx: &JobContext,
        src_fs: &Arc<dyn FileSystem>,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        dest_names: Vec<Option<String>>,
        dest: PathBuf,
        conflict: &mut ConflictResolver,
        undo: &mut TransferUndoAccumulator,
        unfinished: &mut super::UnfinishedRows,
    ) -> Result<(), AppError> {
        let Some(w) = src_fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        // フォルダーの更新日時は転送前に採る（#1486。コピーと同じ）。
        let dir_times = capture_native_dir_times(
            self.preserve_dir_timestamps,
            src_fs.as_ref(),
            self.dest_fs.as_ref(),
            &paths,
            ctx.cancellation_token,
        );
        let (outcome, copy_res) = w.copy_items_partial(
            &paths,
            Some(&names),
            Some(&dest_names),
            &dest,
            self.hwnd,
            conflict,
            Some(ctx.progress),
            Some(ctx.cancellation_token),
            true,
        );
        let NativeCopyOutcome {
            dests,
            unfinished: not_transferred,
            verify_pairs,
            ..
        } = outcome;

        // 以降の出所は**正規化した綴り**で扱う。記録（`add_native`）は `d.src`＝シェル転送が
        // 正規化した綴りで積まれ、タグ追従の残存判定（`is_source_retained`）は完全一致で
        // 比べるので、印を投入時の綴りで付けると残した出所が「移動済み」と読まれる。
        let normalize = crate::domain::virtual_path::normalize_path_buf;
        let name_by_path: std::collections::HashMap<PathBuf, String> = paths
            .iter()
            .map(|p| normalize(p))
            .zip(names.iter().cloned())
            .collect();
        let landed: std::collections::HashSet<PathBuf> =
            dests.iter().map(|d| normalize(&d.src)).collect();
        let (on_dest, not_landed): (Vec<PathBuf>, Vec<PathBuf>) = paths
            .iter()
            .map(|p| normalize(p))
            .partition(|p| landed.contains(p));
        // 宛先に着いたトップレベルのうち、運ばれなかった行を持たないもの。持つものは
        // 「宛先はできたが出所も残る」。
        let (copied, incomplete) = sources_cleared_by_verify(on_dest, &not_transferred, true);
        undo.mark_sources_retained(src_fs, &incomplete);
        // 着地にも運ばれなかった行にも現れないトップレベル。無人モード（スキップ・両方残す）が
        // 宛先の同名フォルダーへ**降りて**子を個別に運んだもので、頂点そのものの着地は無い
        // （`expand_colliding_folders`）。シェルの移動なら降りた殻も片付くが、ここはコピーなので
        // 子を運んでも出所は丸ごと残る。**黙って残さない**——残したことを印し、一覧に出す。
        let reported: std::collections::HashSet<PathBuf> = not_transferred
            .iter()
            .map(|u| normalize(&u.top_src))
            .collect();
        let descended: Vec<PathBuf> = not_landed
            .into_iter()
            .filter(|p| !reported.contains(p))
            .collect();
        undo.mark_sources_retained(src_fs, &descended);
        unfinished.extend(src_fs, not_transferred);
        // 転送自体が失敗・中断したなら、着かなかったことはそのエラーが語る（行を足さない）。
        if copy_res.is_ok() {
            unfinished.extend(
                src_fs,
                descended
                    .into_iter()
                    .map(|p| crate::domain::file_system::UnfinishedItem {
                        name: name_by_path
                            .get(&p)
                            .cloned()
                            .unwrap_or_else(|| p.to_string_lossy().into_owned()),
                        top_src: p.clone(),
                        src: p,
                        rel_dir: Vec::new(),
                        kind: crate::domain::file_system::UnfinishedKind::NotVerified,
                        landed_name: None,
                    }),
            );
        }

        // 権限と日時は運び終えた実績に対して（コピーと同じ）。移動の設定値で調整し、
        // 調整前を履歴へ控える（ネイティブ移動の腕と同じ）。
        let (snapshots, acl_res) = adjust_transfer_acl(self.dest_fs.as_ref(), &dests, &self.acl);
        undo.add_acl_snapshots(snapshots);
        restore_native_dir_times(self.dest_fs.as_ref(), &paths, &dir_times, &dests);
        undo.add_native(src_fs, &paths, dests);

        // 対を控えられなかったなら照合できない——全部を「未検証」で残す（安全側）。
        let target = match verify_pairs {
            Some(pairs) => crate::application::copy_verify::VerifyTargets::Pairs {
                src_fs: src_fs.clone(),
                pairs,
            },
            None => crate::application::copy_verify::VerifyTargets::NotVerifiable {
                src_fs: src_fs.clone(),
                names: copied
                    .iter()
                    .map(|c| {
                        name_by_path
                            .get(c)
                            .cloned()
                            .unwrap_or_else(|| c.to_string_lossy().into_owned())
                    })
                    .collect(),
                srcs: copied.clone(),
            },
        };
        let (copied, verify_res) = self.verify_before_delete(
            ctx,
            src_fs,
            target,
            copied,
            matches!(copy_res, Err(AppError::OperationCancelled)),
            // 出所はローカル（書庫ではない）ので鍵は尋ねない。
            None,
            undo,
            unfinished,
        );
        let del_res = self.delete_moved_sources(ctx, src_fs, copied, &name_by_path, undo);
        copy_res.and(acl_res).and(verify_res).and(del_res)
    }

    /// 出所を消す**前に**照合し、消してよい出所だけを返す（#2621）。戻り値の `Result` は
    /// 照合のキャンセルだけが `Err`。
    ///
    /// 一致しなかった・比べられなかった項目のトップレベルは出所を残す——宛先が壊れたまま出所を
    /// 消すと元に戻せない。残した項目は削除の失敗と同じ「出所も残る中間状態」として印を付け、
    /// 照合の行は一覧へ載せる。`transfer_cancelled` なら照合もしない（利用者は止めたかった）
    /// ——照合していないので 1 件も消さない。
    #[allow(clippy::too_many_arguments)]
    fn verify_before_delete(
        &self,
        ctx: &JobContext,
        src_fs: &Arc<dyn FileSystem>,
        target: crate::application::copy_verify::VerifyTargets,
        copied: Vec<PathBuf>,
        transfer_cancelled: bool,
        password: crate::domain::file_system::PasswordSource<'_>,
        undo: &mut TransferUndoAccumulator,
        unfinished: &mut super::UnfinishedRows,
    ) -> (Vec<PathBuf>, Result<(), AppError>) {
        let (issues, res) = if transfer_cancelled {
            (
                super::UnfinishedRows::new(),
                Err(AppError::OperationCancelled),
            )
        } else {
            crate::application::copy_verify::verify_targets(
                vec![target],
                self.dest_fs.as_ref(),
                password,
                Some(ctx.cancellation_token),
                ctx.progress,
            )
        };
        let (clear, keep) = sources_cleared_by_verify(copied, issues.items(), res.is_ok());
        undo.mark_sources_retained(src_fs, &keep);
        unfinished.append(issues);
        (clear, res)
    }

    /// 運び終えた（照合を通った）出所を消す。消えなかった項目は出所が残ったとして印を付ける。
    fn delete_moved_sources(
        &self,
        ctx: &JobContext,
        src_fs: &Arc<dyn FileSystem>,
        copied: Vec<PathBuf>,
        name_by_path: &std::collections::HashMap<PathBuf, String>,
        undo: &mut TransferUndoAccumulator,
    ) -> Result<(), AppError> {
        if copied.is_empty() {
            return Ok(());
        }
        // 削除する項目に対応する表示名を引く（出所が GD のとき file_id でなく実名を出す）。
        let copied_names: Vec<String> = copied
            .iter()
            .map(|p| {
                name_by_path
                    .get(p)
                    .cloned()
                    .unwrap_or_else(|| p.to_string_lossy().to_string())
            })
            .collect();
        let (del_outcome, del_res) = src_fs
            .as_writable()
            .map(|w| {
                // FS 跨ぎ move の出所削除。ごみ箱内パス（`trashed`）は Undo に使わない
                // （宛先側で逆操作するため）ので使わない。消えた項目（`deleted`）は
                // 下で出所が残ったものを割り出すのに使う。
                w.delete_items_partial(
                    &copied,
                    Some(&copied_names),
                    self.hwnd,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| (DeleteOutcome::none(), Err(unsupported_write_err())));

        // 出所削除に失敗したら「コピー済みだが出所も残る」中間状態。完了済み項目を
        // 可逆 Move として記録しないよう印を付ける（#544 Phase 2）。
        if del_res.is_err() {
            // 一括削除が途中で落ちても、消えた項目は実績に載る（#1764）。消えなかった
            // 項目だけを出所が残ったとして記録する——全件を残存にすると、消えた項目の
            // 配下のタグが残骸になる（#2531 PR レビュー P2）。
            let deleted: std::collections::HashSet<&PathBuf> = del_outcome.deleted.iter().collect();
            let left: Vec<PathBuf> = copied
                .iter()
                .filter(|p| !deleted.contains(p))
                .cloned()
                .collect();
            undo.mark_sources_retained(src_fs, &left);
        }
        del_res
    }
}

impl FileJob for MoveJob {
    fn op_type(&self) -> usize {
        file_op::MOVE_ITEMS
    }

    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            self.items
                .iter()
                .map(|item| (item.fs.as_ref(), item.path.as_path())),
            self.dest_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 運ばれなかった項目の一覧（#1904）。展開より前に用意する理由は Copy と同様。
        let mut unfinished = super::UnfinishedRows::new();

        // 配下の展開（#1984）も Copy と同様。**コピーだけ直して移動を忘れる**のが、対の動詞を
        // 持つ機能で最もありがちな落とし方（#1479 の `move_one` に `new_name` を足したのと
        // 同じ理由）。引き上げ（#1439）も同じ入口で展開する。
        let expansion = super::flatten_descend::expand_descended(
            &self.items,
            ctx.progress,
            ctx.cancellation_token,
            &mut unfinished,
            &crate::infrastructure::item_metadata::MetadataResolver,
        )?;
        // `opened`（#2029）は運び終えたあとの後始末（`remove_emptied_sources`）へ渡すため
        // 取っておく——**move だけ**の後始末で、copy は呼ばない。
        let super::flatten_descend::DescendExpansion {
            items,
            placements,
            opened,
            ensure_dirs,
        } = expansion;

        // 包含マスク付きの転送が 1 件も運ばずに終わるか（#2577）。取りこぼしが無いのに空なら、
        // 承認した転送が何もしなかったことを UI がトーストで知らせる（`TransferReport::nothing_matched`）。
        let nothing_matched = self.items.iter().any(|s| s.include_mask().is_some())
            && items.is_empty()
            && unfinished.is_empty();

        // ジョブ全体で 1 つの ConflictResolver を共有する（Copy と同様。件数は展開後）。
        let mut conflict = ConflictResolver::for_policy(
            ctx.ui,
            items.len() > 1,
            self.unattended,
            self.timestamp_tolerance,
        );

        // Undo 基盤（#560）向けに「実際に作られた宛先」を集約する（Copy と同様）。
        let mut undo = TransferUndoAccumulator::new();
        undo.note_descended(placements);
        let groups = group_transfer_items(&items);
        undo.note_src_fs_count(distinct_src_fs_count(&groups));
        // 階層再現（#1645）で作った中間フォルダーの作成先キャッシュ（Copy と同様）。
        let mut dir_cache = std::collections::HashMap::new();

        // Copy と同様、途中失敗しても完了済みの宛先を Undo 基盤へ運べるよう、結果に関わらず
        // 最後に `undo.finish()` を通す（#544）。可変借用を閉じたクロージャでループを実行する。
        // 転送ループが**着手した**グループ数（`ensure_dest_subdir` を通った時点で数える）。失敗で
        // 止まったとき、これ以降のグループは一度も試されていない（#2638）。
        let reached = std::cell::Cell::new(0usize);
        let result = (|| -> Result<(), AppError> {
            // 除外の展開（#1406）で中身が全部除外されたフォルダーは運ぶ項目を持たないので、
            // グループより先に宛先へ器だけ作る（作成先はグループと同じキャッシュで共有する）。
            for rel_dir in &ensure_dirs {
                ensure_dest_subdir(self.dest_fs.as_ref(), &self.dest, rel_dir, &mut dir_cache)?;
            }
            for (gi, group) in groups.iter().enumerate() {
                let src_fs = group.fs.clone();
                let rel_dir = group.rel_dir.clone();
                let dest = ensure_dest_subdir(
                    self.dest_fs.as_ref(),
                    &self.dest,
                    &rel_dir,
                    &mut dir_cache,
                )?;
                reached.set(gi + 1);
                let (paths, names, dest_names) = group.split();
                let native = use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref());
                if native && self.rewrites_on_native_move(&src_fs, &paths, &dest) {
                    // ボリュームをまたぐネイティブ移動はシェルがコピーと削除を一続きで行い、
                    // 間に照合を挟めない。検証つきなら自分でコピー → 照合 → 削除に割る（#2621）。
                    self.move_by_verified_native_copy(
                        ctx,
                        &src_fs,
                        paths,
                        names,
                        dest_names,
                        dest,
                        &mut conflict,
                        &mut undo,
                        &mut unfinished,
                    )?;
                } else if native {
                    // **移動では転送前に採るしかない**（#1486）。運び終えた時点で出所は消えており、
                    // シェル任せの転送は途中経過を覗けない。
                    let dir_times = capture_native_dir_times(
                        self.preserve_dir_timestamps,
                        src_fs.as_ref(),
                        self.dest_fs.as_ref(),
                        &paths,
                        ctx.cancellation_token,
                    );
                    // 同一インスタンスのネイティブ転送。ローカル FS は実宛先と上書き有無を捕捉して
                    // 返し（Undo 可能）、クラウドの多くは空 Vec を返す（捕捉非対応＝Undo 対象外）。
                    // MEGA は移動の実宛先を返す（タグの追従用、#2755）が、同一 FS のクラウドの移動は
                    // 実宛先の有無に関わらず `build_transfer_record` が Undo 対象外にする（ごみ箱能力の要件）。
                    // `add_native` が件数不一致・上書き・降下（既存フォルダーへの結合, #2528）を非可逆と判定する。
                    //
                    // Copy と同じく**失敗しても実績を先に取り込む**（#1720）。move は取りこぼしが
                    // あっても他の項目は実際に動いているので、履歴に載らないと戻す手段が消える。
                    let (outcome, res) = src_fs
                        .as_writable()
                        .map(|w| {
                            w.move_items_partial(
                                &paths,
                                Some(&names),
                                Some(&dest_names),
                                &dest,
                                self.hwnd,
                                &mut conflict,
                                Some(ctx.progress),
                                Some(ctx.cancellation_token),
                            )
                        })
                        .unwrap_or_else(|| {
                            (NativeCopyOutcome::default(), Err(unsupported_write_err()))
                        });
                    // 移動では `reproduced_dir_times` は常に空（器を作り直さない）。
                    let NativeCopyOutcome {
                        dests,
                        unfinished: not_transferred,
                        ..
                    } = outcome;
                    unfinished.extend(&src_fs, not_transferred);
                    // アクセス権の調整（#1583）。移動は**同じオブジェクトの付け替え**なので、
                    // 調整前の状態を控えて履歴へ運ぶ——戻し転送では権限が戻らないため。
                    let (snapshots, acl_res) =
                        adjust_transfer_acl(self.dest_fs.as_ref(), &dests, &self.acl);
                    undo.add_acl_snapshots(snapshots);
                    // 同一ボリュームの移動は OS が日時ごと付け替えるので、ここは同じ値を
                    // 書き直すだけの no-op になる。効くのはボリューム跨ぎ（実測済み）。
                    restore_native_dir_times(self.dest_fs.as_ref(), &paths, &dir_times, &dests);
                    undo.add_native(&src_fs, &paths, dests);
                    res.and(acl_res)?;
                } else {
                    // 書庫（#1477）の自己移動は、**何も書く前に**断る。書庫へ commit した後に出所を消すと、
                    // 唯一の実体（書庫ファイルそのもの、または書庫の中の同じエントリ）を失う。UI の
                    // ガード（`evaluate_drop`）を通らない投入（Undo/Redo・外部ドロップ等）のための最後の砦。
                    refuse_archive_self_move(
                        src_fs.as_ref(),
                        self.dest_fs.as_ref(),
                        &paths,
                        &names,
                        &dest_names,
                        &dest,
                    )?;
                    // 異なる FS 間、またはネイティブ転送非対応の同一 FS は、コピーしてから
                    // 「コピー成功項目のみ」を出所 FS から削除する（部分失敗時に未コピー項目を消さない）。
                    // 後段削除で実名を表示するため、パス→表示名の対応を保持しておく（#467）。
                    // 一覧（#1904）の名前欄は `names` をそのまま使う——`paths` と同じ並びで
                    // 渡す必要があり、`name_by_path`（順序を持たない）からは組めない。
                    let name_by_path: std::collections::HashMap<PathBuf, String> =
                        paths.iter().cloned().zip(names.iter().cloned()).collect();
                    // 書庫からの移動は利用者が明示的に始めた経路なので鍵を尋ねてよい（#2187）。
                    // 書庫（ZIP, #1477）からの移動はここへ来る（出所を消せるのは書庫が書き込み可の
                    // ときだけで、`sources_writable_or_warn` が先に弾く）。Copy と対の同じ行なので揃える。
                    let password_source = ctx.archive_password.map(|store| {
                        crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
                    });
                    let password = password_source
                        .as_ref()
                        .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource);
                    // 検証（#2621）の対象。書き終えたファイルの対を集める（規約は CopyJob と同じ）。
                    let verify_cell = std::cell::RefCell::new(Vec::new());
                    let (outcomes, not_transferred, copy_res) = cross_fs_copy_items(
                        paths,
                        Some(&names),
                        Some(&dest_names),
                        src_fs.clone(),
                        dest,
                        self.dest_fs.clone(),
                        ctx.progress,
                        Some(ctx.cancellation_token),
                        &mut conflict,
                        self.preserve_dir_timestamps,
                        password,
                        self.verify.then_some(&verify_cell),
                    );

                    undo.add_streaming(&src_fs, &outcomes);
                    unfinished.extend(&src_fs, not_transferred);

                    // 変換して書き出した項目は出所が残る（#1874）。「宛先はできたが出所も残る」
                    // 中間状態で、可逆 Move の記録を抑える——さもないと Undo が `.docx` を、まだ在る
                    // Google ドキュメントの上へ戻そうとする。項目ごとに印を付ける（#2543）——
                    // ジョブ全体の印はそこから導かれる。
                    undo.mark_sources_retained(&src_fs, &sources_kept_by_conversion(&outcomes));

                    let mut copied: Vec<PathBuf> = sources_safe_to_delete(outcomes);

                    // 出所を消す**前に**照合する（#2621）。一致しなかった・比べられなかった項目の
                    // トップレベルは出所を残す——宛先が壊れたまま出所を消すと元に戻せない。
                    // 残した項目は削除の失敗と同じ「出所も残る中間状態」として印を付ける。
                    //
                    // **グループごとに照合してから消す**。全グループを運び終えてからまとめて
                    // 照合する形にすると、途中のグループで転送が失敗したときに、それまでの
                    // グループの出所を消す時機が無くなる（今までの移動は運べたぶんを消していた）。
                    let mut verify_res = Ok(());
                    if self.verify {
                        let (clear, res) = self.verify_before_delete(
                            ctx,
                            &src_fs,
                            crate::application::copy_verify::VerifyTargets::Pairs {
                                src_fs: src_fs.clone(),
                                pairs: verify_cell.into_inner(),
                            },
                            copied,
                            matches!(copy_res, Err(AppError::OperationCancelled)),
                            password,
                            &mut undo,
                            &mut unfinished,
                        );
                        copied = clear;
                        verify_res = res;
                    }

                    let del_res =
                        self.delete_moved_sources(ctx, &src_fs, copied, &name_by_path, &mut undo);

                    // コピーのエラーを優先して伝播し、次に照合（キャンセルだけが `Err`）、
                    // 最後に削除のエラーを伝播する。
                    copy_res.and(verify_res).and(del_res)?;
                }
            }
            Ok(())
        })();

        // 後続のグループは一度も試されていない（#2638）。失敗で止まったなら未試行として一覧へ
        // 載せる。**キャンセルは載せない**（#2632 と同じ規約——利用者が止めたもの）。判定は
        // 検証より前の、転送ループの `result`。個々の `?` ではなく合流点で 1 回だけ。
        if let Err(e) = &result
            && !matches!(e, AppError::OperationCancelled)
        {
            untried_group_rows(&groups[reached.get()..], &mut unfinished);
        }

        // 開いた出所フォルダーの後始末（#2029）。**move だけ**——copy では出所が残るのが正しい。
        // **失敗した転送でも通す**（運べた子のぶんだけ空になっていることがあり、そこを残すと
        // 「移動したのにコピーされただけ」の殻が積み上がる）。中断だけは別——利用者が止めたのだから
        // クラウドへ往復を足さない。
        if !matches!(result, Err(AppError::OperationCancelled)) {
            let removed =
                super::flatten_descend::remove_emptied_sources(opened, ctx.cancellation_token);
            undo.note_removed_sources(removed);
        }
        // 宛先の下に確かめた／作った中間フォルダー（#2784）。Undo の戻し転送が作り直した
        // フォルダーの新しい ID をタグの付け替えに使う。
        undo.note_ensured_dirs(dir_cache);

        undo.finish(&conflict, ctx);
        // 一覧は Undo の記録とは**別の枠**へ書く（#1904）。`undo.finish` は上書きが 1 件でも
        // あれば記録を落とすが、一覧はそういう転送でこそ出す必要がある。
        //
        // `sources` は**展開後**の項目列（#1984）。降下集約は入口でフォルダーを配下の
        // ファイルへ展開するので、そこから先のトップレベルは投入時の列に居ない——一覧の
        // 再試行が owner を引き当てられるよう、ジョブが実際に扱った列を渡す。
        let (unfinished, unfinished_src_fs) = unfinished.into_parts();
        *ctx.transfer_report.borrow_mut() = Some(super::TransferReport {
            unfinished,
            unfinished_src_fs,
            sources: items,
            nothing_matched,
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, Some(&self.dest))
    }
}

pub struct DuplicateJob {
    /// 複製する項目。1 件でも複数でも同じ形（#1427）。名前は投入前に
    /// [`DuplicateNameResolveJob`] が解決済みで、宛先ごとに重複しないことが保証されている
    /// （#2261 で宛先が項目ごとになった）。
    pub items: Vec<super::DuplicateItem>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// 複製先のアクセス権へ加える調整（#1583）。**コピーと同じ設定**（`copy_acl`）から来る
    /// ——複製先も「新しく作られたオブジェクト」で、継承の遮断が外れるのは同じだから。
    pub acl: crate::domain::acl::AclAction,
}

impl FileJob for DuplicateJob {
    fn op_type(&self) -> usize {
        file_op::DUPLICATE_ITEM
    }

    /// 出所も宛先も `fs` の中（同じ FS）なので、項目ごとの宛先だけで足りる（#2261）。
    /// 同じフォルダーへ複製する項目が複数あっても、宛先キーは 1 つに畳む。
    ///
    /// **`All` は畳まれる側ではなく全体を飲み込む**（[`transfer_keys`] と同じ規約）。
    /// `conflicts` は `All` に対して常に真なので、先に別のキーが入っていると `All` のほうが
    /// 「既にある」として捨てられ、解決できなかった宛先を使う別のジョブと並走する。
    fn resource_keys(&self) -> Vec<ResourceKey> {
        let mut keys: Vec<ResourceKey> = Vec::new();
        for item in &self.items {
            let key = resource_key_of(self.fs.as_ref(), &item.dest_dir.fs_boundary_path());
            if matches!(key, ResourceKey::All) {
                return vec![ResourceKey::All];
            }
            if !keys.iter().any(|k| super::scheduler::conflicts(k, &key)) {
                keys.push(key);
            }
        }
        keys
    }

    /// 各項目を順に複製し、**実際に作れた分**を Undo 基盤へ運ぶ（#1427）。
    ///
    /// 1 件の失敗で残りを捨てないのは、複数選択の複製が「独立した N 個の生成」だから
    /// （転送のように 1 つの宛先へ積む操作ではない）。異常名（末尾ピリオド等）は
    /// [`WritableFileSystem::duplicate_item`] がシェルへ渡す前に弾くので、選択に 1 つ混ざって
    /// いるだけで他が全部落ちるのは筋が通らない（#1720）。
    ///
    /// 返すエラーの決め方は 3 通り。**1 件も作れなかったときは最初のエラーをそのまま返す**
    /// ——理由が唯一の手掛かりで、握り潰すと単一複製の失敗が現行より粗くなる。1 件でも
    /// 作れていれば、取りこぼした**複製元の名前**を挙げて [`AppError::ItemsNotTransferred`]
    /// で返す（「これは作られていない」が確かなことの全て）。キャンセルはどちらより優先する
    /// ——利用者自身の操作なので、そこで打ち切った旨だけを返す。
    ///
    /// 成功分の書き出しは**成否に関わらず**行う。積まないと部分実行が履歴に残らず、次の `Z`
    /// が 1 つ前の無関係な操作を取り消す（#935 / #1720 と同じ理由）。
    ///
    /// # 連番の打ち切り（#2677）
    ///
    /// 同じ `source` が複数回現れるバッチ（複製数を指定した連番）では、その source の項目が
    /// 1 つ失敗（`OperationCancelled` 以外の `Err`）したら**その source の残りは試さず**、
    /// 取りこぼしとして報告する（他の source は続行する）。報告名は、その source がバッチ内で
    /// 複数回現れるなら `new_name`（どの連番かを区別するため）、そうでなければ `display_name`。
    /// これで「各 source の実績は、その source の項目列の先頭からの連続」が保証される——
    /// Undo 側が出現順で実績と突き合わせる前提で、途中が抜けた連番を作ると取り違える。
    ///
    /// 中止の旗は**項目の間**（このループ）と**項目の内部**（`duplicate_item` へ渡す
    /// `ctx.cancellation_token`。#2066）の両方で見る。項目の間だけだと、利用者が選ぶのは
    /// 大抵 1 件なので「ジョブを中止」が一度も効かない。
    ///
    /// # 途中で止まった項目の**部分生成物**も実績に載せる（#2066 PR レビュー P1）
    ///
    /// 帰属は **FS が [`WritableFileSystem::duplicate_item`] の戻り値
    /// `(Option<PathBuf>, Result<(), AppError>)` で確定する**——フォルダーの階層再現は
    /// FS が作った器の実 id、S3 は 1 件でも運んだ宛先キー、ローカルはシェル転送後に残った宛先。
    /// 合成パス（`join_child(dest_dir, new_name)`）＋呼ぶ前後の `exists` 比較は採らない。
    /// Google Drive / Box のようなフラット ID の FS では合成パスが有効な id でなく `exists` が
    /// 常に false で解決できず、path 系でも呼ぶ前後の比較は他プロセスの同名作成を巻き込む
    /// TOCTOU だった。**「呼ぶ前から在った項目を返さない」責務は FS 側にある**（`.0` の doc）。
    ///
    /// [`WritableFileSystem::duplicate_item`]: crate::domain::WritableFileSystem::duplicate_item
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let total = self.items.len();
        let mut created: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        let mut first_error: Option<AppError> = None;
        let mut cancelled = false;
        // 連番（#2677）: 同じ `source` が複数回現れるバッチでは、その source の項目が 1 つ失敗したら
        // 残りを試さない。取りこぼしの報告名もその source に限って `new_name` にする。
        let repeated =
            |source: &PathBuf| self.items.iter().filter(|x| &x.source == source).count() > 1;
        let skipped_name = |item: &super::DuplicateItem| {
            if repeated(&item.source) {
                item.new_name.clone()
            } else {
                item.display_name.clone()
            }
        };
        let mut failed_sources: Vec<&PathBuf> = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            if failed_sources.contains(&&item.source) {
                skipped.push(skipped_name(item));
                continue;
            }
            report_named_item_progress(ctx, total, i, item.display_name.clone());
            let dest_dir = item.dest_dir.fs_boundary_path();
            let (made, res) = w.duplicate_item(
                &item.source,
                &dest_dir,
                &item.new_name,
                self.hwnd,
                Some(ctx.cancellation_token),
            );
            // 生成物は FS の戻り値をそのまま使う（成否に関わらず。doc の節）。`Ok` なのに
            // `None` は契約違反だが、実績を落とすより合成パスで埋めるほうがまし。
            if let Some(made) = made {
                created.push((item.source.clone(), made));
            } else if res.is_ok() {
                log::warn!(
                    "duplicate_item が Ok を返したのに生成物パスを返さなかった: {:?}",
                    item.source
                );
                created.push((
                    item.source.clone(),
                    crate::domain::fs_boundary_path::join_child(&dest_dir, &item.new_name),
                ));
            }
            match res {
                Ok(()) => {}
                // 利用者の中止（ジョブ一覧・進捗ダイアログ・シェルの窓）。残りを続けない。
                Err(AppError::OperationCancelled) => {
                    cancelled = true;
                    break;
                }
                Err(e) => {
                    skipped.push(skipped_name(item));
                    failed_sources.push(&item.source);
                    first_error.get_or_insert(e);
                }
            }
        }
        let clean = !cancelled && skipped.is_empty();
        // アクセス権の調整（#1583）は**作れたものだけ**に対して行う。複製は一意名を解決して
        // から作るので上書きは起こらず、`overwrote` は常に false。調整前の記録は持ち帰らない
        // ——Undo は生成物をごみ箱へ送るので、調整も一緒に消える（コピーと同じ）。
        let dests: Vec<TransferDest> = created
            .iter()
            .map(|(src, dest)| TransferDest {
                src: src.clone(),
                dest: dest.clone(),
                overwrote: false,
            })
            .collect();
        let (_snapshots, acl_res) = adjust_transfer_acl(self.fs.as_ref(), &dests, &self.acl);
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            item_src_fs: vec![super::SourceFs(self.fs.clone()); created.len()],
            items: created.clone(),
            clean,
            // 複製は一意名を解決してから作るので上書きは起きず、move の出所残存とも無縁。
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
        });
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        // `first_error` が `Some` であることと `skipped` が非空であることは同値（同じ腕で積む）。
        // ここを `skipped.is_empty()` で分岐すると、到達しない「エラーが無いのに失敗」の枝を
        // 埋めることになる。
        // 複製そのもののエラーを優先する。「作れなかった」のほうが先に直すべき話で、権限の
        // 食い違いは作れた項目についてしか言えない（転送の 2 つと同じ順序）。
        match first_error {
            None => acl_res,
            Some(e) if created.is_empty() => Err(e),
            Some(_) => Err(AppError::ItemsNotTransferred(
                crate::domain::error::summarize_names(skipped),
            )),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.items.iter().map(|d| {
            let to = crate::domain::fs_boundary_path::join_child(
                &d.dest_dir.fs_boundary_path(),
                &d.new_name,
            );
            SubjectItem {
                to: Some(to.to_string_lossy().into_owned()),
                ..SubjectItem::of(d.display_name.clone(), &d.source)
            }
        });
        Some(OperationSubjects::new(items, None))
    }
}

// ─── DuplicateNameResolveJob (Concurrent レーン) ──────────────────────────
// 複製（duplicate）の一意名を非同期に解決する（#1087）。結果は専用の
// `DuplicateNameResolvedNotifier` 経由でカスタムウィンドウメッセージとして UI へ送り、
// UI 側が受け取ってから入力ダイアログを開く。

/// 「どの項目を、どこへ複製する名前を解決するか」（#1087）。
///
/// 完了通知の陳腐化判定に使う投入元の識別子（`pane_index` / `view_id`）も併せて運ぶ。
#[derive(Clone)]
pub struct DuplicateNameResolveRequest {
    pub pane_index: usize,
    /// 投入元のタブ。受信側が現在の active tab と照合して陳腐化を判定する。
    pub view_id: crate::application::roles_updater::ViewId,
    /// 複製する項目の `(パス（FS 境界形）, 表示名, 複製先フォルダー)`。一意名は表示名を基底に
    /// 作る。パス由来の `file_name()` を使わないのは、Google Drive / Box では既定名が file_id
    /// になるため（#1087 以前からの規約）。複数選択（#1427）でも 1 要求にまとめる——1 件ごとに
    /// 要求を分けると、UI 側が待ちを 1 つしか持たない設計（連打の破棄）と噛み合わない。
    ///
    /// 複製先は**項目ごと**に持つ（#2261）。検索結果からの複製は項目ごとに親フォルダーが違い、
    /// 通常ビューでは全項目が同じ値（ペインのカレント）を持つ。階層パスの FS なら
    /// `source.parent()` と一致するが、フラット ID の FS では導出できないので明示的に運ぶ。
    pub items: Vec<(PathBuf, String, crate::domain::virtual_path::VirtualPath)>,
    /// 複製元と各項目の複製先が属する FS。
    pub fs: Arc<dyn FileSystem>,
    /// `Some` のとき `items` はちょうど 1 件で、その項目を `count` 個に展開する（#2677）。
    /// 結果は承認済み（名前ダイアログが承認を兼ねたので、UI は確認を重ねない）。
    pub series: Option<DuplicateSeries>,
}

/// 複製数を指定した連番複製の指定（#2677）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateSeries {
    /// 1 個目の名前（ダイアログで確定した名前。そのまま使う）。2 個目以降はこれを基に採番する。
    pub first_name: String,
    /// 作る個数（`first_name` を含む）。
    pub count: usize,
    /// 承認した時点の投入元ペインの一覧（場所）。タグ追従の出所キーをこれで組む——結果を受け取る
    /// 頃にはペインが別の場所・別のタブを見ていることがあり、受信時に引き直すと出所を取り違える。
    pub listing: crate::domain::virtual_path::VirtualPath,
}

/// 複製の一意名解決ジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// UI スレッドから外す理由は判定が**止まりうる**こと。`name_exists` は
/// `WritableFileSystem::resolve_existing` / `FileSystem::exists` を叩き、クラウド FS では
/// `block_on_async` の同期 HTTP になる。SharePoint は site/drive 解決込みで 1 回の判定が複数
/// 往復し、しかも探索は既存の `foo~1`, `foo~2` … を 1 つずつ潰していくので、**同じ項目を
/// 繰り返し複製するほど往復が増える**。応答しないサーバーではタイムアウトまで戻らない。
pub struct DuplicateNameResolveJob {
    pub request: DuplicateNameResolveRequest,
    pub duplicate_name_notifier: Arc<dyn super::DuplicateNameResolvedNotifier>,
}

impl FileJob for DuplicateNameResolveJob {
    fn op_type(&self) -> usize {
        file_op::RESOLVE_DUPLICATE_NAME
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    /// Exclusive レーンへ載せると、実行中のコピー等が終わるまでダイアログが開かない。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let cancelled = || {
            ctx.cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        // 実行直前のキャンセル確認。投入後に別の場所へ移った要求を走らせない。
        if cancelled() {
            return Ok(());
        }
        let req = &self.request;
        if let Some(series) = &req.series {
            // 連番モード（#2677）: 1 項目を `count` 個に展開する。
            debug_assert_eq!(req.items.len(), 1, "連番の名前解決は 1 件だけを受け付ける");
            let [(source, display_name, dest_dir)] = req.items.as_slice() else {
                log::warn!(
                    "連番の名前解決は 1 件だけを受け付ける（items={}）",
                    req.items.len()
                );
                return Ok(());
            };
            let boundary = dest_dir.fs_boundary_path();
            let names = resolve_series_duplicate_names(
                &series.first_name,
                series.count,
                req.fs.name_equivalence(),
                |n| !cancelled() && name_exists(req.fs.as_ref(), &boundary, n),
            );
            if cancelled() {
                return Ok(());
            }
            self.duplicate_name_notifier.notify_duplicate_name_resolved(
                super::DuplicateNameResolvedPayload {
                    job_id: ctx.job_id,
                    pane_index: req.pane_index,
                    view_id: req.view_id,
                    items: names
                        .into_iter()
                        .map(|new_name| super::DuplicateItem {
                            source: source.clone(),
                            display_name: display_name.clone(),
                            new_name,
                            dest_dir: dest_dir.clone(),
                        })
                        .collect(),
                    fs: req.fs.clone(),
                    approved_listing: Some(series.listing.clone()),
                },
            );
            return Ok(());
        }
        // **問い合わせ 1 回ごとに**キャンセルを確認する。採番は空き番号が見つかるまで
        // `foo~1`, `foo~2` … を 1 つずつ潰していくので、開始時だけの確認では、捨てたはずの
        // ジョブが残りの往復を最後まで続けてしまう（既存の複製が多いフォルダーで連打・移動を
        // すると、捨てた解決の同期 HTTP が新しい解決と重なる）。キャンセル後は「空いている」と
        // 答えて探索を打ち切り、結果はこの直後の確認で捨てる。複数選択（#1427）では項目数だけ
        // 往復が伸びるので、この粒度の確認は単一のときより効く。
        // 確保済みの名前は FS の名前同値規則で畳む（PR#1744 レビュー P2）。既存名の判定
        // （`name_exists`）が畳むのに確保集合だけ生の文字列で比べると、Box で `foo~2.txt` と
        // `FOO~2.txt` を別物と見なして同じ名前を 2 つ投入する。
        //
        // **予約集合は宛先ごとに独立させる**（#2261）。検索結果からの複製は項目ごとに親が
        // 違いうるので、1 つの予約集合で畳むと別フォルダーの同名どうしが互いを避け合い、
        // 片方が余計に採番されてしまう。宛先（`VirtualPath` の等値）でグループ化し、
        // グループごとに `resolve_duplicate_names` を呼ぶ——出現順は元の並びを保つ。
        struct DestGroup {
            dest_dir: crate::domain::virtual_path::VirtualPath,
            boundary: PathBuf,
            indices: Vec<usize>,
            display_names: Vec<String>,
        }
        let mut groups: Vec<DestGroup> = Vec::new();
        for (idx, (_, name, dest_dir)) in req.items.iter().enumerate() {
            match groups.iter_mut().find(|g| &g.dest_dir == dest_dir) {
                Some(g) => {
                    g.indices.push(idx);
                    g.display_names.push(name.clone());
                }
                None => groups.push(DestGroup {
                    dest_dir: dest_dir.clone(),
                    boundary: dest_dir.fs_boundary_path(),
                    indices: vec![idx],
                    display_names: vec![name.clone()],
                }),
            }
        }
        let mut resolved_names: Vec<Option<String>> = vec![None; req.items.len()];
        for group in &groups {
            if cancelled() {
                break;
            }
            let unique_names =
                resolve_duplicate_names(&group.display_names, req.fs.name_equivalence(), |n| {
                    !cancelled() && name_exists(req.fs.as_ref(), &group.boundary, n)
                });
            for (idx, name) in group.indices.iter().zip(unique_names) {
                resolved_names[*idx] = Some(name);
            }
        }
        // 解決後の確認。応答しない FS で長く待った後の結果は、その間にユーザーが移動していれば
        // 捨てる（通知すると今いる場所と無関係な複製ダイアログが突然開く）。打ち切った探索の
        // 中途半端な名前を通知しないのも、この確認の役目。
        if cancelled() {
            return Ok(());
        }
        self.duplicate_name_notifier.notify_duplicate_name_resolved(
            super::DuplicateNameResolvedPayload {
                job_id: ctx.job_id,
                pane_index: req.pane_index,
                view_id: req.view_id,
                items: req
                    .items
                    .iter()
                    .zip(resolved_names)
                    .map(
                        |((source, display_name, dest_dir), new_name)| super::DuplicateItem {
                            source: source.clone(),
                            display_name: display_name.clone(),
                            new_name: new_name.unwrap_or_default(),
                            dest_dir: dest_dir.clone(),
                        },
                    )
                    .collect(),
                fs: req.fs.clone(),
                approved_listing: None,
            },
        );
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

pub struct CompressJob {
    pub srcs: Vec<PathBuf>,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest: PathBuf,
    /// UI で選ばれた指定（形式 #866 / パスワード #1650）。`dest` の拡張子とは独立に効く。
    ///
    /// 展開（[`ExtractJob`]）が鍵の**預かり所**（`ArchivePassword`）を持つのと対照的に、
    /// ここは鍵を**このジョブ 1 回ぶんの指定として**持つ。作成の鍵は利用者がいま決めた値で、
    /// 「その書庫を開くために覚えておく値」とは別物だからである。
    pub options: CompressOptions,
}

impl FileJob for CompressJob {
    fn op_type(&self) -> usize {
        file_op::COMPRESS_ITEMS
    }

    /// 出所の各項目と、作る書庫（`dest`）。書庫は出所と同じ FS 上に作る。
    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            self.srcs
                .iter()
                .map(|path| (self.src_fs.as_ref(), path.as_path())),
            self.src_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        self.src_fs
            .as_compressible()
            .map(|c| {
                c.compress_items(
                    &self.srcs,
                    &self.dest,
                    &self.options,
                    None,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_compress_err()))
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.srcs.iter().map(|p| SubjectItem::named_by_path(p));
        Some(OperationSubjects::new(items, Some(&self.dest)))
    }
}

pub struct ExtractJob {
    pub src: PathBuf,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest: PathBuf,
    /// 展開ダイアログで選ばれた指定（#1364）。作成側の [`CompressJob::options`] と同じく、
    /// **このジョブ 1 回ぶんの指定**として持つ（記憶するのは設定側の仕事）。
    pub options: crate::domain::archive_format::ExtractOptions,
}

impl FileJob for ExtractJob {
    fn op_type(&self) -> usize {
        file_op::EXTRACT_ITEMS
    }

    /// 書庫（`src`）と展開先（`dest`）。どちらも `src_fs` 上のパス。
    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            std::iter::once((self.src_fs.as_ref(), self.src.as_path())),
            self.src_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // ジョブ側でプロンプトを持つのは**利用者が明示的に始めた経路**——展開と、
        // 書庫から外へのコピー／移動（#2187）——で、provider 側は預かっている鍵を
        // 黙って使うだけ。鍵の預かり所は
        // [`JobContext::archive_password`] が運ぶ（#1397 / #2187 で配線を 1 本にした）
        // ——閲覧側 provider へ配ったのと**同じ `Arc`** で、ここで 1 度入れた鍵はそのまま
        // 一覧・プレビューにも効く。
        let password_source = ctx.archive_password.map(|store| {
            crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
        });
        self.src_fs
            .as_compressible()
            .map(|c| {
                c.extract_items(
                    &self.src,
                    &self.dest,
                    None,
                    password_source
                        .as_ref()
                        .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource),
                    self.options,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_extract_err()))
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.src)],
            Some(&self.dest),
        ))
    }
}

/// 選択ファイルを指定サイズのパートへ分割するジョブ（#868）。
///
/// 実体は [`file_split::split_file`](crate::application::file_split::split_file) で、FS の能力
/// （`CompressibleFileSystem` のような）ではなく `open_read` + `open_write` だけで動く。
/// ここはジョブの器（進捗とキャンセルトークンの受け渡し）に徹する。
pub struct SplitFileJob {
    pub src: PathBuf,
    pub fs: Arc<dyn FileSystem>,
    pub dest_dir: PathBuf,
    /// 出力パートの基底名。`base_name.001`, `.002`, … が作られる。
    pub base_name: String,
    /// 元ファイルのサイズ（進捗の分母）。一覧が持つ値をそのまま運ぶ。
    pub total_bytes: u64,
    pub part_size: u64,
    /// ユーザーが打ったサイズの綴り。パート数が多すぎるときのエラー文へ差し込む。
    pub size_display: String,
}

impl FileJob for SplitFileJob {
    fn op_type(&self) -> usize {
        file_op::SPLIT_FILE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        crate::application::file_split::split_file(
            self.fs.as_ref(),
            &self.src,
            &self.base_name,
            &self.dest_dir,
            self.total_bytes,
            self.part_size,
            &self.size_display,
            Some(ctx.progress),
            Some(ctx.cancellation_token),
        )
        .map(|_| ())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.src)],
            Some(&self.dest_dir),
        ))
    }
}

/// 連番パートを 1 本のファイルへ結合するジョブ（#868）。[`SplitFileJob`] の逆。
pub struct JoinFilesJob {
    /// 選択されたパートの実名。フラット id の FS ではパスから復元できないため選択時の値を
    /// 運ぶ（#467 と同じ理由）。途中のパートでもよく、結合は常に `.001` から始まる。
    pub selected_part: String,
    pub fs: Arc<dyn FileSystem>,
    pub dest_dir: PathBuf,
    /// 出力ファイル名（通常は `.NNN` を剥がした元の名前）。
    pub out_name: String,
}

impl FileJob for JoinFilesJob {
    fn op_type(&self) -> usize {
        file_op::JOIN_FILES
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        crate::application::file_split::join_files(
            self.fs.as_ref(),
            &self.selected_part,
            &self.dest_dir,
            &self.out_name,
            Some(ctx.progress),
            Some(ctx.cancellation_token),
        )
        .map(|_| ())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let out = crate::domain::fs_boundary_path::join_child(&self.dest_dir, &self.out_name);
        Some(OperationSubjects::new(
            [SubjectItem::of(self.out_name.clone(), &out)],
            Some(&self.dest_dir),
        ))
    }
}

/// 複数対象のタイムスタンプを一括変更するジョブ（#939）。
///
/// 各 `(パス, FileTimestamps)` の `Some` の種別のみ設定し、`None` は据え置く。forward は全 entries
/// が同一の日時（ダイアログで指定した一様値）を持ち、Undo は項目ごとの旧値を持つ。ジョブ側は
/// どちらも「指定された値を書く」だけなので対称に扱える。
///
/// 失敗した項目は飛ばして続行し、集計して返す（#2672）。Undo は適用できた分だけ。
/// 接続そのものを失ったら残りは試さず、変更できなかった項目に含める。
pub struct UpdateTimestampsJob {
    pub entries: Vec<(PathBuf, FileTimestamps)>,
    /// `entries` と同じ並びの表示名。クラウドのフラット ID パスでは `file_name` が ID になるので
    /// 投入側が運ぶ。添字が範囲外なら `path_display_name` へ落とす。
    pub names: Vec<String>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for UpdateTimestampsJob {
    fn op_type(&self) -> usize {
        file_op::UPDATE_TIMESTAMPS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        // 書き込みバッチ（#1477）。始められなければ何も書かずに返す（commit も呼ばない）。
        w.begin_write_batch()?;
        let total = self.entries.len();
        let mut applied: Vec<PathBuf> = Vec::new();
        let mut applied_names: Vec<String> = Vec::new();
        let mut failures: Vec<(String, AppError)> = Vec::new();
        let mut untried: Vec<String> = Vec::new();
        let mut cancelled = false;
        let name_of = |i: usize, path: &std::path::Path| {
            self.names
                .get(i)
                .cloned()
                .unwrap_or_else(|| path_display_name(path))
        };
        for (i, (path, ts)) in self.entries.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            // 進捗も失敗通知と同じ表示名で出す（フラット ID のクラウドでは file_name が ID）（#2674）。
            report_named_item_progress(ctx, total, i, name_of(i, path));
            match w.update_timestamps(path, ts.created, ts.modified, ts.accessed, self.hwnd) {
                Ok(()) => {
                    applied.push(path.clone());
                    applied_names.push(name_of(i, path));
                }
                Err(e) => {
                    let lost = crate::domain::connection_provider::is_connection_lost(&e);
                    failures.push((name_of(i, path), e));
                    if lost {
                        // 接続そのものを失った。残りを 1 件ずつ再接続・再認証させない。
                        untried = self
                            .entries
                            .iter()
                            .enumerate()
                            .skip(i + 1)
                            .map(|(j, (p, _))| name_of(j, p))
                            .collect();
                        break;
                    }
                }
            }
        }
        // 書き込みバッチの確定（#1477）。キャンセル・接続喪失で打ち切った場合も呼ぶ。失敗したら
        // 仮置きは 1 件も確定していない——`AppError` は `Clone` でないので、成功扱いだった
        // 最初の 1 件に `ce` を載せ、残りは名前だけ `untried`（変更できなかった項目）へ移す。
        if let Err(ce) = w.commit_write_batch()
            && !applied.is_empty()
        {
            let mut names = std::mem::take(&mut applied_names).into_iter();
            if let Some(first) = names.next() {
                failures.push((first, ce));
            }
            untried.extend(names);
            applied.clear();
        }
        write_applied_subset(ctx, applied, failures.is_empty() && !cancelled);
        bulk_change_result(
            self.entries.len() == 1,
            failures,
            untried,
            cancelled,
            |names, cause, mixed| AppError::TimestampsNotChanged {
                names,
                cause,
                mixed,
            },
        )
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, (path, _))| match self.names.get(i) {
                Some(name) => SubjectItem::of(name.clone(), path),
                None => SubjectItem::named_by_path(path),
            });
        Some(OperationSubjects::new(items, None))
    }
}

// ─── RoleResolveJob (Concurrent レーン) ───────────────────────────────────
// ListView / TreeView の可視範囲ロール（アイコン等）を非同期に解決する。
// 結果は専用の `RoleResolvedNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, ViewId};

/// 可視範囲ロール解決ジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// `resolver` でロール値を解決し、`role_notifier` 経由で UI スレッドへ結果を渡す。
pub struct RoleResolveJob {
    pub view_id: ViewId,
    pub item: RoleItem,
    pub kind: RoleKind,
    pub resolver: Arc<dyn RoleResolver>,
    pub role_notifier: Arc<dyn super::RoleResolvedNotifier>,
}

impl FileJob for RoleResolveJob {
    fn op_type(&self) -> usize {
        file_op::ROLE_RESOLVE
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前にキャンセル確認。スクロールで範囲外に出た要求を中断するため。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        if let Ok(value) =
            self.resolver
                .resolve_cancellable(&self.item, self.kind, ctx.cancellation_token)
        {
            // 解決後の二度目のキャンセル確認。長時間処理（PIDL 解決等）の後に
            // スクロールで範囲外になった結果を捨てる。
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                return Ok(());
            }
            self.role_notifier
                .notify_role_resolved(super::RoleResolvedPayload {
                    // 自身の JobId を載せる。二度目のキャンセル確認をすり抜けた通知が、同じキーで
                    // 投入し直された**別の**ジョブの結果として扱われないようにする（#883）。
                    job_id: ctx.job_id,
                    view_id: self.view_id,
                    index: self.item.index,
                    kind: self.kind,
                    value,
                });
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── MetadataScanJob (Concurrent レーン) ─────────────────────────────────
// ソート指定にメタデータロールが含まれるとき、表示中フォルダーの未走査ファイルを全件読む（#1385）。
// 可視範囲だけの解決（`RoleResolveJob`）では画面外の値が無く並べられないため。結果は項目ごとに
// 配らず、**完了時に 1 回だけ**専用の `MetadataScanNotifier` 経由で UI へ送る。

/// メタデータ走査の 1 対象。
#[derive(Clone, Debug)]
pub struct MetadataScanTarget {
    /// 一覧モデルの安定 ID（source index）。
    pub stable_id: usize,
    pub item: RoleItem,
    /// 投入時点のモデル上の更新日時。結果に写して返し、適用時の陳腐化判定に使う。
    pub modified: Option<std::time::SystemTime>,
    /// 投入時点の項目のパス（`FileItem.path`）。結果に写して返し、適用時のリネーム判定に使う。
    pub source_path: std::path::PathBuf,
}

/// メタデータ全件走査ジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// 各対象を `resolver` で `RoleKind::Metadata` として解決し、**項目ごとにキャンセルを確認**する。
/// 解決に失敗した項目も「値なし」として結果に含める（含めないと未走査のまま残り、完了のたびに
/// 再走査が投入され続ける）。キャンセルされたら何も通知しない。
pub struct MetadataScanJob {
    pub view_id: ViewId,
    pub targets: Vec<MetadataScanTarget>,
    pub resolver: Arc<dyn RoleResolver>,
    pub notifier: Arc<dyn super::MetadataScanNotifier>,
}

impl FileJob for MetadataScanJob {
    fn op_type(&self) -> usize {
        file_op::METADATA_SCAN
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let cancelled = || {
            ctx.cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        let mut results = Vec::with_capacity(self.targets.len());
        for target in &self.targets {
            if cancelled() {
                return Ok(());
            }
            let metadata = match self.resolver.resolve(&target.item, RoleKind::Metadata) {
                Ok(crate::application::roles_updater::RoleValue::Metadata(value)) => value,
                _ => None,
            };
            results.push(super::MetadataScanResult {
                stable_id: target.stable_id,
                modified: target.modified,
                source_path: target.source_path.clone(),
                metadata,
            });
        }
        // 最後の項目の解決中に取り消された結果も捨てる。
        if cancelled() {
            return Ok(());
        }
        self.notifier
            .notify_metadata_scanned(super::MetadataScanCompletion {
                job_id: ctx.job_id,
                view_id: self.view_id,
                results,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── SortJob (Concurrent レーン) ──────────────────────────────────────────
// 列ヘッダー再ソートの並べ替えを JobManager の Concurrent レーンで実行する（#540 Phase 2b 経路B）。
// 重い `order.sort_by(key_cmp)` を UI スレッドから外す。結果（新しい表示順）は execute の戻り値では
// 運べないため、専用の `SortDoneNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::item_model::{SortSnapshot, SortSpec};

/// 背景ソートジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// `snapshot`（モデルのキー＋表示順スナップショット）を `spec`（主キー + 副キー）で整列し、
/// `sort_notifier` 経由で UI スレッドへ新しい表示順を渡す。
pub struct SortJob {
    pub view_id: ViewId,
    pub generation: u64,
    pub snapshot: SortSnapshot,
    pub spec: SortSpec,
    pub sort_notifier: Arc<dyn super::SortDoneNotifier>,
}

impl FileJob for SortJob {
    fn op_type(&self) -> usize {
        file_op::SORT
    }

    /// 進捗ダイアログを伴わない読み取り系（並べ替え計算）なので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前にキャンセル確認。再クリック等で上書きされた古いソートを中断するため。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        // 重いソートはここ（ワーカースレッド）で実行する。
        let order = self.snapshot.sorted_order(self.spec);
        // 算出後の二度目のキャンセル確認。長い並べ替えの後に上書きされた結果を捨てる。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        self.sort_notifier
            .notify_sort_done(super::SortDoneCompletion {
                job_id: ctx.job_id,
                view_id: self.view_id,
                generation: self.generation,
                spec: self.spec,
                order,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── PreviewJob (Concurrent レーン) ───────────────────────────────────────
// 選択ファイルのプレビュー内容（画像/テキスト/ハンドラー/メタ）を非同期に生成する（#795）。
// 結果は専用の `PreviewReadyNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::preview::{PreviewRequest, PreviewResolver, PreviewTarget};

/// プレビュー生成ジョブ。Concurrent レーンで `thread::spawn` 実行される（各スレッドは
/// `ComScope` で STA COM 初期化済みのため WIC を利用できる）。
///
/// `resolver` で内容を解決し、`preview_notifier` 経由で UI スレッドへ結果を渡す。`RoleResolveJob`
/// と同様に resolve の前後でキャンセルを確認し、選択が移動した後の結果を捨てる。
pub struct PreviewJob {
    pub target: PreviewTarget,
    pub request: PreviewRequest,
    pub resolver: Arc<dyn PreviewResolver>,
    pub preview_notifier: Arc<dyn super::PreviewReadyNotifier>,
}

impl FileJob for PreviewJob {
    fn op_type(&self) -> usize {
        file_op::PREVIEW
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前にキャンセル確認。選択変更で上書きされた古い要求を中断するため。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        // 解決（読み取り/デコード）はここ（ワーカースレッド）で行い UI をブロックしない。失敗時は
        // メタ表示フォールバックへ落とし、UI に「クラッシュせず何か表示する」を保証する（#795 受け入れ条件）。
        // 書庫が鍵を要求した／預かっている鍵が拒否された場合だけは、理由を運んで UI に鍵の
        // 導線（表示メニュー「書庫のパスワードを入力」）を案内させる（#2177）。それ以外は従来
        // どおり `DecodeFailed` へ潰す。
        let result = self.resolver.resolve(&self.request).unwrap_or_else(|err| {
            let reason = match err.root_cause() {
                AppError::ArchivePasswordRequired(name) => {
                    crate::application::preview::MetaReason::ArchivePasswordRequired {
                        archive: name.clone(),
                    }
                }
                AppError::ArchivePasswordIncorrect(name) => {
                    crate::application::preview::MetaReason::ArchivePasswordIncorrect {
                        archive: name.clone(),
                    }
                }
                _ => crate::application::preview::MetaReason::DecodeFailed,
            };
            crate::application::preview::PreviewResult::Meta(
                crate::application::preview::PreviewMeta::from_request(&self.request, reason),
            )
        });
        // 解決後の二度目のキャンセル確認。長い読み取り/デコードの後に選択が移動した結果を捨てる。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        self.preview_notifier
            .notify_preview_ready(super::PreviewReadyPayload {
                job_id: ctx.job_id,
                target: self.target,
                result,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── InfoMetadataJob (Concurrent レーン) ──────────────────────────────────
// 詳細タブ（#1507）が映すカーソル行 1 件のメタデータ（撮影日時・画像サイズ等）を非同期に読む。
// 値の読み取りは列表示と同じ `RoleResolver`（`RoleKind::Metadata`）に任せる。

/// 詳細タブのメタデータ読み取りジョブ。Concurrent レーンで `thread::spawn` 実行される（各スレッドは
/// `ComScope` で STA COM 初期化済みのため、プロパティシステムを利用できる）。
///
/// `PreviewJob` と同様に解決の前後でキャンセルを確認し、選択が移動した後の結果を捨てる。
/// 解決に失敗した場合も「値なし」で通知する（通知しないと詳細が読み込み前のまま残り、再投入の
/// 判断材料も無くなる）。
pub struct InfoMetadataJob {
    pub target: PreviewTarget,
    pub item: RoleItem,
    pub resolver: Arc<dyn RoleResolver>,
    pub notifier: Arc<dyn super::InfoMetadataNotifier>,
}

impl FileJob for InfoMetadataJob {
    fn op_type(&self) -> usize {
        file_op::INFO_METADATA
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let cancelled = || {
            ctx.cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        if cancelled() {
            return Ok(());
        }
        let metadata = match self.resolver.resolve(&self.item, RoleKind::Metadata) {
            Ok(crate::application::roles_updater::RoleValue::Metadata(value)) => {
                value.map(|m| (*m).clone())
            }
            _ => None,
        };
        // 読み取り後の二度目のキャンセル確認。
        if cancelled() {
            return Ok(());
        }
        self.notifier
            .notify_info_metadata(super::InfoMetadataPayload {
                job_id: ctx.job_id,
                target: self.target,
                metadata,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── ShortcutResolveJob (Concurrent レーン) ───────────────────────────────
// リンクファイル（`.lnk` / `.url`）の参照先を非同期に解決する（#1054 / #1055 / #1062）。結果は
// 専用の `ShortcutResolvedNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::navigator::CloudFileSystems;
use crate::domain::shortcut::{LinkKind, ShortcutResolver, ShortcutTarget};

/// 「どのリンクファイルを、どこから解決するか」（#1054 / #1055 / #1062）。
///
/// 完了通知の陳腐化判定に使う投入元の識別子（`pane_index` / `view_id`）も併せて運ぶ。
#[derive(Clone)]
pub struct ShortcutResolveRequest {
    pub pane_index: usize,
    /// 投入元のタブ。受信側が現在の active tab と照合して陳腐化を判定する。
    pub view_id: crate::application::roles_updater::ViewId,
    pub link_path: PathBuf,
    /// 表示名。従来経路へフォールバックするとき Office URI / ブラウザー URL の振り分けに要る
    /// （パスが不透明 ID の FS では `link_path` から実名を復元できない）。
    pub link_name: String,
    /// 何を解決するか。リンクファイルなら投入側が判定した種類（ここで拡張子を見直さないのは、
    /// パスが不透明 ID の FS（Google Drive / Box）で判定が食い違わないようにするため、#1062）。
    pub subject: LinkSubject,
    /// リンクファイルが**置かれている** FS（＝投入元ペインの FS、#1062）。シェルへパスを
    /// 渡せる FS かどうかで、解決の入口（`resolve` / `resolve_remote`）が決まる。
    pub source_fs: Arc<dyn FileSystem>,
}

/// 解決の対象（#2879）。リンクファイル（`.lnk` / `.url`）とシンボリックリンクは読み方が根本から
/// 違う——前者は**中身**を読んで参照先を取り出し、後者はサーバーにリンクを**たどらせて**種別を見る。
#[derive(Clone)]
pub enum LinkSubject {
    /// リンクファイル。`ShortcutResolver` が読む。
    File(LinkKind),
    /// シェルへパスを渡せない FS（SFTP / FTP）上のシンボリックリンクの行（#2879）。行そのものを
    /// 運ぶのは、参照先がフォルダーだったとき UI 側が**フォルダー行と同じ入口**
    /// （`open_directory_listing_item`）へ流すため——行き先の導出（検索結果・横断集約一覧の規則）は
    /// そこが持つ。
    Symlink(crate::domain::FileItem),
}

/// リンクファイル（`.lnk` / `.url`）とシンボリックリンク（#2879）の参照先解決ジョブ。シンボリック
/// リンクは [`ShortcutResolver`] を使わず、置き場所の FS にたどらせる（[`LinkSubject`]）。
/// Concurrent レーンで `thread::spawn` 実行される（各スレッドは `ComScope` で STA COM 初期化済みのため `IShellLinkW` を利用できる）。
///
/// UI スレッドから外す理由は解決が**止まりうる**こと。`IShellLinkW::Resolve` の追跡・参照先の
/// 実体確認（`std::fs::metadata`）・`.url` の読み取り・クラウドへの `get_item()` はいずれも
/// ネットワーク I/O を伴い、応答しない共有やサーバーではタイムアウトまで戻らない。
pub struct ShortcutResolveJob {
    /// 何を・どこから解決するか（投入元の識別子を含む）。
    pub request: ShortcutResolveRequest,
    pub resolver: Arc<dyn ShortcutResolver>,
    /// `.url` のリンク先の種別を確かめ、ファイルなら開く URI を引くためのクラウド FS 保管庫
    /// （#1055 / #1063）。全ペイン/タブと共有する `Arc`。未ログイン等でスロットが空なら
    /// 確認できないので、候補はそのまま扱わず従来経路（ブラウザー）へ落とす。
    pub cloud_fs: Arc<CloudFileSystems>,
    pub shortcut_notifier: Arc<dyn super::ShortcutResolvedNotifier>,
}

impl ShortcutResolveJob {
    /// リンクファイルの参照先を、**置き場所の FS に合わせた入口**で解決する（#1062）。
    /// シンボリックリンク（#2879）は解決器を通さず [`resolve_symlink`](Self::resolve_symlink) へ。
    ///
    /// 分岐の述語は `as_shell_actionable()` で、「開く」の振り分け
    /// （`FileExecuteController::open_file_item`）と**同じもの**を使う。シェルへパスを渡せる FS
    /// （ローカル／シェル名前空間／検索結果）はそのまま `IPersistFile::Load` へ渡せるが、
    /// クラウド／WebDAV／FTP／SFTP／アーカイブは渡せないので、`open_read()` で一時ファイルへ
    /// 落としてから解決する。ここだけ別の述語（例: パスの見た目）で判定すると、片方の経路が
    /// 黙って空振りする。
    fn resolve_target(&self) -> ShortcutTarget {
        let req = &self.request;
        let kind = match &req.subject {
            LinkSubject::File(kind) => *kind,
            LinkSubject::Symlink(_) => {
                return Self::resolve_symlink(req.source_fs.as_ref(), &req.link_path);
            }
        };
        if req.source_fs.as_shell_actionable().is_some() {
            self.resolver.resolve(&req.link_path)
        } else {
            self.resolver
                .resolve_remote(req.source_fs.as_ref(), &req.link_path, kind)
        }
    }

    /// シンボリックリンクの参照先の種別を、置き場所の FS に**リンクをたどらせて**決める（#2879）。
    ///
    /// SFTP の `get_item` は `SSH_FXP_STAT`（＝たどる）なので、参照先がフォルダーなら `Directory`、
    /// 参照先が無ければ `PathNotFound` が返る。たどらない FS（FTP の `stat` は親の LIST から引く）は
    /// `Symlink` のまま返すので、種別を決められず `Unresolved`（＝従来のファイル経路）へ落とす。
    ///
    /// 「無い」以外の失敗を `Unresolved` へ落とさないのは、ファイル経路の「開けません」の通知が
    /// フォルダーへのリンクには誤りだから。リンク名を添えた通知にする。
    ///
    /// FTP も投入はされる（シェル能力の有無しか見ないので、たどるかどうかは投入前に分からない）。
    /// 照会（親の LIST）が成功すれば `Symlink` で従来経路へ戻るが、失敗すればここで SFTP と同じく
    /// リンク名つきの通知になる——照会が失敗している以上、ファイル経路へ進んでも開けない。
    fn resolve_symlink(fs: &dyn FileSystem, link_path: &std::path::Path) -> ShortcutTarget {
        match fs.get_item(link_path) {
            Ok(item) => match item.file_type {
                crate::domain::FileType::Directory => ShortcutTarget::LinkedDirectory,
                crate::domain::FileType::Symlink => ShortcutTarget::Unresolved,
                _ => ShortcutTarget::File,
            },
            Err(AppError::PathNotFound(_)) => ShortcutTarget::BrokenLink,
            Err(error) => {
                log::warn!("symbolic link target check failed for {link_path:?}: {error}");
                ShortcutTarget::UnreadableLink
            }
        }
    }

    /// `.url` の解決が返した**候補**のクラウドロケーションを、実体で確定させる
    /// （#1055 / #1063）。
    ///
    /// `cloud_location_for_url()` は URL の構文だけを見ており、正規 URL については
    /// フォルダーかファイルかを決められない（拡張子で推測すると `README` のような拡張子なし
    /// ファイルをフォルダーと誤判定し、遷移して列挙エラーになる）。ここでリンク先の FS へ
    /// `get_item()` を投げ、種別ごとに行き先を確定させる:
    ///
    /// - ディレクトリ → [`ShortcutTarget::Location`]（ペイン内で遷移する）
    /// - ファイル → [`ShortcutTarget::CloudFile`]（外部で開く URI まで組み立てる、#1063）
    ///
    /// **ファイルの URI 組み立てをここで済ませる**のは、個人用 OneDrive の `document_url()` が
    /// CID 解決の API 往復を伴い UI スレッドで呼べないため。振り分けそのものは
    /// [`web_open_uri`](crate::application::web_open::web_open_uri) に集約してあり、ペイン内で
    /// 同じファイルを開いたときと同一の結果になる（経路によって挙動が食い違わない）。
    ///
    /// 確認できない場合（FS 未投入＝未ログイン／項目が無い／API エラー／URL を引けない）は
    /// [`ShortcutTarget::Unresolved`] へ落とし、呼び出し側が `.url` 自体をシェルへ委譲する
    /// （＝ブラウザーで開く）。無反応にはしない。
    ///
    /// 共有リンクは `get_item()` で引けない（Graph の共有リンク API は別経路）ため確認を
    /// 飛ばす。共有リンクは URL の種別マーカー（`/:f:/`）で既に判別済み。
    fn confirm_cloud_target(&self, target: ShortcutTarget) -> ShortcutTarget {
        let ShortcutTarget::Location(vpath) = target else {
            return target;
        };
        let url = match &vpath {
            VirtualPath::SharePoint { url }
            | VirtualPath::OneDrive { url }
            | VirtualPath::Dropbox { url } => url.clone(),
            _ => return ShortcutTarget::Unresolved,
        };
        if VirtualPath::is_sharepoint_sharing_url(&url) {
            return ShortcutTarget::Location(vpath);
        }
        let Some(fs) = vpath
            .service_type()
            .and_then(|service| self.cloud_fs.fs_for_service(service))
        else {
            return ShortcutTarget::Unresolved;
        };
        let fs_path = vpath.to_fs_path();
        match fs.get_item(&fs_path) {
            Ok(item) if item.file_type.is_dir() => ShortcutTarget::Location(vpath),
            Ok(item) => Self::cloud_file_target(fs.as_ref(), &fs_path, &item.name, vpath),
            Err(error) => {
                log::debug!("`.url` link target check failed for {url}: {error}");
                ShortcutTarget::Unresolved
            }
        }
    }

    /// リンク先のクラウド上のファイルを、外部で開く URI つきの [`ShortcutTarget::CloudFile`]
    /// にする（#1063）。
    ///
    /// Web URL 能力を持たない FS（将来の追加や差し替えで起こりうる）や URL を引けない項目は
    /// [`ShortcutTarget::Unresolved`] へ落とし、`.url` 自体をシェルへ委譲する。
    fn cloud_file_target(
        fs: &dyn crate::domain::file_system::FileSystem,
        fs_path: &std::path::Path,
        name: &str,
        vpath: VirtualPath,
    ) -> ShortcutTarget {
        let Some(web_fs) = fs.as_web_openable() else {
            return ShortcutTarget::Unresolved;
        };
        match crate::application::web_open::web_open_uri(web_fs, fs_path, name) {
            Ok(uri) => ShortcutTarget::CloudFile {
                location: vpath,
                uri,
            },
            Err(error) => {
                log::debug!("`.url` link target has no open URI for {name}: {error}");
                ShortcutTarget::Unresolved
            }
        }
    }
}

impl FileJob for ShortcutResolveJob {
    fn op_type(&self) -> usize {
        file_op::RESOLVE_SHORTCUT
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前のキャンセル確認。投入後に別の場所へ移った要求を走らせない。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        // `.url` の候補は URL の構文だけで選ばれているので、リンク先の実体で確定させる。
        let target = self.confirm_cloud_target(self.resolve_target());
        // 解決後の二度目の確認。応答しない参照先で長く待った後の結果は、その間にユーザーが
        // 移動していれば捨てる（通知すると意図しない遷移やトーストになる）。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        self.shortcut_notifier
            .notify_shortcut_resolved(super::ShortcutResolvedPayload {
                job_id: ctx.job_id,
                pane_index: self.request.pane_index,
                view_id: self.request.view_id,
                link_path: self.request.link_path.clone(),
                link_name: self.request.link_name.clone(),
                symlink_item: match &self.request.subject {
                    LinkSubject::Symlink(item) => Some(item.clone()),
                    LinkSubject::File(_) => None,
                },
                target,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── ListDirectoryJob (Concurrent レーン) ─────────────────────────────────
// list view のディレクトリ列挙を JobManager の Concurrent レーンで実行する。
// 結果データ (Vec<FileItem>) は execute の戻り値では運べないため、専用の
// `ListDirectoryNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::navigator::Navigator;

/// list view のディレクトリ列挙ジョブ。Concurrent レーンで `thread::spawn` 実行される。
pub struct ListDirectoryJob {
    pub req: crate::application::navigator::NavigationRequest,
    pub pane_index: usize,
    pub list_notifier: Arc<dyn super::ListDirectoryNotifier>,
}

impl FileJob for ListDirectoryJob {
    fn op_type(&self) -> usize {
        file_op::LIST_DIR
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前にキャンセルトークンを確認しつつ、スキャン自体にもトークンを渡して
        // バッチ境界での中途キャンセルを効かせる（巨大ディレクトリのスキャンが
        // ナビ切替後に数百件以内で停止する）。完了後の load は、列挙完了後に
        // 古いナビゲーション要求として捨てるケースを拾う。
        let cancelled_before = ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed);
        let result = if cancelled_before {
            Err(AppError::OperationCancelled)
        } else {
            // 各バッチ到着ごとに AppMessage::ListDirPartial を UI へ送り、巨大ディレクトリでも
            // 全件スキャン完了を待たずに行を逐次表示する (#533)。確定は notify_list_complete。
            let on_batch =
                |items: Vec<FileItem>, nav: Option<crate::application::navigator::NavCommit>| {
                    self.list_notifier
                        .notify_list_partial(super::ListDirPartial {
                            job_id: ctx.job_id,
                            pane_index: self.pane_index,
                            items,
                            nav,
                        });
                };
            match Navigator::list_for_request(
                &self.req,
                Some(ctx.cancellation_token),
                Some(&on_batch),
            ) {
                Ok(prep) => {
                    if ctx
                        .cancellation_token
                        .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        Err(AppError::OperationCancelled)
                    } else {
                        Ok(prep)
                    }
                }
                Err(e) => Err(e),
            }
        };

        // 完了通知は成功・失敗・キャンセルのいずれでも必ず 1 回送る。受信側 (UI スレッド) で
        // `Box::from_raw` による回収・JobId 一致タブ照合・stale 破棄を行う。
        self.list_notifier
            .notify_list_complete(super::ListDirCompletion {
                job_id: ctx.job_id,
                pane_index: self.pane_index,
                path: self.req.path.clone(),
                result,
            });

        // `run_job` の汎用 `notify_complete` は UI 側で `op_type == LIST_DIR` を早期 return
        // するため、ここでは常に `Ok(())` を返して成功扱いとしてよい。
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── TreeExpansionJob (Concurrent レーン) ────────────────────────────────
// tree view の子要素展開を JobManager の Concurrent レーンで実行する。
// 結果データ (Vec<FileItem>) は execute の戻り値では運べないため、専用の
// `TreeExpansionNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。
//
// `producer` をクロージャとして受け取ることで、標準的なディレクトリ列挙
// (fs.list_directory + filter + sort) と、OneDrive ルート等のカスタム展開
// (OAuth API + ラベル動的構築) の両方を同じジョブ型で扱える。

use crate::domain::file_system::FileItem;

/// tree view 子要素展開ジョブが Concurrent ワーカースレッドで呼び出すクロージャ型。
///
/// 引数の `&AtomicBool` はキャンセルトークン。長時間処理の途中で
/// `load(Relaxed)` を覗いて早期中断できる（現状の呼び出し元では未使用、
/// `execute` 側で前後チェックのみ行う）。
pub type TreeExpansionProducer =
    Box<dyn FnOnce(&std::sync::atomic::AtomicBool) -> Result<Vec<FileItem>, AppError> + Send>;

/// 子フォルダー列挙ジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// 宛先はツリーのノードとパンくずのフライアウト（#825）の 2 通りで、
/// [`ExpansionTarget`](super::ExpansionTarget) が運ぶ。列挙そのものは同一。
pub struct TreeExpansionJob {
    pub target: super::ExpansionTarget,
    // `&self` でしか呼べない `execute` の中で FnOnce を消費するため、Mutex+Option で take する。
    producer: std::sync::Mutex<Option<TreeExpansionProducer>>,
    pub tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
}

impl TreeExpansionJob {
    /// 標準的なディレクトリ展開: `fs.list_directory()` → `is_dir()`（+ 可視性）フィルター →
    /// 名前順ソート。リストペインと同じ列挙フィルタ（#835 隠し属性 + #1457 常時非表示パターン）
    /// に合わせて対象外ディレクトリを除外する。呼び出し側が親フォルダーの解決済み値を渡す。
    pub fn new_for_directory(
        fs: Arc<dyn FileSystem>,
        path: PathBuf,
        target: super::ExpansionTarget,
        tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
        visibility: crate::application::visibility_filter::VisibilityFilter,
    ) -> Self {
        Self::new_custom(
            target,
            Box::new(move |_token| {
                let items = crate::domain::file_system::collect_directory(fs.as_ref(), &path)?;
                let mut dirs: Vec<FileItem> = items
                    .into_iter()
                    .filter(|i| i.file_type.is_dir() && visibility.admits(i))
                    .collect();
                dirs.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(dirs)
            }),
            tree_notifier,
        )
    }

    /// カスタム展開: `producer` クロージャが任意ロジックで `Vec<FileItem>` を組み立てる。
    /// OneDrive ルート展開（OAuth API + ラベル動的構築）等で使用する。
    pub fn new_custom(
        target: super::ExpansionTarget,
        producer: TreeExpansionProducer,
        tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
    ) -> Self {
        Self {
            target,
            producer: std::sync::Mutex::new(Some(producer)),
            tree_notifier,
        }
    }
}

impl FileJob for TreeExpansionJob {
    fn op_type(&self) -> usize {
        file_op::TREE_EXPAND
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前/直後にキャンセルトークンを確認する。producer 内のロジックは同期 API なので
        // 途中での中断はできないが、(1) spawn 直後の早期キャンセルと (2) 長時間 I/O 完了後に
        // 折りたたみ等で古い展開要求として捨てる、の 2 ケースを拾える。
        let cancelled_before = ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed);
        let result: Result<Vec<FileItem>, AppError> = if cancelled_before {
            Err(AppError::OperationCancelled)
        } else {
            let producer = self.producer.lock().ok().and_then(|mut g| g.take());
            match producer {
                Some(p) => match p(ctx.cancellation_token) {
                    Ok(items) => {
                        if ctx
                            .cancellation_token
                            .load(std::sync::atomic::Ordering::Relaxed)
                        {
                            Err(AppError::OperationCancelled)
                        } else {
                            Ok(items)
                        }
                    }
                    Err(e) => Err(e),
                },
                None => Err(AppError::Io(std::io::Error::other(
                    "TreeExpansionJob producer already consumed",
                ))),
            }
        };

        // 完了通知は成功・失敗・キャンセルのいずれでも必ず 1 回送る。受信側 (UI スレッド) で
        // `Box::from_raw` による回収・`target` による宛先の振り分け・`completion.job_id` と
        // 宛先側の in-flight 記録の照合・不一致時の payload 破棄を行う。
        self.tree_notifier
            .notify_tree_expansion_complete(super::TreeExpansionCompletion {
                job_id: ctx.job_id,
                target: self.target,
                result,
            });

        // `run_job` の汎用 `notify_complete` は UI 側で `op_type == TREE_EXPAND` を早期 return
        // するため、ここでは常に `Ok(())` を返して成功扱いとしてよい。
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── ApplyViewPropsJob (Concurrent レーン) ────────────────────────────────
// 開始フォルダー以下のサブツリーを再帰的に走査し、各子孫フォルダーの正規 URL
// （`folder_views` のキー）を収集する（Dolphin `ApplyViewPropsJob` 相当・#485）。
//
// ビュー設定（`ViewProperties`）の実際の書き込みは UI スレッドで行う（config は
// ロックを持たず UI スレッド単独書き込みが不変条件のため）。本ジョブは走査＝キー収集に
// 徹し、UI スレッドと共有する `collected`（`Arc<Mutex<Vec<String>>>`）へ積む。完了後に
// UI スレッドがこれを読み出してスナップショットを一括適用する。
//
// 進捗は汎用 `progress` コールバックでフォルダー数として通知し、キャンセルはディレクトリ
// 境界およびバッチ境界（`list_directory` にトークンを渡す）で効く。reparse point
// （junction / symlink / mount point）は再帰しない（cycle・重複列挙の回避。search walk と同方針）。

use crate::domain::virtual_path::VirtualPath;

/// サブツリー一括適用の走査ジョブ。Concurrent レーンで `thread::spawn` 実行される。
pub struct ApplyViewPropsJob {
    /// 走査の起点フォルダー。
    pub start: VirtualPath,
    /// 起点と同一スキームの FileSystem。サブツリー全体を同一 FS で列挙する
    /// （アーカイブ侵入は除外するのでスキームは一定）。
    pub fs: Arc<dyn FileSystem>,
    /// 収集した子孫フォルダーの正規 URL。UI スレッドが完了時に読み出して config へ適用する。
    pub collected: Arc<std::sync::Mutex<Vec<String>>>,
}

impl ApplyViewPropsJob {
    /// `dir` 配下を深さ優先で走査し、子孫フォルダーの正規 URL を `collected` へ積む。
    /// 起点自身（`is_root`）の列挙エラーは呼び出し元へ伝播し、配下のエラー（アクセス拒否等）は
    /// スキップして走査を続ける。
    fn walk(&self, dir: &VirtualPath, ctx: &JobContext, is_root: bool) -> Result<(), AppError> {
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = crate::domain::file_system::VecSink::default();
        match self
            .fs
            .list_directory(&dir.to_fs_path(), &mut sink, Some(ctx.cancellation_token))
        {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // 起点自身が読めない場合はジョブ失敗として伝播（0 件と区別）。
            Err(e) if is_root => return Err(e),
            // 配下の列挙エラーはスキップして続行する。
            Err(_) => return Ok(()),
        }

        for item in sink.items {
            if item.file_type == crate::domain::file_system::FileType::ParentDir
                || !item.file_type.is_dir()
            {
                continue;
            }
            // reparse point（directory junction / symlink / volume mount point）は再帰しない。
            // LocalFileSystem は junction も Directory として返すため、属性で弾かないと
            // junction cycle（例: C:\Users\...\Application Data）へ入り無限走査になる。
            if item.is_reparse_point() {
                continue;
            }
            // 子 VirtualPath はダブルクリック・ナビゲートと同一導出（キー整合の単一ソース）。
            let child = dir.child_for_listing_item(&item.path.to_string_lossy(), &item.name);
            // ファイルシステムでない Shell 名前空間（PC・ネットワーク・コントロールパネル）へは
            // 降りない（#2298）。起点の判定（`supports_apply_view_props`）は起点しか見ないが、
            // FS ビットの立つ `shell:Desktop` の直下には PC 等が並び、PC から全ドライブを走査する
            // （2026-09-27 実測）。
            if let VirtualPath::Shell(parsing_name) = &child
                && !crate::infrastructure::shell_filesystem::shell_location_is_filesystem(
                    parsing_name,
                )
            {
                continue;
            }
            let count = {
                let mut guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
                guard.push(child.to_canonical_url());
                guard.len()
            };
            // 総数は走査完了まで未知のため、単一ダイアログ（件数バー無し）を使い、進捗は
            // item_text にフォルダー数で見せる（total_items=1・processed_items>0 で reveal）。
            (ctx.progress)(ProgressInfo {
                total_items: 1,
                processed_items: count,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: crate::fl!("apply-viewprops-progress", count = count),
                byte_scope: ByteProgressScope::Item,
            });
            self.walk(&child, ctx, false)?;
        }
        Ok(())
    }
}

impl FileJob for ApplyViewPropsJob {
    fn op_type(&self) -> usize {
        file_op::APPLY_VIEW_PROPS
    }

    /// サブツリー走査は時間がかかり得るが読み取り主体（config 書き込みは UI スレッド）で、
    /// 他のファイル操作をブロックすべきでないため Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 収集結果（`collected`）は UI スレッドが完了通知後に読み出す。ここでは走査の
        // 成否（起点が読めたか・キャンセルされたか）だけを `Result` で返す。
        self.walk(&self.start, ctx, true)
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

use crate::application::folder_sync::{
    SyncCopy, SyncDirection, SyncPlan, SyncScan, classify_level, content_pairs, resolve_content,
};
use crate::domain::file_system::{NameEquivalence, VecSink};
use crate::domain::job_ui::NoopJobUiDelegate;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// 2 フォルダーを再帰的に突き合わせて差分を集める走査ジョブ（#940）。
///
/// 判定は [`classify_level`] に閉じており、ここは列挙と再帰だけを担う。集めた差分は
/// モード非依存で、ミラー / 更新の別はプレビュー側が [`SyncPlan::from_scan`] で決める。
pub struct SyncScanJob {
    /// 左（アクティブペイン）の起点。
    pub source_root: VirtualPath,
    /// 右（逆ペイン）の起点。
    pub target_root: VirtualPath,
    pub source_fs: Arc<dyn FileSystem>,
    pub target_fs: Arc<dyn FileSystem>,
    /// 収集先。UI スレッドが完了時に読み出してプレビューへ渡す。
    pub collected: Arc<Mutex<SyncScan>>,
    /// 更新日時を「同時刻」とみなす許容差（#1485）。比較マーク（#861）と同じ索引を通るので、
    /// **同じ 2 つのフォルダーを見比べたときの判定が両者で一致する**。
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// 同サイズのファイル組の内容まで比べる（#1383）。列挙の後に [`ContentCompareJob`] を
    /// 再利用して読み取り、結果を [`resolve_content`] で走査結果へ畳む。
    pub compare_content: bool,
}

impl SyncScanJob {
    fn walk(
        &self,
        source: &VirtualPath,
        target: &VirtualPath,
        prefix: &str,
        case: NameEquivalence,
        ctx: &JobContext,
        is_root: bool,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let (Some(source_items), Some(target_items)) = (
            self.list(&self.source_fs, source, ctx, is_root)?,
            self.list(&self.target_fs, target, ctx, is_root)?,
        ) else {
            return Ok(());
        };
        let out = classify_level(
            source,
            target,
            prefix,
            &source_items,
            &target_items,
            case,
            self.timestamp_tolerance,
            self.compare_content,
        );
        let found = {
            let mut guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
            guard.entries.extend(out.entries);
            guard.skipped_links += out.skipped_links;
            guard.entries.len()
        };
        // 総数は走査完了まで未知のため、単一ダイアログ（件数バー無し）で見つけた差分の件数を
        // 出す（`ApplyViewPropsJob` と同じ形。total_items=1・processed_items>0 で reveal）。
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: found.max(1),
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: crate::fl!("sync-scan-progress", count = found),
            byte_scope: ByteProgressScope::Item,
        });
        for (source_child, target_child, relative) in out.descend {
            self.walk(&source_child, &target_child, &relative, case, ctx, false)?;
        }
        Ok(())
    }

    /// 1 フォルダーを列挙する。
    ///
    /// 起点自身が読めないのはジョブの失敗（比較相手が無い）。配下が読めない場合は `None` を
    /// 返してその枝を飛ばす。片側だけ読めた状態で突き合わせると、読めなかった側が丸ごと
    /// 「相手に無い」に見え、ミラーがそのフォルダーを消しにかかるため、**両側が読めた枝しか
    /// 差分にしない**。
    ///
    /// 飛ばした枝は握りつぶさず [`SyncScan::unreadable`] に数える。その枝には何も起きない
    /// （コピーも削除もされない）が、プレビューはその分だけ不完全なので、件数を必ず提示して
    /// 「差分はありません」と誤解させないようにする。
    fn list(
        &self,
        fs: &Arc<dyn FileSystem>,
        dir: &VirtualPath,
        ctx: &JobContext,
        is_root: bool,
    ) -> Result<Option<Vec<FileItem>>, AppError> {
        let mut sink = VecSink::default();
        match fs.list_directory(&dir.to_fs_path(), &mut sink, Some(ctx.cancellation_token)) {
            Ok(()) => Ok(Some(sink.items)),
            Err(AppError::OperationCancelled) => Err(AppError::OperationCancelled),
            Err(e) if is_root => Err(e),
            Err(e) => {
                log::warn!("同期の走査で列挙に失敗（この枝は飛ばす）: {dir:?}: {e}");
                self.collected
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .unreadable += 1;
                Ok(None)
            }
        }
    }
}

impl FileJob for SyncScanJob {
    fn op_type(&self) -> usize {
        file_op::SYNC_SCAN
    }

    /// 走査は読み取りのみで、他のファイル操作をブロックすべきでない（`ApplyViewPropsJob`
    /// と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 名前照合の同一性規則は両側の FS 能力から決める（#970 / #861 と同じ規約）。
        let case = self
            .source_fs
            .name_equivalence()
            .stricter(self.target_fs.name_equivalence());
        self.walk(&self.source_root, &self.target_root, "", case, ctx, true)?;
        if !self.compare_content {
            return Ok(());
        }
        // 内容比較（#1383）。ロックは組の取り出しの間だけ持ち、読み取り中は離す。
        let pairs = {
            let guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
            content_pairs(&guard)
        };
        let result = if pairs.is_empty() {
            ContentCompareResult::default()
        } else {
            let out = Arc::new(Mutex::new(ContentCompareResult::default()));
            ContentCompareJob {
                pairs,
                own_fs: self.source_fs.clone(),
                other_fs: self.target_fs.clone(),
                collected: out.clone(),
            }
            .execute(ctx)?;
            let mut guard = out.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        let mut guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
        resolve_content(&mut guard, &result);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// 走査で確定した [`SyncPlan`] を実行するジョブ（#940）。
///
/// **Undo 情報（`transfer_undo`）は書かない。** 1 ジョブの中でコピーと削除が混在するため、
/// 逆操作を 1 つの Undo エントリで表せない（コピーを消して削除を戻す、を 1 手で正しくやる
/// 手段が無い）。恒久削除（#862）と同じく、呼び出し側も Undo 文脈を登録しない。ミラーの
/// 削除はごみ箱経由なので、そこからの復元で戻せる。
///
/// 行ごとの方向変更（#1383）で、右→左のコピー（[`SyncDirection::ToSource`]）も運ぶ。
pub struct SyncApplyJob {
    pub plan: SyncPlan,
    pub source_fs: Arc<dyn FileSystem>,
    pub target_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// 更新日時の許容差（#1485）。**承認済みの上書きには使わない**——事前承認のリゾルバは
    /// delegate へ尋ねないので刻む先が無い。使うのは
    /// [`copy_differences`](Self::copy_differences) の「想定外の衝突」側で、そこは実際に
    /// 上書き確認ダイアログが出る。走査（`SyncScanJob`）と同じ値を運ばないと、同じ 1 回の
    /// 同期のなかでプレビューとダイアログが別々の規則で「新しい」を決める。
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
}

impl SyncApplyJob {
    /// ミラーで右にしか無い項目をごみ箱へ送る。
    fn delete_extras(
        &self,
        ctx: &JobContext,
        progress: &(dyn Fn(ProgressInfo) + Send + Sync),
        done: &AtomicUsize,
    ) -> Result<(), AppError> {
        if self.plan.deletes.is_empty() {
            return Ok(());
        }
        let paths: Vec<PathBuf> = self
            .plan
            .deletes
            .iter()
            .map(|d| d.target.to_fs_path())
            .collect();
        let names: Vec<String> = self
            .plan
            .deletes
            .iter()
            .map(|d| d.target.file_name().unwrap_or_default())
            .collect();
        self.target_fs
            .as_writable()
            .map(|w| {
                w.delete_items(
                    &paths,
                    Some(&names),
                    self.hwnd,
                    Some(progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_write_err()))?;
        done.fetch_add(paths.len(), Ordering::Relaxed);
        Ok(())
    }

    /// 差分を転送する（既定は左→右。行ごとの方向変更で右→左も運ぶ、#1383）。宛先ディレクトリ
    /// ×向きごとにまとめて 1 回の転送にする。
    fn copy_differences(
        &self,
        ctx: &JobContext,
        progress: &(dyn Fn(ProgressInfo) + Send + Sync),
        done: &AtomicUsize,
    ) -> Result<(), AppError> {
        // 事前承認は「プレビューで**上書きと示した**項目」だけに限る。
        //
        // 走査時に宛先が無かった項目はプレビューに「コピー」と出ており、ユーザーはそれを
        // 上書きの承認として見ていない。承認から実行までの間に別プロセスが同名を作った場合、
        // 一括で事前承認していると未提示のファイルを無確認で消してしまう（受け入れ基準
        // 「プレビューに反映されない変更は起きない」に反する）。そちらは通常どおり確認へ回す。
        let silent = NoopJobUiDelegate;
        let mut preapproved = ConflictResolver::preapproved(&silent);
        // 想定外の衝突は**実際にダイアログを出す**ので、走査と同じ許容差を刻む（#1485）。
        // ここを `new` のままにすると、`timestamp_tolerance_secs` を設定した利用者の同期で、
        // プレビューの差分判定とダイアログの「新しい」印が別の規則で決まる。
        let mut unexpected =
            ConflictResolver::for_policy(ctx.ui, true, None, self.timestamp_tolerance);
        for (dest_dir, overwrite, direction, items) in group_by_dest(&self.plan.copies) {
            let conflict: &mut ConflictResolver = if overwrite {
                &mut preapproved
            } else {
                &mut unexpected
            };
            let srcs: Vec<PathBuf> = items.iter().map(|c| c.source.to_fs_path()).collect();
            let names: Vec<String> = items
                .iter()
                .map(|c| c.source.file_name().unwrap_or_default())
                .collect();
            let dest = dest_dir.to_fs_path();
            // 右→左のグループは出所と宛先の FS を入れ替える（#1383）。
            let (from_fs, to_fs) = match direction {
                SyncDirection::ToTarget => (&self.source_fs, &self.target_fs),
                SyncDirection::ToSource => (&self.target_fs, &self.source_fs),
            };
            if use_native_transfer(from_fs.as_ref(), to_fs.as_ref()) {
                from_fs
                    .as_writable()
                    .map(|w| {
                        w.copy_items(
                            &srcs,
                            Some(&names),
                            // 同期はミラーなので改名しない（#1479）。
                            None,
                            &dest,
                            self.hwnd,
                            conflict,
                            Some(progress),
                            Some(ctx.cancellation_token),
                        )
                    })
                    .unwrap_or_else(|| Err(unsupported_write_err()))?;
            } else {
                let count = srcs.len();
                // フォルダー同期は自前のプレビュー・確認フローを持つので、転送の一覧
                // （#1904）はここでは組まない（`preserve_dir_timestamps` と同じ理由）。
                let (_, _, res) = cross_fs_copy_items(
                    srcs,
                    // 同期は一覧を組まないので表示名も要らない。
                    None,
                    // 同期はミラーなので改名しない（#1479）。
                    None,
                    from_fs.clone(),
                    dest,
                    to_fs.clone(),
                    progress,
                    Some(ctx.cancellation_token),
                    conflict,
                    // フォルダー同期はコピー / 移動コマンドとは別の操作で、設定
                    // `file_operations.preserve_dir_timestamps`（#1486）の対象外。
                    false,
                    // フォルダー同期は #2187 の対象外（尋ねない・現状維持）。
                    None,
                    // フォルダー同期は検証しない（#1387）。
                    None,
                );
                res?;
                done.fetch_add(count, Ordering::Relaxed);
                continue;
            }
            done.fetch_add(srcs.len(), Ordering::Relaxed);
        }
        Ok(())
    }
}

impl FileJob for SyncApplyJob {
    fn op_type(&self) -> usize {
        file_op::SYNC_APPLY
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let total = self.plan.total();
        // 各 `copy_items` / `delete_items` は自分が受け取った分だけを 0 から数えるため、
        // そのまま流すと宛先が変わるたびに件数バーが巻き戻る。完了済み件数を足して
        // ジョブ全体の通し番号に直す。
        let done = AtomicUsize::new(0);
        let outer = ctx.progress;
        let report = |info: ProgressInfo| {
            outer(ProgressInfo {
                total_items: total,
                processed_items: done.load(Ordering::Relaxed) + info.processed_items,
                ..info
            });
        };
        // 削除を先に流す。種別違い（右のディレクトリを左の同名ファイルで置き換える）で
        // 順序が逆になると、置いたばかりのファイルを削除が持っていってしまう。
        self.delete_extras(ctx, &report, &done)?;
        self.copy_differences(ctx, &report, &done)
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // 同期先のルートはジョブが持っていないので `destination` は載せない。その代わり、
        // コピーは項目ごとに書き込む先（`dest_dir` + 名前）を `to` に持つ——上書きした右側の
        // ファイルを宛先パスで引けるように（PR レビュー P2）。同期は `transfer_undo` を作らない
        // ので、`land_subjects` の確かめ直しでは補えない。
        let deletes = self.plan.deletes.iter().map(|d| {
            let path = d.target.to_fs_path();
            SubjectItem::of(d.target.file_name().unwrap_or_default(), &path)
        });
        let copies = self.plan.copies.iter().map(|c| {
            let name = c.source.file_name().unwrap_or_default();
            let mut item = SubjectItem::of(name.clone(), &c.source.to_fs_path());
            item.to = sync_copy_destination(&c.dest_dir, &name);
            item
        });
        Some(OperationSubjects::new(deletes.chain(copies), None))
    }
}

/// 選択ファイルのハッシュを計算し、デジタル署名を検証するジョブ（#643 / #1240）。
///
/// 読み取りしかしないので `Concurrent` レーン（`SyncScanJob` / `ApplyViewPropsJob` と同じ
/// 理由——ファイル操作をブロックすべきでない）。結果は `collected` に積み、UI スレッドが
/// 完了通知（`op_type = HASH_FILES`）で読み出してダイアログを出す。
///
/// **1 件の失敗でバッチを捨てない。** 読めないファイル（権限・ロック・ネットワーク断）が
/// 混ざっても他の結果は返し、失敗は [`FileHashEntry::outcome`] に文言として残す。中断するのは
/// キャンセルのときだけで、これは全体の停止を意味する。
pub struct FileHashJob {
    pub items: Vec<HashTarget>,
    /// 対象の出所 FS。`open_read` さえ実装していればローカル・アーカイブ内・クラウド・
    /// 接続型のいずれでもよい。
    pub fs: Arc<dyn FileSystem>,
    pub algorithms: Vec<HashAlgorithm>,
    /// 署名検証器（#1240）。`None` なら署名は見ない。
    ///
    /// **渡すかどうかで「ローカルかどうか」を表す。** `WinVerifyTrust` は実ファイルパスを
    /// 要求するので、対象がローカルのときだけ呼び出し側が渡す。ここでパスの見た目から
    /// 判定してはいけない——アーカイブ内の項目も絶対パスに見える。
    ///
    /// この検証は**ネットワーク（失効確認）に出る**。ジョブスレッドで走るのはそのためで、
    /// UI スレッドから同じ経路を呼んではならない。
    pub verifier: Option<Arc<dyn SignatureVerifier>>,
    /// 収集先。UI スレッドが完了時に読み出す。
    pub collected: Arc<Mutex<Vec<FileHashEntry>>>,
}

impl FileHashJob {
    /// 1 件を計算する。戻り値の `Err` は**キャンセルだけ**（＝ジョブ全体の中断）。
    /// 読み取り失敗はエントリの中に畳んで `Ok` で返す。
    fn hash_one(
        &self,
        target: &HashTarget,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        done_bytes: u64,
    ) -> Result<FileHashEntry, AppError> {
        let outcome = self
            .fs
            .open_read(&target.path)
            .and_then(|mut reader| {
                hash_stream(
                    reader.as_mut(),
                    &self.algorithms,
                    None,
                    Some(ctx.cancellation_token),
                    &|n| report(done_bytes + n, &target.name),
                )
            })
            .map_err(|e| {
                // キャンセルはこの 1 件の失敗ではなくジョブ全体の中断。エントリに畳むと
                // 「読めなかったファイル」として残り、ユーザーが自分で止めたことが
                // 失敗に見える。
                if matches!(e, AppError::OperationCancelled) {
                    return e;
                }
                log::warn!("ハッシュ計算に失敗: {}: {e}", target.path.display());
                e
            });
        match outcome {
            Err(AppError::OperationCancelled) => Err(AppError::OperationCancelled),
            other => Ok(FileHashEntry {
                target: target.clone(),
                outcome: other.map_err(|e| e.to_string()),
                signature: None,
            }),
        }
    }

    /// 1 件のデジタル署名を検証する（#1240）。検証器が無ければ `None`（＝未検証）。
    ///
    /// **失敗しても `Err` を返さない。** ハッシュ側と同じく、1 件の署名が見られなかっただけで
    /// バッチを捨てない。読み取れなかったこと自体は文言として残し、行に出す。
    fn verify_signature(
        &self,
        target: &HashTarget,
    ) -> Option<Result<crate::application::file_signature::SignatureReport, String>> {
        let verifier = self.verifier.as_ref()?;
        Some(verifier.verify(&target.path).map_err(|e| {
            log::warn!("署名検証に失敗: {}: {e}", target.path.display());
            e.to_string()
        }))
    }

    /// 実体の目印を撮る。署名を見ないとき（`verifier` が無い）は撮らない。
    ///
    /// ハッシュを読む経路（`open_read`）と署名を見る経路（`WinVerifyTrust` がパスから開き直す）は
    /// 別々にファイルを開くため、**その間に差し替えられると別の実体の結果が 1 行に並ぶ**。
    /// 前後で突き合わせて検出するために撮る。
    ///
    /// **サイズと更新日時では足りない**（同じサイズへ差し替えて日時を戻せば一致する）ので、
    /// ボリューム連番・ファイル ID・変更時刻まで見る
    /// [`FileIdentity`](crate::application::file_signature::FileIdentity) を使う。
    fn identity(
        &self,
        target: &HashTarget,
    ) -> Option<crate::application::file_signature::FileIdentity> {
        self.verifier.as_ref()?.identity(&target.path)
    }
}

impl FileJob for FileHashJob {
    fn op_type(&self) -> usize {
        file_op::HASH_FILES
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 総量は一覧が持つサイズの合計。全件分を先に知れるので `ByteProgressScope::Job` を
        // 名乗れ、転送速度と残り時間（#904）がそのまま出る。
        let total_bytes: u64 = self.items.iter().map(|i| i.size).sum();
        let total_items = self.items.len();
        let outer = ctx.progress;
        let processed_items = AtomicUsize::new(0);
        let report = |bytes: u64, name: &str| {
            outer(ProgressInfo {
                total_items,
                processed_items: processed_items.load(Ordering::Relaxed),
                total_bytes,
                // 一覧のサイズは古いことがあり、実際に読めた量が上回ると割合が 100% を
                // 超えてバーが壊れる。総量側は動かせない（残り時間の分母）ので分子を止める。
                processed_bytes: bytes.min(total_bytes),
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Job,
            })
        };

        let mut done_bytes = 0u64;
        for target in &self.items {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            // 読み出しが始まる前に「今どのファイルか」を出す。大きいファイルでは最初の
            // チャンクが返るまで名前が前のファイルのままになる。
            report(done_bytes, &target.name);

            // 署名を見るときだけ、ハッシュを読む前の実体を控える（後述の突き合わせ用）。
            let identity_before = self.identity(target);

            let mut entry = self.hash_one(target, ctx, &report, done_bytes)?;
            // 署名の検証は**読めたファイルにだけ**行う（#1240）。読めなかった相手に対しては
            // `WinVerifyTrust` も同じ理由で失敗し、同じファイルの行に理由の違う失敗が 2 つ
            // 並ぶだけになる。未検証は `None` のまま残り、「署名が無い」とは言わない。
            //
            // 直前にキャンセルを見るのは、この呼び出しが**中断できない**ため。失効確認で
            // ネットワークに出ると数秒返らないことがあり、その分だけ停止が遅れる。
            if entry.outcome.is_ok() && !ctx.cancellation_token.load(Ordering::Relaxed) {
                entry.signature = self.verify_signature(target);

                // **ハッシュと署名は同じ実体のものでなければならない。** 両者は別々にファイルを
                // 開くので、その間に差し替えられると「旧内容のハッシュ」と「新内容の署名は有効」が
                // 同じ行に並ぶ。ダウンロードの完了や別プロセスの更新で普通に起こり得るうえ、
                // この画面は配布物の安全性の判断に使うため、混ざった結果は最も出してはいけない。
                // 検出したらどちらの結果も出さない（片方だけ残すと、残した側が確かめ済みに見える）。
                //
                // **目印が取れなかった場合は「変わっていない」ではなく「確かめられない」。**
                // 撮れなかったこと自体は同一性の根拠にならず、`None == None` を一致として
                // 通すと、消えたファイルや権限の変化を黙って素通りさせる。
                if self.verifier.is_some() {
                    let identity_after = self.identity(target);
                    match (identity_before, identity_after) {
                        (Some(before), Some(after)) if before == after => {}
                        (Some(_), Some(_)) => {
                            log::warn!("検証中にファイルが変わった: {}", target.path.display());
                            entry.outcome = Err(crate::fl!("file-verify-changed-during-check"));
                            entry.signature = None;
                        }
                        _ => {
                            log::warn!(
                                "検証中に実体が変わっていないことを確かめられなかった: {}",
                                target.path.display()
                            );
                            entry.outcome = Err(crate::fl!("file-verify-identity-unknown"));
                            entry.signature = None;
                        }
                    }
                }
            }
            // 進捗の積み上げには**実際に読めた量**を使う（一覧のサイズではなく）。失敗した
            // 件はサイズ分を足す——足さないと以降の割合が総量に届かず、バーが最後まで
            // 行かない。
            done_bytes += match &entry.outcome {
                Ok(o) => o.bytes_hashed,
                Err(_) => target.size,
            };
            processed_items.fetch_add(1, Ordering::Relaxed);
            self.collected
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(entry);
            report(done_bytes, &target.name);
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// 選択項目の合計サイズを求めるジョブ（#39）。
///
/// 列挙しかしないので `Concurrent` レーン（`SyncScanJob` / `FileHashJob` と同じ理由——
/// ファイル操作をブロックすべきでない）。結果は専用通知 [`FolderSizeNotifier`] で UI へ返し、
/// **進捗ダイアログは出さない**（`FOLDER_SIZE` は `Dedicated`）。数フォルダーぶん測るたびに
/// ダイアログが開いては閉じるのでは、オンデマンドで気軽に押せる操作にならない。中断は
/// ダイアログのキャンセルボタンではなく、移動・再要求で UI 側が `request_cancel` する。
///
/// **1 件の失敗でバッチを捨てない。** 読めないフォルダーが混ざっても他の対象の結果は返し、
/// 失敗は [`FolderSizeEntry::outcome`] に文言として残す（#643 の `FileHashJob` と同じ判断）。
///
/// [`FolderSizeNotifier`]: super::FolderSizeNotifier
pub struct FolderSizeJob {
    pub targets: Vec<FolderSizeTarget>,
    /// 対象の出所 FS。`list_directory` さえ実装していればどの FS でもよい。
    pub fs: Arc<dyn FileSystem>,
    /// 対象ごとの結果。UI スレッドが完了通知（[`FolderSizePhase::Finished`]）で読み出す。
    pub collected: Arc<Mutex<Vec<FolderSizeEntry>>>,
    pub notifier: Arc<dyn super::FolderSizeNotifier>,
    /// 保持フィルター（#1347・#2229）の照合語。フォルダー対象の配下だけを絞る
    /// （トップレベルの対象がファイルなら関わらず数える。`measure_target` の規約）。
    /// メタデータ条件（`width:` 等, #2577）も含めて評価する。
    pub mask: Option<String>,
    /// ディスク使用量の計算（#1481）。`true` なら論理サイズに加えて占有サイズも求める
    /// （ファイル 1 件ごとにハンドルを開くので重い）。`false` は従来どおり probe を一切呼ばない。
    pub on_disk: bool,
}

/// 走査中の通知を間引く間隔。
///
/// 進捗はフォルダーを 1 つ読み終えるたびに上がってくるので、小さいフォルダーが大量にある
/// 木では毎秒数千回になる。そのまま `PostMessage` するとメッセージキューを埋めて UI が
/// もたつく（汎用の進捗経路が 100ms で間引いているのと同じ理由）。
const FOLDER_SIZE_NOTIFY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

impl FolderSizeJob {
    fn notify(&self, ctx: &JobContext, totals: FolderSizeTotals, phase: super::FolderSizePhase) {
        self.notifier.notify_folder_size(super::FolderSizeUpdate {
            job_id: ctx.job_id,
            totals,
            phase,
        });
    }

    fn push(&self, entry: FolderSizeEntry) {
        self.collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(entry);
    }
}

impl FileJob for FolderSizeJob {
    fn op_type(&self) -> usize {
        file_op::FOLDER_SIZE
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 確定した分の累計。走査中の 1 件は含まず、通知のときだけその時点の途中経過を足す
        // （途中経過を確定側へ書き戻すと、失敗した対象の分が最終結果に混ざる）。
        let mut done = FolderSizeTotals::default();
        let last_sent = std::cell::Cell::new(std::time::Instant::now());
        // 1 回だけ組んで全対象で使い回す（`ItemCondition::matcher` と同じ理由）。メタデータ条件
        // （#2577）は走査中にこのジョブのスレッドで 1 件ずつ読んで評価する。
        let mask = self
            .mask
            .as_deref()
            .map(crate::application::subtree_mask::SubtreeMask::parse);

        // 占有の計測器は全対象で 1 つ（ハードリンクの重複を対象をまたいで除くため）。
        let probe = crate::infrastructure::local_filesystem::query::file_allocation;
        let mut tally = self
            .on_disk
            .then(|| crate::application::folder_size::AllocationTally::new(&probe));

        for target in &self.targets {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                self.notify(ctx, done, super::FolderSizePhase::Cancelled);
                return Err(AppError::OperationCancelled);
            }

            let report = |partial: FolderSizeTotals| {
                let now = std::time::Instant::now();
                if now.duration_since(last_sent.get()) < FOLDER_SIZE_NOTIFY_INTERVAL {
                    return;
                }
                last_sent.set(now);
                let mut running = done;
                running.add(partial);
                self.notify(ctx, running, super::FolderSizePhase::Running);
            };

            // 直接 stat した mtime を列挙前に取っておく（ローカルのフォルダーだけ）。計算そのものが
            // 配下を列挙するので、計算後に取ると「今回の計算で進んだ値」を保存してしまい、
            // 次に開いたときの照合が常に不一致になる。列挙の前に取るぶん、計算中に起きた変化は
            // 保守的に「陳腐化」側へ倒れる（次回開いたときに古い扱いになるだけで、害はない）。
            let direct = if target.is_dir {
                match &target.path {
                    crate::domain::virtual_path::VirtualPath::Physical(p) => {
                        crate::infrastructure::local_filesystem::query::direct_modified(p)
                    }
                    // クラウド・書庫・接続型は一覧の mtime のまま（一覧の値が API 由来で
                    // 信頼できる、または直接 stat する手段が無い）。
                    _ => None,
                }
            } else {
                None
            };

            // Physical でない対象の論理サイズ代用は `measure_target` が担う（tally を渡すだけ）。
            match crate::application::folder_size::measure_target(
                self.fs.as_ref(),
                target,
                Some(ctx.cancellation_token),
                &report,
                mask.as_ref(),
                &crate::infrastructure::item_metadata::MetadataResolver,
                tally.as_mut(),
            ) {
                // キャンセルはこの 1 件の失敗ではなくジョブ全体の中断。エントリに畳むと
                // 「読めなかったフォルダー」として残り、ユーザーが自分で止めたことが失敗に見える。
                Err(AppError::OperationCancelled) => {
                    self.notify(ctx, done, super::FolderSizePhase::Cancelled);
                    return Err(AppError::OperationCancelled);
                }
                Ok(totals) => {
                    done.add(totals);
                    let mut target = target.clone();
                    if let Some(direct) = direct {
                        target.modified = Some(direct);
                    }
                    self.push(FolderSizeEntry {
                        target,
                        outcome: Ok(totals),
                    });
                }
                Err(e) => {
                    log::warn!("フォルダーサイズの計算に失敗: {}: {e}", target.name);
                    // 丸ごと読めなかった対象も「読めなかった枝」として数える。数えないと、
                    // 1 つも読めていないのに `0 B` が但し書き無しで出る。
                    done.unreadable += 1;
                    self.push(FolderSizeEntry {
                        target: target.clone(),
                        outcome: Err(e.to_string()),
                    });
                }
            }
        }

        // 結果を積み終えてから完了を告げる。先に告げると UI が空の `collected` を読む。
        self.notify(ctx, done, super::FolderSizePhase::Finished);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// コピーを「宛先ディレクトリ × 上書きかどうか」でまとめる。
///
/// 宛先でまとめるのは `copy_items` が宛先 1 つに複数の元を渡す形のため（階層をまたぐ同期は
/// この単位に割り直す必要がある）。向き（#1383）でも分けるのは、出所 FS と宛先 FS が
/// 入れ替わるため。上書きかどうかでも分けるのは、事前承認できるのが
/// 「プレビューで上書きと示した項目」だけで、同じ呼び出しに新規コピーを混ぜると
/// そちらまで無確認で上書きしてしまうため。最初に現れた順序を保つ（プレビューの並びと
/// 実行順を一致させる）。
pub(super) fn group_by_dest(
    copies: &[SyncCopy],
) -> Vec<(VirtualPath, bool, SyncDirection, Vec<&SyncCopy>)> {
    let mut groups: Vec<(VirtualPath, bool, SyncDirection, Vec<&SyncCopy>)> = Vec::new();
    let mut index: HashMap<(String, bool, bool), usize> = HashMap::new();
    for copy in copies {
        let key = (
            copy.dest_dir.to_canonical_url(),
            copy.overwrite,
            // `SyncDirection` は Hash を持たないので、向きは「右→左か」の真偽で鍵に入れる。
            copy.direction == SyncDirection::ToSource,
        );
        match index.get(&key) {
            Some(&at) => groups[at].3.push(copy),
            None => {
                index.insert(key, groups.len());
                groups.push((
                    copy.dest_dir.clone(),
                    copy.overwrite,
                    copy.direction,
                    vec![copy],
                ));
            }
        }
    }
    groups
}

// ============================================================================
// 重複ファイル検索（#879）
// ============================================================================

use crate::application::duplicate_finder::{
    DUPLICATE_HASH, DuplicateCandidate, DuplicateGroup, DuplicateHashCache, DuplicateScan, HashKey,
    PARTIAL_HASH_BYTES, dedup_by_path, group_by_hash, group_by_size, keep_group,
};
use crate::application::file_hash::HashOutcome;
use crate::application::item_condition::{ItemCondition, ItemConditionMatcher};
use crate::domain::file_system::FileType;
use std::path::Path;
use std::sync::atomic::AtomicU64;

/// 第 2 段（先頭ハッシュ）の結果。
enum HeadPass {
    /// 先頭ハッシュが揃った。値で細分して、複数残った組だけ第 3 段へ送る。
    Hashed(Vec<(DuplicateCandidate, HashKey)>),
    /// この群は**先頭だけを読めない**対象を含む（RAR の上限超過。#1094）ので、先頭比較を
    /// 諦めて群ごと全体ハッシュで比べる。中身は読めた候補（読み取りに失敗したものは除く）。
    ///
    /// その 1 件だけを全体ハッシュにするのでは足りない。比較キーは `(16 進値, 打ち切ったか)` で、
    /// 全体ハッシュは先頭ハッシュと**値も打ち切りの別も**食い違うため、相手と同じ組に入る道が
    /// 無い（＝内容が同じでも必ず取りこぼす）。読む量は増えるが、全員を同じ土俵に載せる。
    NeedsWholeGroup(Vec<DuplicateCandidate>),
}

/// 走査起点からの相対パスを 1 段のばす。区切りは `/`（`folder_sync` の `join_relative` と同じ
/// 表記——実パスではなく人に見せる相対表記なので、FS ごとの区切り文字には合わせない）。
fn join_scan_prefix(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

/// 指定フォルダー配下の重複ファイルを段階比較で探す走査ジョブ（#879）。
///
/// 読み取りしかしないので `Concurrent` レーン（`SyncScanJob` / `FileHashJob` と同じ理由）。
/// 結果は `collected` に積み、UI スレッドが完了通知（`op_type = FIND_DUPLICATES`）で読み出して
/// 結果ダイアログを出す。
///
/// 段は 3 つ:
///
/// 1. 配下を再帰列挙し、**サイズ**でグループ化する。単独サイズはここで落ちる（1 バイトも
///    読まない）。この段が最も効く。
/// 2. 残った候補の**先頭 [`PARTIAL_HASH_BYTES`] バイト**をハッシュし、値で細分する。
/// 3. まだ複数残っている組だけ**全体**をハッシュし、値で細分したものを重複と確定する。
///
/// 第 2 段で `truncated` が立たなかった（＝読み切った）組は、その値が既に全体ハッシュなので
/// 第 3 段を飛ばす。判定に実測の [`HashOutcome::truncated`] を使うのは、一覧のサイズが
/// 陳腐化していても「読み切ったかどうか」だけは間違えないため。
///
/// **1 件の失敗でバッチを捨てない**（`FileHashJob` と同じ）。読めなかったファイルは候補から
/// 外して件数を数え、残りの判定は続ける。中断するのはキャンセルのときだけ。
pub struct DuplicateScanJob {
    /// 走査の起点（#1466 で複数化）。入れ子の起点で同じファイルが 2 回見つかっても、候補を
    /// パスで重複排除するので自分自身と組にならない。
    pub roots: Vec<DuplicateScanRoot>,
    /// 基準ファイル。空でなければ基準モード（基準を含む群だけを報告する）。
    pub references: Vec<DuplicateReference>,
    /// 走査で見つかった**ファイルにだけ**適用する絞り込み。フォルダーは絞らず降りる。
    /// 基準にはかけない。
    pub filter: Option<ItemCondition>,
    /// `JobManager` が持つセッション内のハッシュキャッシュ（#2565）。同じウィンドウで繰り返す
    /// 走査が共有し、サイズ・更新日時が変わっていないファイルは読み直さない。
    pub hash_cache: Arc<DuplicateHashCache>,
    /// 収集先。UI スレッドが完了時に読み出す。
    pub collected: Arc<Mutex<DuplicateScan>>,
}

/// 重複検索の走査起点 1 件。
pub struct DuplicateScanRoot {
    pub path: PathBuf,
    /// 結果の「場所」に出す起点の表示名。起点が 2 個以上のときだけ `ラベル/相対パス` の先頭に付く。
    pub label: String,
    /// 走査対象の FS。`list_directory` と `open_read` があればよいので、ローカル・アーカイブ内・
    /// クラウド・接続型のいずれでも通る。
    pub fs: Arc<dyn FileSystem>,
}

/// 重複検索の基準ファイル 1 件。探索先とは別の FS にありうるので、読む FS を自分で持つ。
pub struct DuplicateReference {
    pub candidate: DuplicateCandidate,
    pub fs: Arc<dyn FileSystem>,
}

/// FS 表（`DuplicateCandidate::source` の添字先）に `fs` を入れ、その添字を返す。同一インスタンス
/// （`Arc::ptr_eq`）なら既存の添字を再利用する。
fn fs_table_index(table: &mut Vec<Arc<dyn FileSystem>>, fs: &Arc<dyn FileSystem>) -> usize {
    if let Some(at) = table.iter().position(|t| Arc::ptr_eq(t, fs)) {
        return at;
    }
    table.push(fs.clone());
    table.len() - 1
}

/// 走査 1 起点ぶんの文脈（[`DuplicateScanJob::walk`] 用）。
struct WalkEnv<'a, 'b> {
    fs: &'a Arc<dyn FileSystem>,
    /// FS 表での `fs` の添字。
    source: usize,
    filter: Option<&'a ItemConditionMatcher<'a>>,
    ctx: &'a JobContext<'b>,
}

/// 段をまたいで共有する文脈。
struct StageEnv<'a> {
    /// FS 表。候補は `source` でここを引いて開く。
    fss: &'a [Arc<dyn FileSystem>],
    /// 基準モードか（[`keep_group`] の判定に渡す）。
    reference_mode: bool,
}

/// 進捗の記帳（[`DuplicateScanJob`] 専用）。
///
/// 各ファイルにつき**ちょうど「一覧のサイズ」ぶん**を、生涯で 1 回だけ積む。第 2 段で読んだ
/// 先頭ぶんを第 3 段で読み直す（同じバイトを 2 回転送する）が、記帳は 1 回きりなので割合は
/// 単調増加のまま総量へ到達する。
///
/// サイズ群を 1 つ処理し終えるごとに [`sync_to`](Self::sync_to) で「そこまでの総量」へ合わせる。
/// 第 2 段で単独になって脱落したファイルは群から消えてしまい 1 件ずつ数えられないため、
/// 群の切れ目でまとめて帳尻を合わせる。積み残すとバーが最後まで行かない。
struct DuplicateProgress<'a, 'b> {
    ctx: &'a JobContext<'b>,
    total_items: usize,
    total_bytes: u64,
    /// 記帳済みバイト数。
    done: AtomicU64,
    /// 運命が確定したファイル数。
    settled: AtomicUsize,
}

impl DuplicateProgress<'_, '_> {
    /// 現在の記帳量に「読み出し中のファイルの進み」を足して報告する。
    fn report(&self, in_flight: u64, name: &str) {
        (self.ctx.progress)(ProgressInfo {
            total_items: self.total_items,
            processed_items: self.settled.load(Ordering::Relaxed),
            total_bytes: self.total_bytes,
            // 一覧のサイズが実体より小さいと読めた量が総量を超える。総量は動かせない
            // （残り時間の分母）ので分子を止める（`FileHashJob` と同じ）。
            processed_bytes: (self.done.load(Ordering::Relaxed) + in_flight).min(self.total_bytes),
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Job,
        });
    }

    fn credit(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    /// 候補 1 件を「調べ終えた」と数える。
    ///
    /// **数えるのは第 2 段（先頭ハッシュ）を終えた時点**で、第 3 段の読み直しでは数えない
    /// （同じファイルを 2 回数えることになる）。件数は「候補のうち何件に手を付けたか」を表す。
    ///
    /// 群の切れ目でしか数えないと、サイズ群が 1 つしか無い走査（同じ大きさのファイルが大量に
    /// ある場合）で件数バーが最後まで 0 のまま張り付く——進捗ダイアログの件数バーは
    /// `processed_items` をそのまま位置に使う。
    fn note_item(&self) {
        self.settled.fetch_add(1, Ordering::Relaxed);
    }

    /// サイズ群の切れ目で、そこまでの累計へ合わせ、**その値で 1 回報告する**。
    ///
    /// 引数は「ここまでに処理し終えたファイルのサイズ合計と件数」。逐次の記帳は必ずこれ以下に
    /// しかならない（1 ファイルあたり最大でもサイズぶんしか積まない）ので、割合は巻き戻らない。
    ///
    /// **合わせるだけでは足りず、報告まで要る。** 直前の報告は最後に読んだファイルの途中値で、
    /// ここで出し直さないと帳尻を合わせた値が 1 度も UI へ届かない——最後の群まで来ても
    /// バーが総量に届かないまま完了する。
    fn sync_to(&self, bytes: u64, items: usize, name: &str) {
        self.done.store(bytes, Ordering::Relaxed);
        self.settled.store(items, Ordering::Relaxed);
        self.report(0, name);
    }
}

impl DuplicateScanJob {
    /// `dir` 配下を深さ優先で列挙し、ファイルを候補として `out` へ積む。
    ///
    /// 起点自身が読めないのはジョブの失敗（探す場所が無い）。配下が読めない枝は飛ばして
    /// 件数を数える——握り潰すと、その枝にある重複を「無い」と伝えることになる。
    ///
    /// `prefix` は起点から `dir` までの相対パス（起点自身なら空）。**下りながら組み立てる**のは、
    /// パスの形から所在を導けない FS があるため（[`DuplicateCandidate::location`]）。
    fn walk(
        env: &WalkEnv,
        dir: &Path,
        prefix: &str,
        out: &mut Vec<DuplicateCandidate>,
        scan: &mut DuplicateScan,
        is_root: bool,
    ) -> Result<(), AppError> {
        let ctx = env.ctx;
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = VecSink::default();
        match env
            .fs
            .list_directory(dir, &mut sink, Some(ctx.cancellation_token))
        {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) if is_root => return Err(e),
            Err(e) => {
                log::warn!("重複検索の列挙に失敗（この枝は飛ばす）: {dir:?}: {e}");
                scan.unreadable_dirs += 1;
                return Ok(());
            }
        }

        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
        for item in sink.items {
            if item.file_type == FileType::ParentDir {
                continue;
            }
            // リンクはファイル・フォルダーのどちらも対象から外す（#940 と同じ規則）。
            // フォルダーは junction cycle で走査が終わらなくなり、ファイルは独立した複製では
            // ないので削除候補に出してはいけない。
            //
            // **属性ビットとドメインの種別を両方見る。** `FILE_ATTRIBUTE_REPARSE_POINT` を
            // 立てるのはローカル FS だけで、SFTP / FTP はリンクを `FileType::Symlink` +
            // `attributes = 0` で返す（`map_file_type` / `to_file_item`）。属性だけを見ると
            // これらのリンクは通常ファイルの候補に入り、`open_read` がサーバー側で参照先を
            // 辿るので**実体と同じ組に並ぶ**。ユーザーがリンクを残して実体を消せば、ここで
            // 避けたかった参照破壊がそのまま起きる。ローカルのリンクは両方の条件を満たすので、
            // 片方を足しても取りこぼしは増えない。
            //
            // 中身を透過的に読める tag（重複除去など）は実体なので候補に入れる（#2402）。
            if item.file_type == FileType::Symlink || item.is_opaque_reparse_point() {
                scan.skipped_links += 1;
                continue;
            }
            if item.is_dir() {
                let child = join_scan_prefix(prefix, &item.name);
                subdirs.push((item.path, child));
                continue;
            }
            // 絞り込みはファイルにだけかける（フォルダーは上で降りる側に回している）。
            // リンクの除外より後に置くので、リンクの件数は絞り込みに関わらず数える。
            if let Some(filter) = env.filter
                && !filter.matches(&item, &item.name.to_lowercase())
            {
                continue;
            }
            out.push(DuplicateCandidate {
                path: item.path,
                name: item.name,
                size: item.size,
                modified: item.last_modified,
                location: prefix.to_string(),
                source: env.source,
                is_reference: false,
            });
        }
        // 総数は走査が終わるまで分からない。バイトの分母もまだ無いので
        // `ByteProgressScope::Calculating` で「算出中」と言う（#1234）。速度推定はこの間
        // サンプルを積まないため、第 2 段でバイトが動き出したときに初速が跳ねない。
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: out.len().max(1),
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: crate::fl!("duplicate-scan-progress", count = out.len()),
            byte_scope: ByteProgressScope::Calculating,
        });

        for (sub, sub_prefix) in subdirs {
            Self::walk(env, &sub, &sub_prefix, out, scan, false)?;
        }
        Ok(())
    }

    /// 1 ファイルを（`limit` があれば先頭だけ）ハッシュする。
    ///
    /// `limit` は**ストリームを開く側にも渡す**。`open_read_bounded` を使わないと、`open_read` が
    /// 実体を丸ごと構築してから返す FS（アーカイブ）で先頭打ち切りの意味が消え、クラウドでは
    /// 全量を転送してしまう。`hash_stream` 側の `limit` は [`HashOutcome::truncated`] を立てる
    /// ためのもので、両方に要る。
    ///
    /// 「先頭だけ読めない」形式（RAR。#1094）は [`AppError::ArchiveEntryTooLarge`] のまま
    /// 呼び出し側へ返す。**読み取り失敗と混ぜてはいけない**——読めているものを「読み取れません
    /// でした」と数えることになる。扱いは [`hash_heads`](Self::hash_heads) が決める。
    ///
    /// トークンも入口へ渡す——書庫の読み口が止められる（#2108）。
    fn hash_file(
        fs: &Arc<dyn FileSystem>,
        path: &Path,
        limit: Option<u64>,
        ctx: &JobContext,
        progress: &dyn Fn(u64),
    ) -> Result<HashOutcome, AppError> {
        let mut reader = match limit {
            Some(l) => fs.open_read_bounded(path, l, Some(ctx.cancellation_token))?,
            None => fs.open_read(path)?,
        };
        hash_stream(
            reader.as_mut(),
            &[DUPLICATE_HASH],
            limit,
            Some(ctx.cancellation_token),
            progress,
        )
    }

    /// ハッシュ結果を [`HashKey`] へ畳む。
    ///
    /// 要求したのは 1 種類だけなので値は必ず入っているが、`unwrap` はしない——`hashes` が
    /// 空でも「空の 16 進値」という**同士でしか一致しない**キーになり、誤って重複と報告する
    /// 方向には倒れない。
    fn key_of(outcome: &HashOutcome) -> HashKey {
        HashKey {
            hex: outcome.get(DUPLICATE_HASH).unwrap_or_default().to_string(),
            truncated: outcome.truncated,
        }
    }

    /// 第 2 段: 各候補の先頭をハッシュする。読めなかったものは候補から外す。
    ///
    /// 「先頭だけ読めない」対象（#1094）に当たっても**途中で抜けない**。抜けると、そこから先の
    /// 候補は記帳（バイト・件数）を素通りしたまま第 3 段へ渡ることになり、群の中で扱いが揃わない
    /// ——件数は群末尾まで進まず、バイトは候補ごとに先頭ぶんだけ足りなくなる。最後まで回して、
    /// **群の全員が同じだけ記帳された状態**で第 3 段へ渡す。
    fn hash_heads(
        &self,
        files: &[DuplicateCandidate],
        ctx: &JobContext,
        p: &DuplicateProgress,
        scan: &mut DuplicateScan,
        env: &StageEnv,
    ) -> Result<HeadPass, AppError> {
        let mut hashed = Vec::with_capacity(files.len());
        // 読めた候補（「先頭だけ読めない」ものを含む）。第 3 段へ渡すのはこれで、読み取りに
        // 失敗したものは入れない——入れると全体ハッシュでもう一度失敗し、`unreadable_files` を
        // 二重に数えることになる。
        let mut readable = Vec::with_capacity(files.len());
        let mut needs_whole_group = false;
        for c in files {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            // 読み出しが始まる前に「今どのファイルか」を出す（大きいファイルでは最初の
            // チャンクが返るまで名前が前のファイルのままになる）。
            p.report(0, &c.name);
            let head = c.size.min(PARTIAL_HASH_BYTES);
            let fs = &env.fss[c.source];
            // 前回の走査で同じ版を計算済みなら読まない（#2565）。記帳は外れたときと同じ量。
            if let Some(key) = self.hash_cache.lookup_head(fs, c) {
                p.credit(head);
                hashed.push((c.clone(), key));
                readable.push(c.clone());
                p.note_item();
                continue;
            }
            let outcome = Self::hash_file(fs, &c.path, Some(PARTIAL_HASH_BYTES), ctx, &|n| {
                p.report(n.min(head), &c.name)
            });
            match outcome {
                Ok(o) => {
                    p.credit(head);
                    let key = Self::key_of(&o);
                    self.hash_cache.store_head(fs, c, &key);
                    hashed.push((c.clone(), key));
                    readable.push(c.clone());
                }
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                // 「先頭だけ読めない」は読み取り失敗ではない（#1094）。この 1 件だけを全体
                // ハッシュにしても**相手と出会えない**——先頭ハッシュを持つ他の候補とは値も
                // 打ち切りの別も食い違い、必ず別の組に落ちる。先頭比較そのものを諦めて、
                // 群ごと全体で比べる。
                //
                // 1 バイトも読んでいないが**先頭ぶんは記帳しておく**。この後の全体ハッシュで
                // 必ず読む分であり、群の中で記帳の仕方を変えないほうが進捗が素直に進む
                // （第 3 段は「先頭は記帳済み」を前提に残りだけを積む）。
                Err(AppError::ArchiveEntryTooLarge(_)) => {
                    log::debug!(
                        "先頭だけを読めないエントリが混ざったので、この群は全体で比べる: {}",
                        c.path.display()
                    );
                    needs_whole_group = true;
                    p.credit(head);
                    readable.push(c.clone());
                }
                Err(e) => {
                    // 読めなかった 1 件でバッチを捨てない。ただし黙って落としもしない——
                    // **このファイルが重複でないことは確かめられていない。**
                    log::warn!("重複検索の先頭ハッシュに失敗: {}: {e}", c.path.display());
                    scan.unreadable_files += 1;
                }
            }
            // 読めても読めなくても「1 件調べた」。第 3 段の読み直しでは数えない。
            p.note_item();
        }
        Ok(if needs_whole_group {
            HeadPass::NeedsWholeGroup(readable)
        } else {
            HeadPass::Hashed(hashed)
        })
    }

    /// 第 3 段: 全体をハッシュして重複を確定する。
    fn hash_whole(
        &self,
        files: Vec<DuplicateCandidate>,
        size: u64,
        ctx: &JobContext,
        p: &DuplicateProgress,
        scan: &mut DuplicateScan,
        env: &StageEnv,
    ) -> Result<(), AppError> {
        let head = size.min(PARTIAL_HASH_BYTES);
        let mut hashed = Vec::with_capacity(files.len());
        for c in files {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            p.report(0, &c.name);
            let fs = &env.fss[c.source];
            // 前回の走査で同じ版を計算済みなら読まない（#2565）。記帳は外れたときと同じ量。
            if let Some(hex) = self.hash_cache.lookup_whole(fs, &c) {
                p.credit(c.size.saturating_sub(head));
                hashed.push((
                    c,
                    HashKey {
                        hex,
                        truncated: false,
                    },
                ));
                continue;
            }
            // 先頭ぶんは第 2 段で記帳済み。読み直しはするが二重には積まない。
            let outcome = Self::hash_file(fs, &c.path, None, ctx, &|n| {
                p.report(n.saturating_sub(head), &c.name)
            });
            p.credit(c.size.saturating_sub(head));
            match outcome {
                Ok(o) => {
                    let key = Self::key_of(&o);
                    self.hash_cache.store_whole(fs, &c, &key.hex);
                    hashed.push((c, key));
                }
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                Err(e) => {
                    log::warn!("重複検索の全体ハッシュに失敗: {}: {e}", c.path.display());
                    scan.unreadable_files += 1;
                }
            }
        }
        for (key, files) in group_by_hash(hashed) {
            Self::push_confirmed(scan, env, files, size, key.hex);
        }
        Ok(())
    }

    /// 内容一致が確定した群を結果へ積む。積む前に**実体の ID で別名を畳む**。
    ///
    /// パスでの重複排除（[`dedup_by_path`]）だけでは、別のパスで同じ実体に届くもの——junction・
    /// ディレクトリ symlink 経由（`C:\link` → `C:\data`）、ドライブ割り当てと UNC
    /// （`Z:\` と `\\nas\share`）、ハードリンク——を見分けられない。それらを「重複」の組にすると、
    /// 「1 個目以外／基準以外を選択」→削除で唯一の実体が消える。そこで最終段で
    /// [`FileSystem::file_identity`] が同じものを 1 件に畳む（先勝ち。基準と同じ実体なら基準を残す）。
    /// ID を取れないもの（`None`。クラウド等）は畳まず、パスの比較だけに頼る。確定群だけに引くので
    /// ハンドルを開く回数は少ない。畳んだ後に [`keep_group`] を再判定し、満たさなければ捨てる
    /// （偽陽性を出すより見逃す側へ倒す）。
    fn push_confirmed(
        scan: &mut DuplicateScan,
        env: &StageEnv,
        files: Vec<DuplicateCandidate>,
        size: u64,
        hex: String,
    ) {
        if !keep_group(env.reference_mode, &files) {
            return;
        }
        let files = fold_identity_aliases(env.fss, files);
        if !keep_group(env.reference_mode, &files) {
            return;
        }
        scan.groups.push(DuplicateGroup { files, size, hex });
    }
}

/// 同じ実体（[`FileSystem::file_identity`] が等しい）のメンバーを 1 件に畳む。入力順を保つ。
/// 先勝ちだが、後から同じ実体の**基準**が来たら基準を残す。`None` は畳まない。
fn fold_identity_aliases(
    fss: &[Arc<dyn FileSystem>],
    files: Vec<DuplicateCandidate>,
) -> Vec<DuplicateCandidate> {
    use crate::domain::file_system::FileIdentity;
    let mut seen: std::collections::HashMap<FileIdentity, usize> = std::collections::HashMap::new();
    let mut out: Vec<DuplicateCandidate> = Vec::with_capacity(files.len());
    for c in files {
        match fss[c.source].file_identity(&c.path) {
            Some(id) => match seen.get(&id) {
                Some(&at) => {
                    if c.is_reference && !out[at].is_reference {
                        out[at] = c;
                    }
                }
                None => {
                    seen.insert(id, out.len());
                    out.push(c);
                }
            },
            None => out.push(c),
        }
    }
    out
}

impl FileJob for DuplicateScanJob {
    fn op_type(&self) -> usize {
        file_op::FIND_DUPLICATES
    }

    /// 走査もハッシュも読み取りのみで、他のファイル操作をブロックすべきでない
    /// （`SyncScanJob` / `FileHashJob` と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut scan = DuplicateScan::default();
        let mut candidates = Vec::new();

        // FS 表。roots の FS → references の FS の順に、同一インスタンスは添字を再利用して並べる。
        let mut fss: Vec<Arc<dyn FileSystem>> = Vec::new();
        let matcher = self.filter.as_ref().map(ItemCondition::matcher);
        let multi_root = self.roots.len() > 1;
        let mut root_failure: Option<AppError> = None;
        let mut failed_roots = 0usize;
        // 中断されたら結果は書かない。途中までの一覧を「重複の一覧」として見せると、
        // まだ調べていない場所にある相手を見落としたまま削除させることになる。
        for root in &self.roots {
            let source = fs_table_index(&mut fss, &root.fs);
            let env = WalkEnv {
                fs: &root.fs,
                source,
                filter: matcher.as_ref(),
                ctx,
            };
            // 起点が 2 個以上なら場所は `ラベル/相対パス`（起点直下は `ラベル`）。
            let prefix = if multi_root { root.label.as_str() } else { "" };
            match Self::walk(&env, &root.path, prefix, &mut candidates, &mut scan, true) {
                Ok(()) => {}
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                Err(e) => {
                    // 起点自身が読めない。全起点が読めないときだけジョブの失敗にし、一部なら
                    // 読めなかった場所として数えて続ける。
                    log::warn!("重複検索の起点を列挙できない: {:?}: {e}", root.path);
                    failed_roots += 1;
                    root_failure = Some(e);
                }
            }
        }
        if failed_roots > 0 {
            if failed_roots == self.roots.len() {
                return Err(root_failure.unwrap_or(AppError::OperationCancelled));
            }
            scan.unreadable_dirs += failed_roots;
        }

        let reference_mode = !self.references.is_empty();
        // 入れ子の起点で同じファイルが 2 回見つかっても、自分自身と組にならないようにする。
        let mut candidates = dedup_by_path(candidates);
        let mut references: Vec<DuplicateCandidate> = Vec::with_capacity(self.references.len());
        for r in &self.references {
            let source = fs_table_index(&mut fss, &r.fs);
            references.push(DuplicateCandidate {
                source,
                is_reference: true,
                ..r.candidate.clone()
            });
        }
        // どれかの基準とパスが同値の候補は FS を問わず除外する（見逃し側へ倒す）。基準が
        // 自分自身と組になるのを防ぐ。
        if reference_mode {
            candidates.retain(|c| !references.iter().any(|r| r.path == c.path));
        }
        // 基準を先頭に置く（群内の並びは発見順の規約。基準は呼び出し側が与えた順）。
        let mut all = references;
        all.append(&mut candidates);
        let candidates = all;
        let env = StageEnv {
            fss: &fss,
            reference_mode,
        };

        // 第 1 段。ここで落ちたファイルは 1 バイトも読まれない。
        // 基準モードでは基準と無関係なサイズ群をここで落とす（1 バイトも読まない）。総量は
        // 残したサイズ群の合計。
        let mut size_groups = group_by_size(candidates);
        size_groups.retain(|(_, files)| keep_group(reference_mode, files));
        let p = DuplicateProgress {
            ctx,
            total_items: size_groups.iter().map(|(_, v)| v.len()).sum(),
            total_bytes: size_groups
                .iter()
                .flat_map(|(_, v)| v.iter())
                .map(|c| c.size)
                .sum(),
            done: AtomicU64::new(0),
            settled: AtomicUsize::new(0),
        };

        let mut closed_bytes = 0u64;
        let mut closed_items = 0usize;
        for (size, files) in size_groups {
            closed_bytes += files.iter().map(|c| c.size).sum::<u64>();
            closed_items += files.len();
            // 群の切れ目の報告に載せる名前。`files` はこの後ムーブするのでここで取っておく。
            let last_name = files.last().map(|c| c.name.clone()).unwrap_or_default();

            match self.hash_heads(&files, ctx, &p, &mut scan, &env)? {
                HeadPass::Hashed(hashed) => {
                    for (key, files) in group_by_hash(hashed) {
                        if !keep_group(reference_mode, &files) {
                            continue;
                        }
                        if key.truncated {
                            // 先頭が同じだけ。全体を読んで確かめる。
                            self.hash_whole(files, size, ctx, &p, &mut scan, &env)?;
                        } else {
                            // 打ち切らずに読み切った＝この値は既に全体ハッシュ。内容一致が確定する。
                            Self::push_confirmed(&mut scan, &env, files, size, key.hex);
                        }
                    }
                }
                // 先頭比較ができない群。読めた全員を全体ハッシュで比べる（#1094）。
                // 先頭ぶんは第 2 段が全員分を記帳済みなので、第 3 段の扱いは通常経路と同じ。
                HeadPass::NeedsWholeGroup(readable) => {
                    // 読めた候補だけ残った群でも、基準モードで基準が欠けた／相手が無い群は
                    // 全体を読むまでもない（L1）。
                    if keep_group(reference_mode, &readable) {
                        self.hash_whole(readable, size, ctx, &p, &mut scan, &env)?
                    }
                }
            }
            // 群の切れ目で帳尻を合わせる。第 2 段で単独になって脱落したファイルと、読めずに
            // 外れたファイルはここで初めて記帳される。
            p.sync_to(closed_bytes, closed_items, &last_name);
        }

        *self.collected.lock().unwrap_or_else(|e| e.into_inner()) = scan;
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ============================================================================
// 条件付き削除の走査（#2240）
// ============================================================================

/// [`FilteredDeleteScanJob`] の結果。確認ダイアログが「実際に消すファイル数」を出すための材料。
#[derive(Clone, Default)]
pub struct FilteredDeleteScan {
    /// マスク展開後、実際に消す対象になるファイルの列。
    pub files: Vec<TransferSource>,
    /// 走査中に読めなかった／列挙できなかった項目の数（`UnfinishedItem` の件数）。
    pub unfinished_count: usize,
}

/// 条件付き削除（#2240）の確認前走査。読み取りのみ——**何も消さない**。フォルダーに付いた
/// マスクを配下のファイルへ展開し、確認ダイアログに出す対象件数を集めるだけのジョブ。削除は
/// UI が確認後に別途 `DELETE_ITEMS` を投入して行う（[`DuplicateScanJob`] と同じ役割分担）。
pub struct FilteredDeleteScanJob {
    /// 走査の対象。フォルダーには呼び出し側が必ずマスクを付けていること
    /// （[`super::flatten_descend::collect_masked_files`] の前提）。
    pub items: Vec<TransferSource>,
    /// 収集先。UI スレッドが完了時に読み出す。
    pub collected: Arc<Mutex<FilteredDeleteScan>>,
}

impl FileJob for FilteredDeleteScanJob {
    fn op_type(&self) -> usize {
        file_op::COLLECT_FILTERED_DELETE
    }

    /// 読み取りのみで、他のファイル操作をブロックすべきでない（`DuplicateScanJob` と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut unfinished = Vec::new();
        let files = super::flatten_descend::collect_masked_files(
            &self.items,
            ctx.progress,
            ctx.cancellation_token,
            &mut unfinished,
            &crate::infrastructure::item_metadata::MetadataResolver,
        )?;
        // キャンセルやエラーでは `?` で早期に抜けるので、ここに来るのは成功時だけ——
        // 中断された走査を「対象件数」として確認ダイアログへ出すと、実際より少ない数を
        // 見せてしまう（[`DuplicateScanJob::execute`] と同じ理由）。
        *self.collected.lock().unwrap_or_else(|e| e.into_inner()) = FilteredDeleteScan {
            files,
            unfinished_count: unfinished.len(),
        };
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ============================================================================
// 一覧の CSV/TSV エクスポート（#1366）
// ============================================================================

/// [`ExportListJob`] へ渡す対象 1 件。
pub struct ExportTarget {
    /// 出力する行の材料。
    pub item: FileItem,
    /// この行の所在。「パス」列（[`DisplayPathFn`](crate::application::list_export::DisplayPathFn)）
    /// の第 1 引数になり、配下の行の所在もここから組む。`item.path` は FS 境界のパスで、接続型
    /// FS・アーカイブではスキーム等を持たないので、所在は対象を確定する側が別に持つ（#2434）。
    pub location: VirtualPath,
    /// 再帰で配下へ降りるための `(FS, その FS 上のパス)`。`None` なら降りない
    /// ——合成一覧などで出所 FS を引けない対象がこれにあたる。
    pub source: Option<(Arc<dyn FileSystem>, PathBuf)>,
}

/// [`ExportListJob`] の結果。UI スレッドが完了時に読み出して完了トーストへ出す。
#[derive(Clone, Debug, Default)]
pub struct ExportOutcome {
    /// 書き出したデータ行数（見出し行は含まない）。
    pub rows: usize,
    /// 走査中に読めなかった／列挙できなかった枝の数。
    pub unreadable: usize,
}

/// 一覧のチェック行（または表示中全行）を CSV/TSV へ書き出すジョブ。
///
/// 読み取り（走査）と、宛先への書き込みの両方を行うが、**選択された既存の実体は変えない**
/// ——新しく作るのは出力ファイル 1 つだけなので、`FIND_DUPLICATES` /
/// `COLLECT_FILTERED_DELETE` と同じ理由で `GenericNoRefresh`（一覧は何も変わらないので
/// 再列挙しない）。
pub struct ExportListJob {
    pub targets: Vec<ExportTarget>,
    pub options: crate::application::list_export::ExportOptions,
    /// 「パス」列の作り方。トップレベルの行も配下の行も**項目そのもの**と、その行の所在から
    /// これで作る（[`DisplayPathFn`](crate::application::list_export::DisplayPathFn) の doc）。
    pub display_path: crate::application::list_export::DisplayPathFn,
    /// 出力先。保存ダイアログが `SIGDN_FILESYSPATH` で返す物理パスだけが来るので、
    /// `VirtualPath` ではなく `PathBuf` で持ち、書き出しも `std::fs` で行う。
    pub dest: PathBuf,
    /// 結果。UI スレッドが完了時に読み出す。
    pub outcome: Arc<Mutex<ExportOutcome>>,
}

/// 書き出しの途中経過。行は溜めずに 1 行ずつ一時ファイルへ書く（大きな一覧を全件メモリに
/// 積まないため——PR レビュー指摘）。
struct ExportSink<'a, W: std::io::Write> {
    out: W,
    options: &'a crate::application::list_export::ExportOptions,
    rows: usize,
    unreadable: usize,
}

/// 進捗の報告は `PROGRESS_EVERY` 行ごと（1 行ごとに文言を組むと、数百万行で無視できない）。
const EXPORT_PROGRESS_EVERY: usize = 256;

impl ExportListJob {
    /// 1 行を書く。**書く前にキャンセルを確かめる**——整形・書き込みの途中でも止められる。
    fn emit<W: std::io::Write>(
        &self,
        location: &VirtualPath,
        item: &FileItem,
        ctx: &JobContext,
        sink: &mut ExportSink<'_, W>,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let row = crate::application::list_export::ExportRow::from_item(
            item,
            (self.display_path)(location, item),
        );
        sink.out
            .write_all(&crate::application::list_export::render_row(
                &row,
                sink.options,
            ))?;
        sink.rows += 1;
        if sink.rows % EXPORT_PROGRESS_EVERY == 1 {
            Self::report_collecting(ctx, sink.rows);
        }
        Ok(())
    }

    /// 対象 1 件ぶんの行を書き、`options.recursive` なら配下を深さ優先で続ける
    /// （親の行の直後に子が並ぶ）。
    fn append_target<W: std::io::Write>(
        &self,
        target: &ExportTarget,
        ctx: &JobContext,
        sink: &mut ExportSink<'_, W>,
    ) -> Result<(), AppError> {
        self.emit(&target.location, &target.item, ctx, sink)?;
        if !self.options.recursive || !target.item.is_dir() || target.item.is_reparse_point() {
            return Ok(());
        }
        let Some((fs, path)) = &target.source else {
            return Ok(());
        };
        self.walk_children(fs.as_ref(), path, &target.location, ctx, sink)
    }

    /// `dir` 配下を深さ優先で列挙し、名前の大文字小文字を無視した順で書く。
    ///
    /// 子の FS 上のパスは列挙が返した `item.path` をそのまま使う（
    /// [`super::flatten_descend::list_children`] と同じ形——`path.join` のような自前の連結を
    /// しない。フラット id のクラウド FS（Google Drive / Box）では `path` を組み立てる手段が
    /// 無く、FS が返した値だけが次の階層へ降りる材料になる）。
    ///
    /// 子の所在は `dir_location.sibling_from_fs_path(&item.path)` で組む。`item.path` は FS 境界の
    /// パスなので、所在へ直さないと接続型 FS・アーカイブでスキームが落ちる（#2434）。
    ///
    /// 列挙に失敗した枝は `unreadable` を増やして飛ばし、走査は続ける（`DuplicateScanJob::walk`
    /// と同じ——1 枝の失敗でエクスポート全体を諦めない）。
    fn walk_children<W: std::io::Write>(
        &self,
        fs: &dyn FileSystem,
        dir: &Path,
        dir_location: &VirtualPath,
        ctx: &JobContext,
        sink: &mut ExportSink<'_, W>,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut listing = VecSink::default();
        match fs.list_directory(dir, &mut listing, Some(ctx.cancellation_token)) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) => {
                log::warn!("エクスポートの列挙に失敗（この枝は飛ばす）: {dir:?}: {e}");
                sink.unreadable += 1;
                return Ok(());
            }
        }

        let mut children: Vec<FileItem> = listing
            .items
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir)
            .collect();
        children.sort_by_key(|item| item.name.to_lowercase());

        for item in children {
            let loc = dir_location.sibling_from_fs_path(&item.path);
            self.emit(&loc, &item, ctx, sink)?;
            if item.is_dir() && !item.is_reparse_point() {
                self.walk_children(fs, &item.path, &loc, ctx, sink)?;
            }
        }
        Ok(())
    }

    /// 総数は走査が終わるまで分からないので、「見つけた件数」を分母として報告する
    /// （`UnblockJob::walk` と同じ形。`total_items=1` / `processed_items` を件数として扱う）。
    fn report_collecting(ctx: &JobContext, found: usize) {
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: found,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: crate::fl!("export-list-progress-collecting", count = found),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

impl FileJob for ExportListJob {
    fn op_type(&self) -> usize {
        file_op::EXPORT_LIST
    }

    /// 走査と出力ファイルの作成のみで、既存の実体を書き換えないので他のファイル操作を
    /// ブロックすべきでない（`DuplicateScanJob` / `FilteredDeleteScanJob` と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    /// 一時ファイルへ 1 行ずつ書いてから `dest` へ差し替える。**中断・失敗時は `dest` に
    /// 何も残さない**——途中で `?` で抜けると `NamedTempFile` の drop が一時ファイルを消す。
    /// 書き込みの途中経過を見せると、壊れた（あるいは古い）出力を正しい結果と誤認する。
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        use std::io::Write;

        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        // 一時ファイルは必ず `dest` と同じフォルダーに作る——別のボリュームだと `persist`
        // （rename）が跨げない。親の無い相対名は今のフォルダーが置き場所になる。
        let parent = self
            .dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        // 直接の書き込みなので昇格できない。アクセス拒否は専用の文言へ（#2343）。
        let denied = |e: std::io::Error| {
            crate::infrastructure::local_filesystem::write_denied::admin_required_or(
                AppError::Io(e),
                &self.dest,
            )
        };
        // 一時ファイルの作成の失敗は `tempfile` が os error を包むので、種別で写す（#2725）。
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| {
            crate::infrastructure::local_filesystem::write_denied::temp_file_denied_or(
                e, &self.dest,
            )
        })?;
        let (rows, unreadable) = {
            let mut sink = ExportSink {
                out: std::io::BufWriter::new(tmp.as_file_mut()),
                options: &self.options,
                rows: 0,
                unreadable: 0,
            };
            sink.out
                .write_all(&crate::application::list_export::render_header(
                    &self.options,
                ))?;
            for target in &self.targets {
                self.append_target(target, ctx, &mut sink)?;
            }
            sink.out.flush()?;
            (sink.rows, sink.unreadable)
        };
        Self::report_collecting(ctx, rows);
        // 同期の前後でも確かめる（遅い NAS では `sync_all` が長い）。確定（`persist`）の前に
        // 止められたなら、一時ファイルを捨てて宛先には触れない。
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        tmp.as_file().sync_all()?;
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        tmp.persist(&self.dest).map_err(|e| denied(e.error))?;

        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) =
            ExportOutcome { rows, unreadable };
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.dest)],
            None,
        ))
    }
}

// ============================================================================
// フォルダー構造のコピー（#1365）
// ============================================================================

/// [`CopyDirTreeJob`] へ渡す起点 1 件。
pub struct DirTreeRoot {
    /// 出力の相対パスの先頭になる名前（`emit_self` のとき、この起点自身の行にもなる）。
    /// 一覧の行・ツリーのノードの表示名で、`path` から引き算で作らない。
    pub name: String,
    /// 配下を列挙する FS。
    pub fs: Arc<dyn FileSystem>,
    /// 列挙の起点の FS 上のパス（FS 境界形）。
    pub path: PathBuf,
    /// 起点自身の行を出すか。選択フォルダーは出し、「カレントの配下全体」ではカレント自身を出さない。
    pub emit_self: bool,
    /// 配下へ降りるか。reparse point の起点は行だけ出して降りない（配下の判定と同じ規則）。
    pub descend: bool,
}

/// [`CopyDirTreeJob`] の結果。UI スレッドが完了時に読み出してクリップボードへ載せる。
#[derive(Clone, Debug, Default)]
pub struct CopyDirTreeOutcome {
    /// 相対パスの行（`\` 区切り、深さ優先、同じ親の下は名前の小文字順）。
    pub lines: Vec<String>,
    /// 列挙に失敗して飛ばした枝の数。
    pub unreadable: usize,
}

/// 配下のフォルダーだけを相対パスの行として集めるジョブ（クリップボードへ載せるのは UI 側）。
///
/// 読み取りのみ（`ExportListJob` と同じ理由で `GenericNoRefresh` / Concurrent レーン）。走査の規則は
/// [`ExportListJob::walk_children`] と同じ——深さ優先、名前の小文字順、`..` 除外、reparse point へは
/// 降りない（行自体は出す）、子の FS 上のパスは列挙が返した `item.path` をそのまま使う、枝の
/// 列挙失敗は `unreadable` に数えて続行する。**違いはファイルを出さないことだけ。**
///
/// 相対パスは**辿った名前を `\` で連結して作る**。ID ベースの FS（Google Drive / Box）では
/// `item.path` が名前の連なりではなく、パスの引き算では作れない。区切りは FS を問わず `\`
/// （貼り付け先の新規フォルダー作成が階層として読む綴りに揃える）。
///
/// 中断・失敗時は `outcome` へ何も書かない（途中までの一覧を完全な構造として載せない）。
pub struct CopyDirTreeJob {
    pub roots: Vec<DirTreeRoot>,
    pub outcome: Arc<Mutex<CopyDirTreeOutcome>>,
}

impl CopyDirTreeJob {
    /// `dir` 配下のフォルダーを `prefix` からの相対パスで `lines` へ足す。`prefix` が空なら
    /// 行は子の名前から始まる。
    fn walk(
        fs: &dyn FileSystem,
        dir: &Path,
        prefix: &str,
        ctx: &JobContext,
        out: &mut CopyDirTreeOutcome,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut listing = VecSink::default();
        match fs.list_directory(dir, &mut listing, Some(ctx.cancellation_token)) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) => {
                log::warn!("フォルダー構造の列挙に失敗（この枝は飛ばす）: {dir:?}: {e}");
                out.unreadable += 1;
                return Ok(());
            }
        }

        let mut children: Vec<FileItem> = listing
            .items
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir && item.is_dir())
            .collect();
        children.sort_by_key(|item| item.name.to_lowercase());

        for item in children {
            let rel = if prefix.is_empty() {
                item.name.clone()
            } else {
                format!("{prefix}\\{}", item.name)
            };
            out.lines.push(rel.clone());
            if out.lines.len() % EXPORT_PROGRESS_EVERY == 1 {
                ExportListJob::report_collecting(ctx, out.lines.len());
            }
            if !item.is_reparse_point() {
                Self::walk(fs, &item.path, &rel, ctx, out)?;
            }
        }
        Ok(())
    }
}

impl FileJob for CopyDirTreeJob {
    fn op_type(&self) -> usize {
        file_op::COPY_DIR_TREE
    }

    /// 読み取りのみで他のファイル操作をブロックすべきでない（`ExportListJob` と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut out = CopyDirTreeOutcome::default();
        for root in &self.roots {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let prefix = if root.emit_self {
                out.lines.push(root.name.clone());
                root.name.as_str()
            } else {
                ""
            };
            // 選んだ起点そのものがジャンクション / フォルダーのシンボリックリンクなら、子と同じく
            // 行だけを出して降りない。`walk` の判定は列挙した子にしか効かず、ツリーのノードは
            // reparse 属性を持たないので、起点はここで実体を引いて確かめる（一覧の行は呼び出し側が
            // `descend` に畳んであるが、引き直しても結論は同じ）。起点を出さない「カレントの配下
            // 全体」は利用者が既にその中に居るので確かめない。引けなければ従来どおり降りる
            // （列挙の失敗は `walk` が数える）。
            let is_link = root.emit_self
                && root
                    .fs
                    .get_item(&root.path)
                    .is_ok_and(|item| item.is_reparse_point());
            if root.descend && !is_link {
                Self::walk(root.fs.as_ref(), &root.path, prefix, ctx, &mut out)?;
            }
        }
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = out;
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ============================================================================
// 内容比較（#1349）
// ============================================================================

use crate::application::folder_compare::{ContentComparePair, ContentCompareResult};

/// 逆ペインにも同名・同サイズの相手が居るファイルの組を受け取り、内容が一致するかを
/// バックグラウンドで調べるジョブ（#1349）。
///
/// マーク条件の 3 つ目（「内容が一致」）の判定は読み取りを伴うため、他の 2 条件
/// （`exists` / `same_name_size`。`FolderIndex::diff_of` が索引の材料だけで判定する）とは違い
/// ジョブに切り出してある。判定結果は [`FolderIndex::record_content_equal`] へ流し込んでから
/// 通常のマーク経路を通す（UI からの呼び出し・完了処理は presentation 層の担当）。
///
/// 読み取りしかしないので `Concurrent` レーン（`DuplicateScanJob` と同じ理由——ファイル操作を
/// ブロックすべきでない）。比較は `DuplicateScanJob` と同じ SHA-256（[`DUPLICATE_HASH`]）の
/// 段階比較（先頭 [`PARTIAL_HASH_BYTES`] バイト → 必要なら全体）で、1 組ごとに完結する
/// （`DuplicateScanJob` のようなサイズ群へのグループ化は無い——組は既に呼び出し側が
/// 同名・同サイズへ絞り込んで渡してくる）。
///
/// **1 件の失敗でバッチを捨てない。** 読めなかった組は `unreadable` へ数えて続行し、
/// キャンセルのときだけ中断する（中断時は `collected` へ何も書かない——途中結果を
/// マークに使わせない）。
pub struct ContentCompareJob {
    pub pairs: Vec<ContentComparePair>,
    /// 自ペイン側の出所 FS。
    pub own_fs: Arc<dyn FileSystem>,
    /// 逆ペイン側の出所 FS（自ペインと異なりうる。ローカル×クラウド等）。
    pub other_fs: Arc<dyn FileSystem>,
    /// 収集先。UI スレッドが完了時に読み出す。
    pub collected: Arc<Mutex<ContentCompareResult>>,
}

/// 進捗の記帳（[`ContentCompareJob`] 専用）。`DuplicateProgress` と同じ考え方——各組につき
/// 「両側のサイズの合計（= `size * 2`）」ぶんを生涯で 1 回だけ積む。先頭段で読んだぶんを
/// 全体段で読み直しても記帳は 1 回きりなので、割合は単調増加のまま総量へ到達する。
///
/// 読めなかった組は記帳が総量に届かないことがあるため、ジョブの最後で総量へ強制的に
/// 合わせて 1 回報告する（[`ContentCompareJob::execute`]）。
struct ContentCompareProgress<'a, 'b> {
    ctx: &'a JobContext<'b>,
    total_items: usize,
    total_bytes: u64,
    /// 記帳済みバイト数。
    done: AtomicU64,
    /// 運命が確定した組の数。
    settled: AtomicUsize,
}

impl ContentCompareProgress<'_, '_> {
    /// 現在の記帳量に「読み出し中の組の進み」を足して報告する。
    fn report(&self, in_flight: u64, name: &str) {
        (self.ctx.progress)(ProgressInfo {
            total_items: self.total_items,
            processed_items: self.settled.load(Ordering::Relaxed),
            total_bytes: self.total_bytes,
            processed_bytes: (self.done.load(Ordering::Relaxed) + in_flight).min(self.total_bytes),
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Job,
        });
    }

    fn credit(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    /// 組 1 件を「調べ終えた」と数え、その場で報告する。
    fn note_item(&self, name: &str) {
        self.settled.fetch_add(1, Ordering::Relaxed);
        self.report(0, name);
    }
}

impl ContentCompareJob {
    /// 1 ファイルを（`limit` があれば先頭だけ）ハッシュする。`DuplicateScanJob::hash_file` と
    /// 同じ形だが、自ペイン・逆ペインで出所 FS が異なりうるため `fs` を引数で受ける。
    fn hash_one(
        fs: &Arc<dyn FileSystem>,
        path: &Path,
        limit: Option<u64>,
        ctx: &JobContext,
        progress: &dyn Fn(u64),
    ) -> Result<HashOutcome, AppError> {
        let mut reader = match limit {
            Some(l) => fs.open_read_bounded(path, l, Some(ctx.cancellation_token))?,
            None => fs.open_read(path)?,
        };
        hash_stream(
            reader.as_mut(),
            &[DUPLICATE_HASH],
            limit,
            Some(ctx.cancellation_token),
            progress,
        )
    }

    /// 第 2 段（全体ハッシュ）で 1 組を確定する。先頭ぶんは呼び出し側が既に記帳済みなので、
    /// ここでは残り（`size - head`）だけを両側ぶん記帳する。
    fn compare_whole(
        &self,
        pair: &ContentComparePair,
        ctx: &JobContext,
        p: &ContentCompareProgress,
        result: &mut ContentCompareResult,
    ) -> Result<(), AppError> {
        let head = pair.size.min(PARTIAL_HASH_BYTES);

        let own_outcome = Self::hash_one(&self.own_fs, &pair.own_path, None, ctx, &|n| {
            p.report(n.saturating_sub(head), &pair.name)
        });
        let own_outcome = match own_outcome {
            Ok(o) => o,
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // 自側が読めなければ結論は「比較できない」で決まる。相手を全量読むのは無駄で、
            // クラウドなら丸ごと転送することになる。記帳は相手の残りぶんまで済ませる。
            Err(e) => {
                log::warn!(
                    "内容比較の全体ハッシュに失敗: {}: {e}",
                    pair.own_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
                p.credit(pair.size.saturating_sub(head).saturating_mul(2));
                return Ok(());
            }
        };
        p.credit(pair.size.saturating_sub(head));

        let other_outcome = Self::hash_one(&self.other_fs, &pair.other_path, None, ctx, &|n| {
            p.report(n.saturating_sub(head), &pair.name)
        });
        if let Err(AppError::OperationCancelled) = other_outcome {
            return Err(AppError::OperationCancelled);
        }
        p.credit(pair.size.saturating_sub(head));

        match other_outcome {
            Ok(t) => {
                if own_outcome.get(DUPLICATE_HASH) == t.get(DUPLICATE_HASH) {
                    result.equal.push(pair.own_path.clone());
                }
            }
            Err(e) => {
                log::warn!(
                    "内容比較の全体ハッシュに失敗: {}: {e}",
                    pair.other_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
            }
        }
        Ok(())
    }

    /// 1 組を段階比較で判定する。`Err(OperationCancelled)` はそのまま呼び出し側へ返す
    /// （途中結果を `collected` へ書かせないため、ここでは何も積まない）。
    fn compare_pair(
        &self,
        pair: &ContentComparePair,
        ctx: &JobContext,
        p: &ContentCompareProgress,
        result: &mut ContentCompareResult,
    ) -> Result<(), AppError> {
        let head = pair.size.min(PARTIAL_HASH_BYTES);
        p.report(0, &pair.name);

        let own_head = Self::hash_one(
            &self.own_fs,
            &pair.own_path,
            Some(PARTIAL_HASH_BYTES),
            ctx,
            &|n| p.report(n.min(head), &pair.name),
        );
        let own_outcome = match own_head {
            Ok(o) => {
                p.credit(head);
                Some(o)
            }
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // 「先頭だけ読めない」形式（RAR。#1094）は読み取り失敗ではない。先頭比較を
            // 諦めて全体で比べる（下の `None` 分岐）。先頭ぶんはこの後の全体ハッシュで
            // 必ず読む分なので、ここで記帳しておく（`DuplicateScanJob::hash_heads` と同じ）。
            Err(AppError::ArchiveEntryTooLarge(_)) => {
                p.credit(head);
                None
            }
            Err(e) => {
                log::warn!(
                    "内容比較の先頭ハッシュに失敗: {}: {e}",
                    pair.own_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
                p.note_item(&pair.name);
                return Ok(());
            }
        };

        let other_head = Self::hash_one(
            &self.other_fs,
            &pair.other_path,
            Some(PARTIAL_HASH_BYTES),
            ctx,
            &|n| p.report(n.min(head), &pair.name),
        );
        let other_outcome = match other_head {
            Ok(o) => {
                p.credit(head);
                Some(o)
            }
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(AppError::ArchiveEntryTooLarge(_)) => {
                p.credit(head);
                None
            }
            Err(e) => {
                log::warn!(
                    "内容比較の先頭ハッシュに失敗: {}: {e}",
                    pair.other_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
                p.note_item(&pair.name);
                return Ok(());
            }
        };

        match (own_outcome, other_outcome) {
            (Some(own), Some(other)) if own.get(DUPLICATE_HASH) != other.get(DUPLICATE_HASH) => {
                // 先頭からして違う。全体を読むまでもなく不一致。読まずに済んだ残りも
                // ここで記帳する——積み残すと、先頭で決着する組が続く間バーが進まず、
                // 最後の帳尻合わせで一気に跳ねる。
                p.credit(pair.size.saturating_sub(head).saturating_mul(2));
            }
            (Some(own), Some(other)) if !own.truncated && !other.truncated => {
                // 両側とも打ち切らずに読み切った＝先頭ハッシュが既に全体ハッシュ。
                result.equal.push(pair.own_path.clone());
            }
            _ => {
                // 先頭が同じだけ（打ち切りあり）か、どちらかが「先頭だけ読めない」対象。
                // 全体を読んで確かめる。
                self.compare_whole(pair, ctx, p, result)?;
            }
        }
        p.note_item(&pair.name);
        Ok(())
    }
}

impl FileJob for ContentCompareJob {
    fn op_type(&self) -> usize {
        file_op::COMPARE_CONTENT
    }

    /// 読み取りのみで、他のファイル操作をブロックすべきでない（`DuplicateScanJob` と同じ理由）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let p = ContentCompareProgress {
            ctx,
            total_items: self.pairs.len(),
            total_bytes: self
                .pairs
                .iter()
                .map(|pair| pair.size.saturating_mul(2))
                .sum(),
            done: AtomicU64::new(0),
            settled: AtomicUsize::new(0),
        };

        let mut result = ContentCompareResult::default();
        for pair in &self.pairs {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            self.compare_pair(pair, ctx, &p, &mut result)?;
        }

        // 読めなかった組があると個々の記帳だけでは総量に届かないことがあるため、
        // 完了の最後に総量へ合わせて報告し直す（`DuplicateProgress::sync_to` と同じ理由）。
        p.done.store(p.total_bytes, Ordering::Relaxed);
        p.settled.store(p.total_items, Ordering::Relaxed);
        p.report(0, "");

        *self.collected.lock().unwrap_or_else(|e| e.into_inner()) = result;
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

#[cfg(test)]
mod rename_job_tests {
    use super::*;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    /// #2353: 既存の `b.txt` へ改名すると、シェルは衝突回避で `b (2).txt` を付ける。`RenameJob` が
    /// その実宛先を `transfer_undo` へ載せ、それで Undo すれば自分のファイルが `a.txt` に戻る。
    /// 計画上の `b.txt` で戻すと、衝突した他人のファイル（OTHER）が `a.txt` になる。
    #[test]
    fn rename_job_undo_restores_own_file_not_the_colliding_one() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        std::fs::write(&a, b"MINE").unwrap();
        std::fs::write(&b, b"OTHER").unwrap();
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());

        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        RenameJob {
            target: a.clone(),
            new_name: "b.txt".to_string(),
            intent: crate::domain::file_system::RenameIntent::NewName,
            fs: fs.clone(),
            hwnd: None,
        }
        .execute(&ctx)
        .expect("rename");

        let info = ctx.transfer_undo.borrow_mut().take().expect("実宛先が載る");
        assert!(info.clean);
        let (old, actual) = info.items[0].clone();
        assert_eq!(old, a);
        assert_ne!(actual, b, "計画上の名前は他人のファイル");
        assert_eq!(std::fs::read(&actual).unwrap(), b"MINE");
        assert_eq!(std::fs::read(&b).unwrap(), b"OTHER");

        // 実宛先で Undo 相当（`new_path` を旧名へ戻す）。
        fs.as_writable()
            .unwrap()
            .rename(&actual, "a.txt", None)
            .expect("undo");
        assert_eq!(std::fs::read(&a).unwrap(), b"MINE");
        assert_eq!(std::fs::read(&b).unwrap(), b"OTHER");
    }

    /// #2353: 実宛先を報告しない FS（既定の逐次実装）では `transfer_undo` を載せない。ここで計画上の
    /// パスを組んで載せると、ID ベースの FS で投入側の組み方（`submit_single_rename`）を上書きし、
    /// Undo 記録が別の `new_path` になる。
    #[test]
    fn rename_job_carries_nothing_when_the_fs_does_not_report_the_destination() {
        let fs: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        RenameJob {
            target: PathBuf::from("C:\\d\\a.txt"),
            new_name: "b.txt".to_string(),
            intent: crate::domain::file_system::RenameIntent::NewName,
            fs,
            hwnd: None,
        }
        .execute(&ctx)
        .expect("rename");
        assert!(ctx.transfer_undo.borrow().is_none());
    }
}

#[cfg(test)]
mod transfer_undo_accumulator_tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;

    /// #2521: `add_native` は上書き（既存物への着地）をした項目の出所だけを `overwritten` に積む。
    /// 判定を外す・逆にすると、利用者の既存物を Undo 側へ移さない判断材料が壊れる。
    #[test]
    fn add_native_records_overwritten_sources() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let dests = vec![
            TransferDest {
                src: PathBuf::from("C:\\src\\over.txt"),
                dest: PathBuf::from("C:\\dest\\over.txt"),
                overwrote: true,
            },
            TransferDest {
                src: PathBuf::from("C:\\src\\fresh.txt"),
                dest: PathBuf::from("C:\\dest\\fresh.txt"),
                overwrote: false,
            },
        ];
        let paths = vec![
            PathBuf::from("C:\\src\\over.txt"),
            PathBuf::from("C:\\src\\fresh.txt"),
        ];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(&src_fs, &paths, dests);
        assert_eq!(acc.overwritten, vec![PathBuf::from("C:\\src\\over.txt")]);
        assert!(acc.overwrote);
        assert_eq!(acc.items.len(), 2);
    }

    fn dest(src: &str, dest: &str) -> TransferDest {
        TransferDest {
            src: PathBuf::from(src),
            dest: PathBuf::from(dest),
            overwrote: false,
        }
    }

    /// #2528: 無人モードが衝突したフォルダーへ降りて子がちょうど 1 件だと、件数はそろうが実績の
    /// 左は投入した出所自身ではない（降りた子）。既存フォルダーへの結合なので非 clean・上書き扱い。
    /// 件数だけで見ると clean のまま通り、Redo が子を宛先直下へ落とす（移動なら Undo が出所の
    /// 直下へ戻す）。
    #[test]
    fn add_native_marks_a_descended_single_child_as_merge() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let paths = vec![PathBuf::from("C:\\src\\d")];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(
            &src_fs,
            &paths,
            vec![dest("C:\\src\\d\\x.txt", "C:\\dest\\d\\x.txt")],
        );
        assert!(!acc.clean, "降りた子 1 件は件数がそろっても clean ではない");
        assert!(
            acc.overwrote,
            "既存フォルダーへの結合は上書きと同じく部分記録も抑止する"
        );
        assert!(
            acc.overwritten.is_empty(),
            "項目単位の着地には積まない（Redo の子への展開が子を除外する）"
        );
        assert_eq!(acc.items.len(), 1);
    }

    /// #2528: ［スキップ］で減った分と降りて増えた分が相殺して件数がそろう形も非 clean。
    #[test]
    fn add_native_marks_merge_when_skip_evens_the_count() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let paths = vec![PathBuf::from("C:\\src\\d"), PathBuf::from("C:\\src\\f.txt")];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(
            &src_fs,
            &paths,
            vec![
                dest("C:\\src\\d\\x.txt", "C:\\dest\\d\\x.txt"),
                dest("C:\\src\\f.txt", "C:\\dest\\f.txt"),
            ],
        );
        assert!(!acc.clean);
        assert!(acc.overwrote);
    }

    /// #2528: トップレベル項目自身の別名着地（両方残す）は出所自身が実績に載るので clean のまま。
    /// 判定を締めすぎると、取り消せるコピーまで Undo 対象から落ちる。
    #[test]
    fn add_native_keeps_a_renamed_top_level_landing_clean() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let paths = vec![PathBuf::from("C:\\src\\f.txt")];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(
            &src_fs,
            &paths,
            vec![dest("C:\\src\\f.txt", "C:\\dest\\f - コピー.txt")],
        );
        assert!(acc.clean);
        assert!(!acc.overwrote);
    }

    fn outcome(src: &str, kind: ItemOutcomeKind) -> ItemOutcome {
        ItemOutcome {
            src: PathBuf::from(src),
            kind,
            descendants: Vec::new(),
        }
    }

    /// #2532: ストリーミング経路で既存物へ着地した項目（`Landed`）は、実績に載せたうえで項目単位の
    /// `overwritten` に積み、非可逆・上書き扱いにする。普通に運べた項目は `overwritten` に入らない。
    /// 落ちる条件: `Landed` を `Copied` と同じに畳む（移動の Undo / Redo の分割が結合した項目を
    /// 「済み」として向こう側へ移し、次の取り消しが利用者の既存フォルダーを中身ごと運ぶ）／実績から
    /// 落とす（`split_move` が「残る」と読み、元のスタックに居残った記録が次の操作で同じ結合を
    /// やり直す）。
    #[test]
    fn add_streaming_records_landed_items_as_overwritten() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let outcomes = vec![
            outcome(
                "C:\\src\\a",
                ItemOutcomeKind::Landed {
                    dest: PathBuf::from("/D/a"),
                },
            ),
            outcome(
                "C:\\src\\b",
                ItemOutcomeKind::Copied {
                    dest: PathBuf::from("/D/b"),
                },
            ),
        ];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming(&src_fs, &outcomes);
        assert_eq!(acc.overwritten, vec![PathBuf::from("C:\\src\\a")]);
        assert!(!acc.clean, "既存物への着地は取り消せる転送ではない");
        assert!(acc.overwrote, "部分記録（#544）も抑止する");
        assert_eq!(
            acc.items,
            vec![
                (PathBuf::from("C:\\src\\a"), PathBuf::from("/D/a")),
                (PathBuf::from("C:\\src\\b"), PathBuf::from("/D/b")),
            ],
            "着地した項目も実績に載る（Undo / Redo の分割が「残る」と読まないため）"
        );
    }

    /// #2633: 途中で失敗した項目が宛先に何かを残した（`Failed { wrote: true }`）ときは、取り消せる記録
    /// （`items`）には載せず、実変更の旗 `changed_any` だけを立てる。何も書いていなければ立てない。
    /// 落ちる条件: `Failed` を無視する（Redo が捨てられず、残した物があるのに古い Redo が生き残る）／
    /// `items` に載せる（コピーは残した物の着地を持たず、移動は出所が残るので戻すと衝突する）／
    /// `wrote` を見ずに常に立てる（何も書いていない失敗でも Redo を捨てる）。
    #[test]
    fn add_streaming_failed_with_writes_marks_changed_any() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming(
            &src_fs,
            &[outcome(
                "C:\\src\\a",
                ItemOutcomeKind::Failed { wrote: true },
            )],
        );
        assert!(acc.changed_any, "残した物が実変更として数えられない");
        assert!(
            acc.items.is_empty(),
            "失敗した項目は取り消せる記録に載らない"
        );
        assert!(!acc.clean, "途中で失敗した転送は完全コピーではない");

        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming(
            &src_fs,
            &[outcome(
                "C:\\src\\a",
                ItemOutcomeKind::Failed { wrote: false },
            )],
        );
        assert!(!acc.changed_any, "何も書いていない失敗が実変更になっている");
        assert!(acc.items.is_empty());
    }

    /// #2532: 着地の無いストリーミングの実績は従来どおり clean で、`overwritten` は空。
    /// 落ちる条件: 着地の判定を締めすぎて、取り消せる FS 跨ぎの移動まで Undo 対象から落とす。
    #[test]
    fn add_streaming_without_landing_stays_clean() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming(
            &src_fs,
            &[outcome(
                "C:\\src\\b",
                ItemOutcomeKind::Copied {
                    dest: PathBuf::from("/D/b"),
                },
            )],
        );
        assert!(acc.clean);
        assert!(!acc.overwrote);
        assert!(acc.overwritten.is_empty());
    }

    /// #2532: 既存物へ着地した項目も配下まで残らず運んだので、Move は出所を消す。出所が残る扱い
    /// （`sources_kept_by_conversion`）にも入らない。落ちる条件: `Landed` を「消さない」側へ倒す
    /// （移動したのに出所が残り、`move_source_retained` で記録も取れなくなる）。
    #[test]
    fn landed_sources_are_deleted_by_move_and_not_retained() {
        let outcomes = vec![outcome(
            "C:\\src\\a",
            ItemOutcomeKind::Landed {
                dest: PathBuf::from("/D/a"),
            },
        )];
        assert!(sources_kept_by_conversion(&outcomes).is_empty());
        assert_eq!(
            sources_safe_to_delete(outcomes),
            vec![PathBuf::from("C:\\src\\a")]
        );
    }
}

/// #2528: 無人モードの降下を実 FS のジョブで通す。降りたフォルダーの子が 1 件だけでも、記録は
/// 取り消せる転送（clean）にならないこと。
#[cfg(test)]
mod unattended_descend_undo_tests {
    use super::*;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    /// 宛先に同名フォルダー `d`（中身 `keep.txt`）、出所 `d` は子 `x.txt` の 1 件だけ。
    fn layout(tmp: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(src.join("d")).unwrap();
        std::fs::create_dir_all(dest.join("d")).unwrap();
        std::fs::write(src.join("d").join("x.txt"), b"X").unwrap();
        std::fs::write(dest.join("d").join("keep.txt"), b"KEEP").unwrap();
        (src, dest)
    }

    fn source(path: PathBuf, fs: &Arc<dyn FileSystem>) -> TransferSource {
        TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            name: "d".into(),
            path,
            fs: fs.clone(),
            rel_dir: Vec::new(),
        }
    }

    fn run(job: &dyn FileJob) -> TransferUndoInfo {
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx).expect("transfer");
        ctx.transfer_undo.borrow_mut().take().expect("実績が載る")
    }

    #[test]
    fn copy_job_unattended_descend_into_single_child_is_not_undoable() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let (src, dest) = layout(&tmp);
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let info = run(&CopyJob {
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: Some(UnattendedPolicy::Skip),
            timestamp_tolerance: Default::default(),
            items: vec![source(src.join("d"), &fs)],
            dest: dest.clone(),
            dest_fs: fs.clone(),
            hwnd: None,
            verify: false,
        });
        assert!(
            dest.join("d").join("x.txt").exists(),
            "前提: 降りて子を運んだ"
        );
        assert_eq!(
            info.items.len(),
            1,
            "前提: 実績は降りた子 1 件（件数がそろう）"
        );
        assert!(
            !info.clean,
            "既存フォルダーへの結合は取り消せる転送ではない"
        );
        assert!(info.overwrote);
    }

    #[test]
    fn move_job_unattended_descend_into_single_child_is_not_undoable() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let (src, dest) = layout(&tmp);
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let info = run(&MoveJob {
            verify: false,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: Some(UnattendedPolicy::KeepBoth),
            timestamp_tolerance: Default::default(),
            items: vec![source(src.join("d"), &fs)],
            dest: dest.clone(),
            dest_fs: fs.clone(),
            hwnd: None,
        });
        assert!(
            dest.join("d").join("x.txt").exists(),
            "前提: 降りて子を運んだ"
        );
        assert_eq!(
            info.items.len(),
            1,
            "前提: 実績は降りた子 1 件（件数がそろう）"
        );
        assert!(
            !info.clean,
            "既存フォルダーへの結合は取り消せる転送ではない"
        );
        assert!(info.overwrote);
    }
}

/// #2532: FS 跨ぎ（ストリーミング経路）の移動を実 FS のジョブで通す。宛先の既存物へ着地した
/// トップレベル項目が `overwritten` に載り、記録が取り消せる転送（clean）にならないこと。
///
/// 出所と宛先を**別インスタンス**の `LocalFileSystem` にしてストリーミング経路を強制する
/// （`use_native_transfer` はインスタンス同一性で見る）。実クラウドが要らず、`create_dir` が既存で
/// 失敗して合成パスへ続ける実際の振る舞い（`AlreadyExists`）をそのまま通せる。出所の削除は
/// ごみ箱送りなので、一時ディレクトリは掃き出しつきの [`crate::tests::recycle_bin::temp_dir`]。
#[cfg(test)]
mod streaming_landing_undo_tests {
    use super::*;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    fn source(path: PathBuf, fs: &Arc<dyn FileSystem>) -> TransferSource {
        let name = path
            .file_name()
            .expect("名前がある")
            .to_string_lossy()
            .into_owned();
        TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            name,
            path,
            fs: fs.clone(),
            rel_dir: Vec::new(),
        }
    }

    /// `src_path` を `dest` へストリーミング経路で移動し、完了時の実績を返す。衝突の確認には
    /// `NoopJobUiDelegate`（常に［上書き］）が答える。
    fn run_move(src_path: PathBuf, dest: PathBuf) -> TransferUndoInfo {
        let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let dest_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        assert!(
            !crate::domain::file_system::is_same_filesystem(src_fs.as_ref(), dest_fs.as_ref()),
            "前提: 別インスタンスなのでネイティブ転送でなくストリーミング経路を通る"
        );
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        MoveJob {
            verify: false,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            items: vec![source(src_path, &src_fs)],
            dest,
            dest_fs,
            hwnd: None,
        }
        .execute(&ctx)
        .expect("transfer");
        ctx.transfer_undo.borrow_mut().take().expect("実績が載る")
    }

    /// 宛先に同名フォルダー `a`（利用者の `keep.txt` 入り）がある状態で `src\a` を移動すると、
    /// 既存フォルダーへの結合になる。実績には載るが `overwritten` にも載り、clean ではない。
    /// 落ちる条件（修正前の実装）: 結合が `Copied` に畳まれて clean のまま可逆 Move になり、次の
    /// `Z` が利用者の `keep.txt` ごと `D\a` を出所へ運ぶ（#2532 の実機再現と同じ形）。
    #[test]
    fn move_job_streaming_into_existing_folder_records_landing() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = crate::tests::recycle_bin::temp_dir();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(src.join("a")).unwrap();
        std::fs::create_dir_all(dest.join("a")).unwrap();
        std::fs::write(src.join("a").join("x.txt"), b"X").unwrap();
        std::fs::write(dest.join("a").join("keep.txt"), b"KEEP").unwrap();

        let info = run_move(src.join("a"), dest.clone());

        assert!(
            dest.join("a").join("x.txt").exists() && dest.join("a").join("keep.txt").exists(),
            "前提: 既存フォルダーへ結合した"
        );
        assert!(
            !src.join("a").exists(),
            "前提: 出所は消えた（移動が完了した）"
        );
        assert_eq!(info.items.len(), 1, "結合した項目も実績に載る");
        assert_eq!(
            info.overwritten,
            vec![src.join("a")],
            "既存フォルダーへの結合を項目単位の着地として積む"
        );
        assert!(!info.clean, "結合は取り消せる転送ではない");
        assert!(info.overwrote);
    }

    /// トップレベルのファイルを［上書き］した移動も、項目単位の着地として積む。
    /// 落ちる条件: 上書きをジョブ全体の `ConflictResolver::overwrote` だけで表し、
    /// `overwritten` が空のまま（Undo / Redo の分割がどの項目を外すか分からない）。
    #[test]
    fn move_job_streaming_overwriting_a_top_level_file_records_landing() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = crate::tests::recycle_bin::temp_dir();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(src.join("f.txt"), b"NEW").unwrap();
        std::fs::write(dest.join("f.txt"), b"OLD").unwrap();

        let info = run_move(src.join("f.txt"), dest.clone());

        assert_eq!(
            std::fs::read(dest.join("f.txt")).unwrap(),
            b"NEW",
            "前提: ［上書き］で運んだ"
        );
        assert_eq!(info.overwritten, vec![src.join("f.txt")]);
        assert!(!info.clean);
        assert!(info.overwrote);
    }

    /// 対照: 宛先に同名が無ければ従来どおり clean で、`overwritten` は空。
    /// 落ちる条件: 既存の確かめ方を誤って（作った直後の自分のフォルダーを見る等）、取り消せる
    /// FS 跨ぎの移動まで Undo 対象から落とす。
    #[test]
    fn move_job_streaming_into_fresh_folder_stays_clean() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = crate::tests::recycle_bin::temp_dir();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(src.join("a")).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(src.join("a").join("x.txt"), b"X").unwrap();

        let info = run_move(src.join("a"), dest.clone());

        assert!(dest.join("a").join("x.txt").exists(), "前提: 運んだ");
        assert!(info.clean, "新しく作ったフォルダーへの移動は取り消せる");
        assert!(!info.overwrote);
        assert!(info.overwritten.is_empty());
        assert_eq!(info.items, vec![(src.join("a"), dest.join("a"))]);
    }
}

#[cfg(test)]
mod role_resolve_job_tests {
    use super::*;
    use crate::application::roles_updater::RoleValue;
    use std::sync::atomic::AtomicUsize;

    /// `resolve_cancellable` だけを実装し、受け取ったフラグのアドレスを記録するリゾルバ。
    struct RecordingResolver {
        seen: AtomicUsize,
    }

    impl RoleResolver for RecordingResolver {
        fn resolve(&self, _item: &RoleItem, _kind: RoleKind) -> Result<RoleValue, AppError> {
            panic!("RoleResolveJob は resolve_cancellable を呼ぶこと");
        }
        fn resolve_cancellable(
            &self,
            _item: &RoleItem,
            _kind: RoleKind,
            cancel: &AtomicBool,
        ) -> Result<RoleValue, AppError> {
            self.seen
                .store(cancel as *const AtomicBool as usize, Ordering::Relaxed);
            Ok(RoleValue::SyncStatus(None))
        }
    }

    /// #1445: ジョブは自身のキャンセルフラグ（`ctx.cancellation_token`）をそのまま resolver へ渡す。
    /// `resolve` を呼ぶ実装へ戻ると（または別フラグを渡すと）落ちる。
    #[test]
    fn execute_passes_the_job_cancellation_token_to_the_resolver() {
        let resolver = Arc::new(RecordingResolver {
            seen: AtomicUsize::new(0),
        });
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        RoleResolveJob {
            view_id: ViewId(1),
            item: RoleItem {
                index: 0,
                path: PathBuf::from("a"),
                file_type: crate::domain::file_system::FileType::File,
                name: "a".into(),
                is_virtual: false,
                thumb_size: 0,
                entry_fs: None,
            },
            kind: RoleKind::SyncStatus,
            resolver: resolver.clone(),
            role_notifier: Arc::new(super::super::NoopRoleResolvedNotifier),
        }
        .execute(&ctx)
        .unwrap();
        assert_eq!(
            resolver.seen.load(Ordering::Relaxed),
            &token as *const AtomicBool as usize
        );
    }
}
