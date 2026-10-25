//! 任意選択 Undo（#1463）——履歴の途中の段を、新しい段を残したまま取り消す。
//!
//! 先頭からの `Z` は「直前の操作」しか戻さないので、後の操作の前提を壊すことが無い。途中の段を
//! 抜くときはそれが崩れる——`a → b` の改名の後に `b` を移動していれば、改名だけ戻しても `b` は
//! もう無い。ここでは**後の操作が同じ項目を変えていない段だけ**を単独で取り消せるものとし、
//! 変えている後の操作（阻害元）も一緒に選ばれたときは、新しい方から順に戻す。
//!
//! 判定は「変更したパス」の重なりで行う（同一パスか、祖先・子孫）。読んだだけのパス（コピー元・
//! リンク先）は含めない——コピーの Undo は宛先を消すだけで、出所が後で変わっていても困らない。
//! 取り消せない記録（`Opaque`）は対象を持たないので、**それより古い段をすべて塞ぐ**
//! （何を変えたか分からない操作を飛び越えない。#541 の柱の、判定できない場合への延長）。

use super::{
    HistoryDirection, HistoryEntry, OperationRecord, UndoController, WindowState, file_op,
    targets_present,
};
use std::collections::HashSet;
use std::path::Path;
use windows::Win32::Foundation::HWND;

impl OperationRecord {
    /// この記録の操作種別（`file_op::*`）。履歴一覧の「操作」列の名前を
    /// `FileOperationLogic::get_operation_name` から引くのに使う。
    pub fn op_type(&self) -> usize {
        match self {
            OperationRecord::Rename { .. } => file_op::RENAME,
            OperationRecord::Create { kind, .. } => match kind {
                super::CreateKind::Dir { .. } => file_op::CREATE_DIR,
                super::CreateKind::File { .. } => file_op::CREATE_FILE,
                super::CreateKind::FromTemplate { .. } => file_op::CREATE_FROM_TEMPLATE,
            },
            OperationRecord::Delete { .. } => file_op::DELETE_ITEMS,
            OperationRecord::Copy { .. } => file_op::COPY_ITEMS,
            OperationRecord::Move { .. } => file_op::MOVE_ITEMS,
            OperationRecord::Duplicate { .. } => file_op::DUPLICATE_ITEM,
            OperationRecord::CreateDirs { .. } => file_op::CREATE_DIRS,
            OperationRecord::CreateFiles { .. } => file_op::CREATE_FILES_FROM_TEMPLATE,
            OperationRecord::Shortcut { .. } => file_op::CREATE_SHORTCUTS,
            OperationRecord::Link { .. } => file_op::CREATE_LINKS,
            OperationRecord::BatchRename { .. } => file_op::BATCH_RENAME,
            OperationRecord::SetAttributes { .. } => file_op::CHANGE_ATTRIBUTES,
            OperationRecord::UpdateTimestamps { .. } => file_op::UPDATE_TIMESTAMPS,
            OperationRecord::RotateImages { .. } => file_op::ROTATE_IMAGES,
            OperationRecord::Opaque { op_type } => *op_type,
        }
    }

    /// この操作が**変えた**パス（作った・消した・名前を変えた・中身や属性を変えた項目）。
    /// `None` ＝ 分からない（`Opaque`）。
    ///
    /// 出所を読んだだけのパス（コピー元・複製元・リンク先・ショートカットの先）は入れない。
    /// 削除のごみ箱内パスも入れない——利用者の名前空間の外で、他の操作が触れない。
    pub fn mutated_paths(&self) -> Option<Vec<&Path>> {
        let paths: Vec<&Path> = match self {
            OperationRecord::Rename {
                old_path, new_path, ..
            } => vec![old_path, new_path],
            OperationRecord::Create { created, .. } => vec![created],
            OperationRecord::Delete { paths, .. } => paths.iter().map(|p| p.as_path()).collect(),
            OperationRecord::Copy { items, .. } => {
                items.iter().map(|(_, dest)| dest.as_path()).collect()
            }
            OperationRecord::Move { items, .. } => items
                .iter()
                .flat_map(|(src, dest)| [src.as_path(), dest.as_path()])
                .collect(),
            OperationRecord::Duplicate { items, .. } => {
                items.iter().map(|i| i.created.as_path()).collect()
            }
            OperationRecord::CreateDirs { created_roots, .. } => {
                created_roots.iter().map(|p| p.as_path()).collect()
            }
            OperationRecord::CreateFiles { created, .. } => {
                created.iter().map(|p| p.as_path()).collect()
            }
            OperationRecord::Shortcut { items, .. } => {
                items.iter().map(|(_, lnk)| lnk.as_path()).collect()
            }
            OperationRecord::Link { items, .. } => items.iter().map(|i| i.link.as_path()).collect(),
            OperationRecord::BatchRename { undo, .. } => undo
                .entries
                .iter()
                .flat_map(|e| [e.old_path.as_path(), e.new_path.as_path()])
                .collect(),
            OperationRecord::SetAttributes { items, .. } => {
                items.iter().map(|i| i.path.as_path()).collect()
            }
            OperationRecord::UpdateTimestamps { items, .. } => {
                items.iter().map(|i| i.path.as_path()).collect()
            }
            // 画像の回転（#2016）は回したファイルの中身を変えた。
            OperationRecord::RotateImages { items, .. } => {
                items.iter().map(|p| p.as_path()).collect()
            }
            OperationRecord::Opaque { .. } => return None,
        };
        Some(paths)
    }
}

impl OperationRecord {
    /// [`mutated_paths`](Self::mutated_paths) のどれかが、ローカル（シェルで扱える FS）以外の
    /// FS にあるか。そこではパスから親子を導けないので、依存の判定を保守側へ倒すのに使う
    /// （[`undo_blockers`]）。転送は変えた側の FS——コピーは宛先、移動は出所と宛先——を見る。
    fn touches_non_local(&self) -> bool {
        let remote =
            |fs: &std::sync::Arc<dyn crate::domain::FileSystem>| fs.as_shell_actionable().is_none();
        match self {
            OperationRecord::Copy { dest_fs, .. } => remote(dest_fs),
            OperationRecord::Move {
                src_fs, dest_fs, ..
            } => remote(src_fs) || remote(dest_fs),
            OperationRecord::Rename { fs, .. }
            | OperationRecord::Create { fs, .. }
            | OperationRecord::Delete { fs, .. }
            | OperationRecord::Duplicate { fs, .. }
            | OperationRecord::CreateDirs { fs, .. }
            | OperationRecord::CreateFiles { fs, .. }
            | OperationRecord::Shortcut { fs, .. }
            | OperationRecord::Link { fs, .. }
            | OperationRecord::BatchRename { fs, .. }
            | OperationRecord::SetAttributes { fs, .. }
            | OperationRecord::UpdateTimestamps { fs, .. }
            | OperationRecord::RotateImages { fs, .. } => remote(fs),
            // 変えたものが分からない段は、`mutated_paths` が `None` を返して別に塞ぐ。
            OperationRecord::Opaque { .. } => true,
        }
    }
}

/// パスの比較キー。ローカルは大文字小文字を区別しないので小文字へ畳み、区切りを `\` に揃え、
/// 末尾の区切りを落とす。他の FS（クラウドの ID パス等）も同じ規則で畳む——区別して取りこぼす
/// より、畳んで余分に塞ぐ側へ倒す。
fn path_key(path: &Path) -> String {
    let mut key = path.to_string_lossy().to_lowercase().replace('/', "\\");
    while key.ends_with('\\') && key.len() > 1 {
        key.pop();
    }
    key
}

/// 1 段が変更したパスの比較キーの集合（整列・重複なし）。
///
/// 重なりの判定を全組み合わせの比較にしないための形。全選択した削除やコピーは 1 段で数万件の
/// パスを持ち、それが 2 段並ぶだけで総当たりは 10^8 回を超える——一覧を開くたび・取り消しの
/// 各段の投入前に UI スレッドで走るので、ここで止まると画面が固まる。
struct KeySet(Vec<String>);

impl KeySet {
    fn new(paths: Vec<&Path>) -> Self {
        let mut keys: Vec<String> = paths.into_iter().map(path_key).collect();
        keys.sort_unstable();
        keys.dedup();
        Self(keys)
    }

    fn contains(&self, key: &str) -> bool {
        self.0.binary_search_by(|k| k.as_str().cmp(key)).is_ok()
    }

    /// `key` そのものか、その配下を含むか。配下は `key\` で始まるキーで、整列順では
    /// `key\` 以上の連続区間に並ぶ（`key` と `key\…` の間には `key ` などの別名が挟まりうる
    /// ので、`key` の位置からでなく `key\` の位置から引く）。
    fn has_self_or_descendant(&self, key: &str) -> bool {
        if self.contains(key) {
            return true;
        }
        let prefix = format!("{key}\\");
        let at = self.0.partition_point(|k| k.as_str() < prefix.as_str());
        self.0.get(at).is_some_and(|k| k.starts_with(&prefix))
    }

    /// `key` の祖先（区切りまでの接頭辞）を含むか。
    fn has_ancestor(&self, key: &str) -> bool {
        key.match_indices('\\')
            .map(|(at, _)| &key[..at])
            .filter(|prefix| !prefix.is_empty())
            .any(|prefix| self.contains(prefix))
    }

    /// 2 つの集合に、同じ項目か祖先・子孫の組があるか。小さい方を回して大きい方を引く。
    fn overlaps(&self, other: &KeySet) -> bool {
        let (small, big) = if self.0.len() <= other.0.len() {
            (self, other)
        } else {
            (other, self)
        };
        small
            .0
            .iter()
            .any(|k| big.has_self_or_descendant(k) || big.has_ancestor(k))
    }
}

/// 各段の阻害元（#1463）。`stack[i]` を単独で取り消すのに一緒に取り消す必要がある、
/// **より新しい段の添字**を古い順に返す（`stack` は `undo_stack` と同じ古い順）。
///
/// 阻害元は「`stack[i]` と変更したパスが重なる段」と「変えたものが分からない段（`Opaque`）」。
/// `stack[i]` 自身が分からない段なら、重なりは判定できないが、そもそも取り消せない
/// （`is_undoable` が偽）ので空のままにする。
///
/// **ローカル以外の FS を変えた段どうしは、パスに関係なく重なるものとみなす**（PR#2699 レビュー
/// P2）。パスの前方一致で親子を言えるのはローカルだけで、Google Drive / Box はフラットな ID の
/// パスなので、子のパスは親の配下に現れない。ローカルのフォルダーを Google Drive へ移動して中に
/// ファイルを作った後で移動だけを戻すと、宛先と子のパスが重ならないまま、作ったファイルごと
/// フォルダーを持ち帰る。FS は親子を答える手段を持たないので、判定できない組は塞ぐ側へ倒す
/// （パスで階層を表す SFTP なども一緒に塞がれるが、取りこぼすより余分に塞ぐ）。
pub fn undo_blockers(stack: &[HistoryEntry]) -> Vec<Vec<usize>> {
    let keys: Vec<Option<(KeySet, bool)>> = stack
        .iter()
        .map(|e| {
            e.record
                .mutated_paths()
                .map(|paths| (KeySet::new(paths), e.record.touches_non_local()))
        })
        .collect();
    (0..stack.len())
        .map(|i| {
            let Some((mine, mine_remote)) = &keys[i] else {
                return Vec::new();
            };
            (i + 1..stack.len())
                .filter(|&j| {
                    keys[j].as_ref().is_none_or(|(theirs, theirs_remote)| {
                        (*mine_remote && *theirs_remote) || mine.overlaps(theirs)
                    })
                })
                .collect()
        })
        .collect()
}

/// 任意選択 Undo を始められない理由（#1463）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectiveBlock {
    /// 選んだ段が履歴に無い（開いてから取り消された・破棄された）。
    Missing,
    /// 選んだ段が取り消せない記録。
    NotReversible { id: u64 },
    /// 選んだ段 `id` より新しい段 `by` が同じ項目を変えていて、`by` は選ばれていない。
    BlockedBy { id: u64, by: u64 },
}

/// 選んだ段（`ids`）を取り消す順を決める（#1463）。新しい段から順に並べて返す。
///
/// 選んだ段の阻害元がすべて選ばれていて、選んだ段がすべて取り消せるときだけ `Ok`。阻害元が
/// 取り消せない段なら、それを選んでも [`SelectiveBlock::NotReversible`] で止まる。
pub fn plan_selective_undo(
    stack: &[HistoryEntry],
    ids: &[u64],
) -> Result<Vec<u64>, SelectiveBlock> {
    let mut indices = Vec::with_capacity(ids.len());
    for id in ids {
        let i = stack
            .iter()
            .position(|e| e.meta.id == *id)
            .ok_or(SelectiveBlock::Missing)?;
        indices.push(i);
    }
    if indices.is_empty() {
        return Err(SelectiveBlock::Missing);
    }
    let chosen: HashSet<usize> = indices.iter().copied().collect();
    for &i in &indices {
        if !stack[i].is_undoable() {
            return Err(SelectiveBlock::NotReversible {
                id: stack[i].meta.id,
            });
        }
    }
    let blockers = undo_blockers(stack);
    // 古い段から見る——同じ選択に複数の詰まりがあるとき、利用者に示すのは最も古い段の阻害元
    // （新しい順に解いていけば、そこで止まる）でなく、決まった 1 つであればよい。
    let mut order: Vec<usize> = chosen.iter().copied().collect();
    order.sort_unstable();
    for &i in &order {
        if let Some(&j) = blockers[i].iter().find(|j| !chosen.contains(j)) {
            return Err(SelectiveBlock::BlockedBy {
                id: stack[i].meta.id,
                by: stack[j].meta.id,
            });
        }
    }
    Ok(order.into_iter().rev().map(|i| stack[i].meta.id).collect())
}

/// 実行中の任意選択 Undo（#1463）。
///
/// 1 段ずつ投入し、その段の完了通知を受けてから次を投入する（Undo / Redo の in-flight 逐次化,
/// #561 と同じ）。各段の投入前に [`plan_selective_undo`] で残りを判定し直すので、実行中に別の
/// 操作が完了して依存が生じたら、その段で止まる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectiveUndo {
    /// まだ投入していない段（新しい順）。
    pub remaining: Vec<u64>,
    /// 選んだ段の数（途中で止まったときの「N 件中 M 件」の N）。
    pub total: usize,
    /// 投入中の段。`None` ＝ 次の段を投入できる状態。
    pub in_flight: Option<u64>,
}

impl SelectiveUndo {
    /// 取り消し終えた段の数。
    fn done(&self) -> usize {
        self.total - self.remaining.len() - usize::from(self.in_flight.is_some())
    }
}

impl UndoController {
    /// 取り消し履歴で選んだ段（`ids`）を取り消し始める（#1463）。
    ///
    /// 一覧はモーダルを開いた時点の写しなので、**ここで今の履歴に対して判定し直す**。選んだ段が
    /// 消えていた・新しい段が重なった・取り消し／やり直しが走っている、のいずれかなら何もせず
    /// 知らせる——見たものと違う状態へ取り消しを当てない。
    pub fn start_selective_undo(state: &mut WindowState, window: HWND, ids: Vec<u64>) {
        let undo = &state.ui.undo;
        // 走っている取り消し／やり直しがあるなら、履歴が変わったのではなく順番待ち。理由を
        // 取り違えないよう別の文言で知らせる（`Z` は黙って無視するが、ここは押したボタンの結果）。
        if undo.has_inflight_history_job() || undo.selective.is_some() {
            Self::toast_warning(state, crate::fl!("toast-undo-selective-busy"));
            return;
        }
        let Ok(order) = plan_selective_undo(&undo.undo_stack, &ids) else {
            Self::toast_warning(state, crate::fl!("toast-undo-selective-changed"));
            return;
        };
        state.ui.undo.selective = Some(SelectiveUndo {
            total: order.len(),
            remaining: order,
            in_flight: None,
        });
        Self::step_selective_undo(state, window);
    }

    /// ジョブの完了処理の末尾から呼ぶ（#1463）。走っている任意選択 Undo があれば、投入中の段の
    /// 結末を見て、次の段を投入するか止める。
    ///
    /// 段が丸ごと Redo へ移った（`HistoryOutcome::Whole` / `Rewritten`）ときだけ進む。元の位置へ
    /// 戻った（失敗）・残りが戻った（部分失敗）なら止める——続けると、利用者が「全部戻した」と
    /// 思った履歴の途中に戻らなかった段が残る。投入中の段がまだ走っていれば何もしない（他の
    /// ジョブの完了でも呼ばれる）。
    pub fn continue_selective_undo(state: &mut WindowState, window: HWND) {
        let undo = &state.ui.undo;
        let Some(run) = &undo.selective else {
            return;
        };
        if undo.has_inflight_history_job() {
            return;
        }
        let Some(id) = run.in_flight else {
            // 投入中の段が無いのに走っている＝投入できなかった。`step` が片付けるので来ない。
            return;
        };
        let moved = undo.redo_stack.last().is_some_and(|e| e.meta.id == id)
            && !undo.undo_stack.iter().any(|e| e.meta.id == id);
        if !moved {
            Self::stop_selective_undo(state);
            return;
        }
        if let Some(run) = &mut state.ui.undo.selective {
            run.in_flight = None;
        }
        Self::step_selective_undo(state, window);
    }

    /// 次の段を投入する。残りが無ければ終える。
    fn step_selective_undo(state: &mut WindowState, window: HWND) {
        let Some(run) = &state.ui.undo.selective else {
            return;
        };
        let Some(&id) = run.remaining.first() else {
            let count = run.total;
            state.ui.undo.selective = None;
            Self::toast_info(
                state,
                crate::fl!("toast-undo-selective-done", count = count),
            );
            return;
        };
        // 残りをまとめて判定し直す。前の段の完了までに別の操作が積まれて重なっていれば止める。
        let stack = &state.ui.undo.undo_stack;
        if plan_selective_undo(stack, &run.remaining).is_err() {
            Self::stop_selective_undo(state);
            return;
        }
        let Some(index) = stack.iter().position(|e| e.meta.id == id) else {
            Self::stop_selective_undo(state);
            return;
        };
        // 対象が無い段は `Z` と同じく履歴から外して知らせる（#561）。古い段へ黙って進まない。
        if !targets_present(&stack[index].record, HistoryDirection::Undo) {
            state.ui.undo.undo_stack.remove(index);
            Self::toast_warning(state, crate::fl!("toast-undo-target-missing"));
            Self::stop_selective_undo(state);
            return;
        }
        let entry = state.ui.undo.undo_stack.remove(index);
        if let Some(run) = &mut state.ui.undo.selective {
            run.remaining.remove(0);
            run.in_flight = Some(id);
        }
        Self::submit_reverse(state, window, entry);
        // 投入できなかった（ジョブマネージャーが無い）なら続きは来ない。ここで止めて、済んだ
        // 件数を知らせる（投入中の印は残してあるので `done` に数えない）。
        if !state.ui.undo.has_inflight_history_job() {
            Self::stop_selective_undo(state);
        }
    }

    /// 途中で止め、何件取り消したかを知らせる。1 件も戻していなければ件数は言わない
    /// （失敗そのものはジョブのエラー通知が伝えている）。
    fn stop_selective_undo(state: &mut WindowState) {
        let Some(run) = state.ui.undo.selective.take() else {
            return;
        };
        let done = run.done();
        if done > 0 {
            Self::toast_warning(
                state,
                crate::fl!(
                    "toast-undo-selective-stopped",
                    done = done,
                    total = run.total
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::undo_controller::EntryMeta;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn fs() -> Arc<dyn crate::domain::FileSystem> {
        Arc::new(MockFileSystem::new(vec![]).shell_actionable())
    }

    fn at(id: u64, record: OperationRecord) -> HistoryEntry {
        HistoryEntry {
            meta: EntryMeta {
                id,
                recorded_at: None,
            },
            ..HistoryEntry::from(record)
        }
    }

    fn rename(from: &str, to: &str) -> OperationRecord {
        OperationRecord::Rename {
            fs: fs(),
            old_path: PathBuf::from(from),
            old_name: Path::new(from)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into(),
            new_path: PathBuf::from(to),
            new_name: Path::new(to).file_name().unwrap().to_string_lossy().into(),
        }
    }

    fn mv(src: &str, dest: &str) -> OperationRecord {
        OperationRecord::Move {
            src_fs: fs(),
            dest_fs: fs(),
            dest_dir: PathBuf::from(dest).parent().unwrap().to_path_buf(),
            items: vec![(PathBuf::from(src), PathBuf::from(dest))],
            src_parent: PathBuf::from(src).parent().unwrap().to_path_buf(),
            placements: Default::default(),
            undo_placements: Default::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        }
    }

    #[test]
    fn mutated_paths_overlap_by_ancestor_and_case() {
        let set = |paths: &[&str]| KeySet::new(paths.iter().map(Path::new).collect());
        let overlap = |a: &[&str], b: &[&str]| {
            let (a, b) = (set(a), set(b));
            // 向きに依らないこと（小さい方を回す実装なので、両向きで同じ答えを要る）。
            assert_eq!(a.overlaps(&b), b.overlaps(&a));
            a.overlaps(&b)
        };
        assert!(overlap(&[r"C:\A\b.txt"], &[r"c:\a\B.TXT"]));
        assert!(overlap(&[r"C:\A"], &[r"c:\a\b\c.txt"]));
        assert!(overlap(&[r"C:\A\b\c.txt"], &[r"C:\a\"]));
        assert!(overlap(&[r"C:/A/b"], &[r"c:\a\b\c"]));
        // 名前の前方一致は配下ではない。`a\b` と `a\b\…` の間に並ぶ `a\b c` を挟んでも引ける。
        assert!(!overlap(&[r"C:\A\b"], &[r"C:\A\bc"]));
        assert!(overlap(&[r"C:\A\b"], &[r"C:\A\b c", r"C:\A\b\d"]));
        assert!(!overlap(&[r"C:\A\b.txt"], &[r"C:\A\c.txt"]));
        // 件数の違う集合（大きい方を引く側）。
        let many: Vec<String> = (0..1000).map(|i| format!(r"C:\big\f{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(overlap(&[r"C:\big"], &many));
        assert!(overlap(&[r"C:\big\f999\x"], &many));
        assert!(!overlap(&[r"C:\other"], &many));
    }

    #[test]
    fn blockers_include_newer_overlap_and_opaque() {
        // 0: a→b、1: 無関係な改名、2: b の移動（0 を塞ぐ）、3: Opaque（0〜2 を塞ぐ）、4: 無関係。
        let stack = vec![
            at(1, rename(r"C:\w\a", r"C:\w\b")),
            at(2, rename(r"C:\w\x", r"C:\w\y")),
            at(3, mv(r"C:\w\b", r"C:\w\sub\b")),
            at(4, OperationRecord::Opaque { op_type: 0 }),
            at(5, rename(r"C:\w\p", r"C:\w\q")),
        ];
        let blockers = undo_blockers(&stack);
        assert_eq!(blockers[0], vec![2, 3]);
        assert_eq!(blockers[1], vec![3]);
        assert_eq!(blockers[2], vec![3]);
        assert!(blockers[3].is_empty(), "Opaque 自身は判定しない");
        assert!(blockers[4].is_empty());
    }

    /// ID ベースの FS では子のパスが親の配下に現れないので、ローカル以外を変えた段どうしは
    /// パスが重ならなくても塞ぐ（PR#2699 レビュー P2）。ローカルの段は巻き込まない。
    #[test]
    fn blockers_treat_non_local_steps_as_overlapping() {
        let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        // 0: ローカルのフォルダーをクラウドへ移動（宛先は ID のパス）。
        let move_to_cloud = OperationRecord::Move {
            src_fs: fs(),
            dest_fs: cloud.clone(),
            dest_dir: PathBuf::from("gdrive://root"),
            items: vec![(PathBuf::from(r"C:\w\dir"), PathBuf::from("gdrive://idA"))],
            src_parent: PathBuf::from(r"C:\w"),
            placements: Default::default(),
            undo_placements: Default::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        };
        // 1: ローカルの無関係な改名。2: 移動したフォルダーの中にファイルを作る（子は別 ID）。
        let create_in_cloud = OperationRecord::Create {
            fs: cloud,
            created: PathBuf::from("gdrive://idB"),
            name: "new.txt".into(),
            kind: super::super::CreateKind::File {
                parent: PathBuf::from("gdrive://idA"),
            },
        };
        let stack = vec![
            at(1, move_to_cloud),
            at(2, rename(r"C:\w\x", r"C:\w\y")),
            at(3, create_in_cloud),
        ];
        let blockers = undo_blockers(&stack);
        assert_eq!(blockers[0], vec![2], "クラウドでの作成が移動を塞ぐ");
        assert!(
            blockers[1].is_empty(),
            "ローカルの段はクラウドの段に塞がれない"
        );
    }

    #[test]
    fn plan_requires_blockers_selected_and_orders_newest_first() {
        let stack = vec![
            at(1, rename(r"C:\w\a", r"C:\w\b")),
            at(2, rename(r"C:\w\x", r"C:\w\y")),
            at(3, mv(r"C:\w\b", r"C:\w\sub\b")),
        ];
        // 途中の無関係な段は単独で取り消せる。
        assert_eq!(plan_selective_undo(&stack, &[2]), Ok(vec![2]));
        // 阻害元を選ばずに古い段だけは不可。
        assert_eq!(
            plan_selective_undo(&stack, &[1]),
            Err(SelectiveBlock::BlockedBy { id: 1, by: 3 })
        );
        // 阻害元も選べば、新しい順に並ぶ。
        assert_eq!(plan_selective_undo(&stack, &[1, 3]), Ok(vec![3, 1]));
        assert_eq!(
            plan_selective_undo(&stack, &[9]),
            Err(SelectiveBlock::Missing)
        );
        assert_eq!(
            plan_selective_undo(&stack, &[]),
            Err(SelectiveBlock::Missing)
        );
    }

    #[test]
    fn plan_rejects_opaque_blocker_even_when_selected() {
        let stack = vec![
            at(1, rename(r"C:\w\a", r"C:\w\b")),
            at(2, OperationRecord::Opaque { op_type: 0 }),
        ];
        assert_eq!(
            plan_selective_undo(&stack, &[1]),
            Err(SelectiveBlock::BlockedBy { id: 1, by: 2 })
        );
        assert_eq!(
            plan_selective_undo(&stack, &[1, 2]),
            Err(SelectiveBlock::NotReversible { id: 2 })
        );
    }

    #[test]
    fn op_type_maps_every_record_kind() {
        // `get_operation_name` が「操作(n)」へ落ちない種別を返すこと。網羅は `op_type` の
        // `match` がコンパイル時に保証する。ここでは代表が既知の値を返すかだけを見る。
        assert_eq!(rename(r"C:\a", r"C:\b").op_type(), file_op::RENAME);
        assert_eq!(mv(r"C:\a", r"C:\d\a").op_type(), file_op::MOVE_ITEMS);
        assert_eq!(OperationRecord::Opaque { op_type: 7 }.op_type(), 7);
    }

    // ─── 実行（`start_selective_undo` / `continue_selective_undo`） ─────────────

    use super::super::tests::{make_window_state, rename_info};
    use crate::application::job_manager::{JobId, JobManager};

    /// 3 段（`a→b`・`x→y`・`p→q`。互いに独立）を積んだ状態。`targets_present` が改名後の
    /// 名前の実在を見るので、FS にはそれを置く。
    fn three_renames() -> (
        WindowState,
        crate::tests::temp_files::TempConfig,
        Arc<MockFileSystem>,
    ) {
        three_renames_over(vec![r"C:\d\b", r"C:\d\y", r"C:\d\q", r"C:\d\c"])
    }

    /// [`three_renames`] の FS に置くパスを指定する形（外部で消えた段を作る）。
    fn three_renames_over(
        existing: Vec<&str>,
    ) -> (
        WindowState,
        crate::tests::temp_files::TempConfig,
        Arc<MockFileSystem>,
    ) {
        let (mut state, cfg) = make_window_state();
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let local = Arc::new(MockFileSystem::new(existing).shell_actionable());
        for (from, to) in [
            (r"C:\d\a", r"C:\d\b"),
            (r"C:\d\x", r"C:\d\y"),
            (r"C:\d\p", r"C:\d\q"),
        ] {
            let record = OperationRecord::Rename {
                fs: local.clone(),
                old_path: PathBuf::from(from),
                old_name: Path::new(from)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into(),
                new_path: PathBuf::from(to),
                new_name: Path::new(to).file_name().unwrap().to_string_lossy().into(),
            };
            state.ui.undo.push_undo(record.into());
        }
        (state, cfg, local)
    }

    fn window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    fn ids(stack: &[HistoryEntry]) -> Vec<u64> {
        stack.iter().map(|e| e.meta.id).collect()
    }

    /// 投入中の取り消しの JobId と、それが運ぶ段の id。
    fn in_flight(state: &WindowState) -> (JobId, u64) {
        let pending: Vec<_> = state
            .ui
            .undo
            .pending
            .iter()
            .filter_map(|(job, ctx)| match ctx {
                super::super::JobHistoryContext::Undo(e) => Some((*job, e.meta.id)),
                _ => None,
            })
            .collect();
        assert_eq!(pending.len(), 1, "取り消しは 1 段ずつ投入する");
        pending[0]
    }

    /// 投入中の段を完了させ、完了処理の末尾と同じく続きを呼ぶ。
    fn finish(state: &mut WindowState, success: bool, from: &str, to: &str) {
        let (job, _) = in_flight(state);
        UndoController::handle_completion(
            state,
            job,
            file_op::RENAME,
            success,
            success.then(|| rename_info(from, to)),
        );
        UndoController::continue_selective_undo(state, window());
    }

    #[test]
    fn selective_undo_removes_middle_and_pushes_redo() {
        let (mut state, _cfg, _fs) = three_renames();
        UndoController::start_selective_undo(&mut state, window(), vec![2]);
        assert_eq!(in_flight(&state).1, 2);
        assert_eq!(
            ids(&state.ui.undo.undo_stack),
            vec![1, 3],
            "途中の段だけが抜ける"
        );

        finish(&mut state, true, r"C:\d\y", r"C:\d\x");

        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1, 3]);
        assert_eq!(ids(&state.ui.undo.redo_stack), vec![2]);
        assert!(state.ui.undo.selective.is_none(), "全部済んだら終わる");
        assert!(state.ui.undo.pending.is_empty());
    }

    #[test]
    fn selective_undo_runs_selected_steps_newest_first() {
        let (mut state, _cfg, _fs) = three_renames();
        UndoController::start_selective_undo(&mut state, window(), vec![1, 3]);
        assert_eq!(in_flight(&state).1, 3, "新しい段から");

        finish(&mut state, true, r"C:\d\q", r"C:\d\p");
        assert_eq!(in_flight(&state).1, 1, "完了を受けて次の段を投入する");

        finish(&mut state, true, r"C:\d\b", r"C:\d\a");
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![2]);
        assert_eq!(ids(&state.ui.undo.redo_stack), vec![3, 1]);
        assert!(state.ui.undo.selective.is_none());
    }

    /// 段が失敗したら次を投入しない。失敗した段は元の位置へ戻る。
    #[test]
    fn selective_batch_stops_on_failed_step() {
        let (mut state, _cfg, _fs) = three_renames();
        UndoController::start_selective_undo(&mut state, window(), vec![3, 1]);

        finish(&mut state, false, "", "");

        assert!(state.ui.undo.selective.is_none());
        assert!(state.ui.undo.pending.is_empty(), "古い段へ進まない");
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1, 2, 3]);
        assert!(state.ui.undo.redo_stack.is_empty());
    }

    /// 実行中に別の操作が完了し、残りの段と同じ項目を変えていたら、そこで止める。
    #[test]
    fn selective_batch_stops_when_new_blocker_lands() {
        let (mut state, _cfg, fs) = three_renames();
        UndoController::start_selective_undo(&mut state, window(), vec![3, 1]);
        // 1 段目の最中に、段 1 が作った `b` を `c` へ改名する前向き操作が完了する。
        state.ui.undo.push_undo(
            OperationRecord::Rename {
                fs: fs.clone(),
                old_path: PathBuf::from(r"C:\d\b"),
                old_name: "b".into(),
                new_path: PathBuf::from(r"C:\d\c"),
                new_name: "c".into(),
            }
            .into(),
        );

        finish(&mut state, true, r"C:\d\q", r"C:\d\p");

        assert!(state.ui.undo.selective.is_none());
        assert!(state.ui.undo.pending.is_empty(), "重なった段は投入しない");
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1, 2, 4]);
        assert_eq!(ids(&state.ui.undo.redo_stack), vec![3]);
    }

    /// 対象が無くなった段は `Z` と同じく**その段だけ**を履歴から外して止まる。古い段へ黙って
    /// 進まない。
    #[test]
    fn selective_batch_drops_only_the_missing_step_and_stops() {
        // 段 2（x→y）の改名後の `y` が外部で消えた状態。
        let (mut state, _cfg, _fs) = three_renames_over(vec![r"C:\d\b", r"C:\d\q"]);
        UndoController::start_selective_undo(&mut state, window(), vec![3, 2, 1]);
        assert_eq!(in_flight(&state).1, 3);

        finish(&mut state, true, r"C:\d\q", r"C:\d\p");

        assert!(state.ui.undo.selective.is_none());
        assert!(state.ui.undo.pending.is_empty(), "段 1 へ進まない");
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1], "外すのは段 2 だけ");
        assert_eq!(ids(&state.ui.undo.redo_stack), vec![3]);
    }

    /// 取り消し／やり直しが走っている間は何も投入しない（段の逐次化, #561）。
    #[test]
    fn start_does_nothing_while_a_history_job_runs() {
        let (mut state, _cfg, _fs) = three_renames();
        UndoController::perform_undo(&mut state, window());
        let (_, running) = in_flight(&state);
        assert_eq!(running, 3);

        UndoController::start_selective_undo(&mut state, window(), vec![1]);

        assert!(state.ui.undo.selective.is_none());
        assert_eq!(in_flight(&state).1, 3, "走っている取り消しだけが残る");
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1, 2]);
    }

    /// 開いている間に段が消えていたら、何も投入しない。
    #[test]
    fn start_rejects_vanished_id() {
        let (mut state, _cfg, _fs) = three_renames();
        UndoController::start_selective_undo(&mut state, window(), vec![2, 99]);
        assert!(state.ui.undo.pending.is_empty());
        assert!(state.ui.undo.selective.is_none());
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1, 2, 3]);
    }
}
