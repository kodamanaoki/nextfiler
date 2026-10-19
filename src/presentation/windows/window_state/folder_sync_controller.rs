//! フォルダーの同期（#940）のコマンド本体。
//!
//! アクティブペイン（左）から逆ペイン（右）へ、差分をプレビューしてから転送する。
//! 走査 → プレビュー → 実行の 3 段で、走査と実行はジョブ（進捗・キャンセル付き）に出す。
//!
//! 走査は非同期なので、コマンドは走査ジョブを投げるところまでで一旦戻る。続きは走査の完了
//! 通知（`op_type = SYNC_SCAN`）を受けた [`on_scan_complete`] が担う。走査を UI スレッドで
//! 同期実行すると、深いフォルダーで固まってキャンセルもできない。
//!
//! 判定は [`folder_sync`](crate::application::folder_sync) が持ち、ここは「どちらをどちらへ
//! 同期するか」「ダイアログをどう挟むか」だけを担う。
//!
//! [`on_scan_complete`]: FolderSyncController::on_scan_complete

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::folder_sync::{SyncOverrides, SyncScan, paths_overlap};
use crate::domain::FileSystem;
use crate::domain::file_system::is_same_filesystem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::sync_preview_dialog::{SyncPreviewOutcome, SyncPreviewRequest};
use crate::presentation::utils::is_non_folder_listing;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 走査ジョブの完了で引く情報。走査ワーカーと共有する収集先と、実行に必要な左右の素性。
///
/// 走査中にユーザーがペインを動かしても投入時の対象へ同期できるよう、パスと FS はここで
/// 抱えておく（完了時にペインから読み直すと、別のフォルダーを同期してしまう）。
pub struct PendingSync {
    pub collected: Arc<Mutex<SyncScan>>,
    pub source_root: VirtualPath,
    pub target_root: VirtualPath,
    pub source_fs: Arc<dyn FileSystem>,
    pub target_fs: Arc<dyn FileSystem>,
    /// 走査に渡した更新日時の許容差（#1485）。**実行にも同じ値を運ぶ**——走査中に設定を
    /// 変えられても、プレビューに出した差分と、実行中に出うる上書き確認の「新しい」印が
    /// 同じ規則で決まる（パスと FS をここで抱えているのと同じ理由）。
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// 行ごとの上書き（#1383）。初回の走査では空で、「内容も比較」の切り替えで走査し直すときに
    /// プレビューから持ち越したものが入る（相対パスがキーなので再走査の結果へそのまま当たる）。
    pub overrides: SyncOverrides,
}

/// 同期元・同期先に据えられない理由（#2256 / #2289 / #2297）。理由ごとにトーストの文言が違う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncRefusal {
    /// 実体のフォルダーでない一覧（[`is_non_folder_listing`]：合成ビュー・セクション見出し・
    /// 合成ルート・ごみ箱）。述語が含むファイルシステムでない Shell（PC 等、#2298）は
    /// 先に [`Self::ShellLocation`] で返るのでここには来ない。
    NonFolderListing,
    /// Shell 名前空間（PC・コントロールパネル・`shell:` の場所）。`ShellFileSystem` は
    /// `open_read` も `as_writable` も持たず、コピーは必ず失敗するのにミラーの削除だけは
    /// 同期先で成立する。`shell:SendTo` のように実フォルダーへ解決するものでも同じ——Shell
    /// 経由の一覧からは読み書きできない。同期先の側でも断る——`as_writable` が無いのでコピーも
    /// 削除も成立せず、走査して実行できない計画をプレビューに出すだけになる（「書けないだけで
    /// 無害」として片側のガードへ緩めない）。実フォルダーへ解決する `shell:` を同期可能にするのは
    /// 遷移時の正規化（#2299）の範囲でここではやらない。
    ShellLocation,
    /// 同期先（右）の FS が書き込めない（`as_writable()` が `None`, #2733）。主には ISO・tar 等の
    /// 書庫の中とネストした書庫だが、未ログイン・未接続のまま復元されたタブ
    /// （`UnresolvedFileSystem`）や `\\HOST` 直下（`ServerShareFileSystem`）も `None` を返す。
    /// **書けない理由は問わずこの 1 つにまとめる**（文言も「読み取り専用」と言い切らない）。
    ///
    /// 同期は右を書き込み先とする操作で、既定のプラン（全行 →、ミラーなら右の削除も）は
    /// 実行できない。行ごとの ←（#1383）だけなら右を読むだけで済むが、右から取り込みたいなら
    /// 右をアクティブにして同期元にすればよいので、プレビューで行ごとに塞ぐより入口で断る。
    /// 同期元（左）は読むだけなので断らない——左を書き込み先にする ← はプレビューで塞いである
    /// （#1383、`source_writable`）。
    TargetNotWritable,
}

impl SyncRefusal {
    fn message(self) -> String {
        match self {
            Self::NonFolderListing => crate::fl!("toast-sync-synthetic-view"),
            Self::ShellLocation => crate::fl!("toast-sync-shell-location"),
            Self::TargetNotWritable => crate::fl!("toast-sync-target-not-writable"),
        }
    }
}

/// どちら側にも据えられない一覧、または同期先にできない場所なら、その理由を返す。
///
/// 同期は Shell 名前空間を**一律に**断る（実フォルダーへ解決する `shell:SendTo` も）。
/// 比較マーク・一括適用と共有の [`is_non_folder_listing`] は、ファイルシステムでない Shell
/// （PC・コントロールパネル）だけを含む（#2298）ので、Shell の判定を**先に**見て、PC にも
/// Shell 側の文言を保つ（先に述語を見ると PC だけ一覧側の文言へ化ける）。ごみ箱は Shell だが
/// 一覧の側の文言を保つため Shell の判定から外す。
///
/// 書き込み可否（`target_writable`, #2733）は**最後に**見る。Shell・セクション見出し・タグ集約の
/// FS も `as_writable()` が `None` なので、先に見るとそれらの文言が「書き込めない」へ化ける。
/// 検索結果（`search://`）は `as_writable()` が基底 FS へ委譲して真を返すので、一覧側の判定で
/// 断るしかない。
fn sync_refusal(
    source: &VirtualPath,
    target: &VirtualPath,
    target_writable: bool,
) -> Option<SyncRefusal> {
    let shell_location = |p: &VirtualPath| p.is_shell() && !p.is_recycle_bin();
    if shell_location(source) || shell_location(target) {
        return Some(SyncRefusal::ShellLocation);
    }
    if is_non_folder_listing(source) || is_non_folder_listing(target) {
        return Some(SyncRefusal::NonFolderListing);
    }
    if !target_writable {
        return Some(SyncRefusal::TargetNotWritable);
    }
    None
}

pub struct FolderSyncController;

impl FolderSyncController {
    /// `IDM_FOLDER_SYNC` の本体。左右の走査ジョブを投入する。
    ///
    /// 2 ペイン表示でなければ toast で知らせて何もしない（同期相手が無いため）。ダイアログは
    /// この段では出さない（プレビューは走査の完了後）ため、親ウィンドウは要らない。
    pub fn start(state: &mut WindowState) {
        if state.ui.pane_manager.panes.len() < 2 {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-sync-needs-dual")));
            }
            return;
        }
        let active_index = state.ui.pane_manager.active_pane_index();
        let other_index = if active_index == 0 { 1 } else { 0 };
        let source = &state.ui.pane_manager.panes[active_index];
        let target = &state.ui.pane_manager.panes[other_index];

        // 実体のフォルダーでない一覧（合成ビュー `search://` / `tag://{id}`・セクション見出し
        // `pinned://` 等・合成ルート・ごみ箱、`is_non_folder_listing`）や、Shell 名前空間
        // （PC・コントロールパネル・`shell:` の場所）はどちら側にも据えられない
        // （#2256 / #2289 / #2297、詳細は [`sync_refusal`]）。
        //
        // 相手が検索ビューだと `target_root` が `search://…` になり、走査結果に「右にしか
        // 無い」が積まれてミラーの削除側（実行は削除が先）まで進みうる。同期元が検索ビューの
        // ときは、走査が引く相対パスが検索結果の並び順に対する相対でしかなく、ミラー先の
        // 木構造として意味を持たない。同期元がセクション見出しだと、配下を同じ FS で列挙
        // できないのでコピーは必ず失敗するのに、ミラーの削除だけは同期先で成立する
        // （`pinned://` で実測）。メニューは常に有効なので、片側で検索しているだけでここへ来る。
        //
        // 同期先が書き込めない FS（読み取り専用の書庫の中など）も走査前に断る（#2733）。断らないと
        // 走査とプレビューまで進み、既定のプランは実行して初めて失敗する（詳細は
        // [`SyncRefusal::TargetNotWritable`]）。
        if let Some(refusal) = sync_refusal(
            source.get_current_path(),
            target.get_current_path(),
            target.get_current_fs().as_writable().is_some(),
        ) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(refusal.message()));
            }
            return;
        }

        // 同じ場所・入れ子になっている組み合わせは走査すら始めない。ミラーは「右にしか
        // 無い」項目を消すので、先が元の親だと**同期元そのものをごみ箱へ送って**しまう
        // （実行は削除が先）。判定は同一 FS のときだけ意味を持つ（別 FS ならパスが一致
        // しても別の場所）。
        let source_fs = source.get_current_fs();
        let target_fs = target.get_current_fs();
        if is_same_filesystem(source_fs.as_ref(), target_fs.as_ref())
            && paths_overlap(
                source.get_current_path(),
                target.get_current_path(),
                source_fs
                    .name_equivalence()
                    .stricter(target_fs.name_equivalence()),
            )
        {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-sync-overlapping")));
            }
            return;
        }

        // 許容差は**比較マークと同じ窓口**から取る（#1485）。ここで別に読むと、同じ 2 つの
        // フォルダーがマークと同期プレビューで違う差分に見える。読むのは 1 回で、走査にも
        // 実行にも同じ値を配る。
        let tolerance =
            super::folder_compare_controller::FolderCompareController::timestamp_tolerance(state);

        let pending = PendingSync {
            collected: Arc::new(Mutex::new(SyncScan::default())),
            source_root: source.get_current_path().clone(),
            target_root: target.get_current_path().clone(),
            source_fs: source.get_current_fs(),
            target_fs: target.get_current_fs(),
            timestamp_tolerance: tolerance,
            overrides: SyncOverrides::default(),
        };
        Self::submit_scan(state, pending);
    }

    /// 走査ジョブを投入し、完了で引けるよう `pending` を JobId に紐付ける。
    ///
    /// 初回（[`Self::start`]）と「内容も比較」の切り替えによる再走査（[`Self::open_preview`]）の
    /// 合流点。内容まで読むかは**今のセッションの選択**（`sync_options`）から取る——再走査は
    /// 呼ぶ前にそこへ新しい選択を書いてある。起点・FS・許容差は `pending` が持つ投入時の値を
    /// そのまま使う（再走査でペインを読み直すと、その間に動かしたペインを同期してしまう）。
    fn submit_scan(state: &mut WindowState, pending: PendingSync) {
        let compare_content = state
            .ui
            .ui_components
            .sync_options
            .unwrap_or_default()
            .compare_content;
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-sync-scan")));
        let collected = pending.collected.clone();
        let source_root = pending.source_root.clone();
        let target_root = pending.target_root.clone();
        let source_fs = pending.source_fs.clone();
        let target_fs = pending.target_fs.clone();
        let tolerance = pending.timestamp_tolerance;
        // 採番された JobId に `pending` を紐付ける必要があるため、投入したものをクロージャの
        // 外へ持ち出す。Undo 文脈は登録しない（同期はコピーと削除が混在し 1 手で戻せない）。
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_sync_scan(
                source_root,
                target_root,
                source_fs,
                target_fs,
                collected,
                tolerance,
                compare_content,
            );
            submitted = Some(id);
            Some(id)
        });
        if let Some(id) = submitted {
            state.ui.pending_folder_sync.insert(id, pending);
        }
    }

    /// プレビューを開かず「差分はありません」のトーストで終えてよい走査結果か。
    ///
    /// 差分ゼロでプレビューを出すと空の一覧を閉じるだけの操作になるので、原則はトーストで返す。
    /// ただし次のどれかに当たるなら、空でもプレビューを開く（実行対象が無いので実行ボタンは
    /// 無効のまま）。
    ///
    /// - **読めなかったフォルダーがある**（#940）。走査できなかった枝の分だけ結果は不完全で、
    ///   「差分はありません」は同期済みだと誤解させる。
    /// - **内容を読めなかったファイルがある**（#1383）。日付・サイズが同じで内容を比べられ
    ///   なかった組は一覧から外れるので、件数をサマリで見せないと一致を確かめたように見える。
    /// - **内容まで比べていない**（#1383）。日付・サイズが同じで中身だけ違うファイルは、内容
    ///   比較なしでは差分に現れない。「内容も比較」のチェックボックスはプレビューにしか無いので、
    ///   ここで閉じるとその比較を始める入口が無くなる。
    /// - **同期対象から外したリンクがある**（#2732）。左の実フォルダーと組になった右のジャンクション
    ///   は中へ降りず行も出さないので、件数をサマリで見せないと左の中身ごと同期済みに見える。
    fn closes_with_toast(scan: &SyncScan) -> bool {
        scan.entries.is_empty()
            && scan.unreadable == 0
            && scan.unreadable_files == 0
            && scan.skipped_links == 0
            && scan.compared_content
    }

    /// 走査ジョブ（#940）の完了を受け、差分のプレビューを投函する。
    ///
    /// 呼び出し側（`FileOperationController`）が進捗ダイアログを閉じたあとに呼ぶ。閉じる前に
    /// 呼ぶと、走査の進捗ダイアログの上にプレビューが重なる。
    ///
    /// **ここでは開かず投函する**（#1942）。呼び出し元は `&mut WindowState` を握っており、
    /// プレビューのモーダルループはその借用と重なる——`&mut WindowState` を引数から外した
    /// だけでは閉じないので、開く場所ごと [`Self::open_preview`] へ移してある。走査の結果は
    /// 完了時点で確定しているので、`pending` をそのまま連れていく。
    pub fn on_scan_complete(window: HWND, pending: PendingSync) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::SyncPreview {
                pending: Box::new(pending),
            }),
        );
    }

    /// 同期プレビューを開き、承認されたら実行を投入する
    /// （[`ModalDialogKind::SyncPreview`] の配送先, #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——モードの初期値とフォントを**値で**取る（差分ゼロならここで畳む）。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して、承認されたプランを実行へ投入する。
    ///
    /// [`ModalDialogKind::SyncPreview`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::SyncPreview
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_preview(window: HWND, pending: PendingSync) {
        let scan = pending
            .collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        // --- 1. 開く前: 必要な値を取り出して借用を閉じる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if Self::closes_with_toast(&scan) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-sync-no-differences")));
            }
            return;
        }
        let mode = state.ui.ui_components.sync_mode.unwrap_or_default();
        let options = state.ui.ui_components.sync_options.unwrap_or_default();
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let outcome = dialog_service.show_sync_preview_dialog(
            window,
            SyncPreviewRequest {
                scan,
                source_path: &pending.source_root.address_bar_path(),
                target_path: &pending.target_root.address_bar_path(),
                mode,
                options,
                overrides: pending.overrides.clone(),
                // ← は左（同期元）を書き込み先にする。書けない FS（読み取り専用の書庫等）なら
                // プレビューで塞ぐ（#1383）。
                source_writable: pending.source_fs.as_writable().is_some(),
            },
            h_font,
        );

        // --- 3. 閉じた後: 取り直してから続きをやる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let plan = match outcome {
            SyncPreviewOutcome::Cancel => return,
            SyncPreviewOutcome::Rescan {
                mode,
                options,
                overrides,
            } => {
                // 「内容も比較」の切り替え（#1383）。選択を覚えてから同じ起点を走査し直す。
                // 収集先は作り直す（前回の結果へ積み足すと行が二重になる）。
                state.ui.ui_components.sync_mode = Some(mode);
                state.ui.ui_components.sync_options = Some(options);
                Self::submit_scan(
                    state,
                    PendingSync {
                        collected: Arc::new(Mutex::new(SyncScan::default())),
                        overrides,
                        ..pending
                    },
                );
                return;
            }
            SyncPreviewOutcome::Execute(plan) => plan,
        };
        // 選んだモードとオプションはセッション内で覚え、次回の初期値にする（同じモードで別
        // フォルダーを同期していくのが主用途。#861 の比較条件と同じ扱いで、config へは永続化
        // しない）。
        state.ui.ui_components.sync_mode = Some(plan.mode);
        state.ui.ui_components.sync_options = Some(plan.options);

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-sync-apply")));
        // **同期は転送の合流点（`submit_transfer_with_policy`）を通らない。恒久的な例外**（#1916）。
        //
        // 寄せられない理由は、実行内容が `(sources, dest)` に落ちないこと。プランは「宛先ごとに
        // 分かれたコピー群 ＋ ミラーの削除群」で、しかも**削除を先に流す順序**に意味がある
        // （種別違いの置き換えで順序が逆になると、置いたばかりのファイルを削除が持っていく。
        // `SyncApplyJob::execute`）。合流点は宛先 1 つの転送しか表せないので、寄せるには N ジョブ
        // へ割ることになり、通し進捗・キャンセル・その順序保証がまとめて壊れる。
        //
        // 操作前の確認（#1484）を重ねないのもここで決めている。同期は実行前に**差分の全件を
        // 一覧で見せて承認を取る**——「N 件をコピーします」より強い確認で、重ねると同じ問いが
        // 2 回になる（展開 / 圧縮の宛先入力ダイアログを確認の代わりと見なすのと同じ扱い）。
        //
        // **恒久的な例外なのは合流点を通ることについてで、個々の門番は 1 つずつ判断する。**
        // 既に決まっている分:
        //
        // - **無人モード（#1448）は効かない。** `SyncApplyJob::copy_differences` は想定外の
        //   衝突のリゾルバへ無人ポリシーを渡さない（`ConflictResolver::for_policy(.., None, ..)`）。
        //   承認済みの上書きは尋ねないので、残る問いは「プレビューに無かった衝突」だけ。
        // - **完了一覧（#1904）は組まない。** 同期は自前のプレビューで結果を見せる
        //   （`jobs.rs` の `cross_fs_copy_items` へ表示名を渡していない）。
        //
        // **合流点に次の門番を足す人へ**: この経路にも要るかを判断し、要らないと決めたなら
        // 上の形で理由をここへ書き足すこと。合流点を通らない経路の一覧と、それを縛るテストは
        // `submit_transfer_with_policy` 本体先頭のコメントと
        // `tests/transfer_convergence_test.rs` にある。
        FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_sync_apply(
                plan,
                pending.source_fs,
                pending.target_fs,
                Some(window.into()),
                pending.timestamp_tolerance,
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::navigator::{NavCommit, NavKind};
    use crate::domain::virtual_path::SearchQuery;
    use crate::infrastructure::search_filesystem::SearchFileSystem;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// 2 ペインを用意し、`state.services.job_manager` を実物に差し替える。走査ジョブの
    /// 投入可否を [`PendingSync`] の登録で観測するため、`with_job_manager_history` が
    /// 素通りする `None` のままだと「ガードで断った」と「job_manager が無いから何も
    /// 起きなかった」が区別できない。
    fn dual_pane_state() -> WindowState {
        let base = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut state = create_test_state_with_fs(base);
        push_second_pane(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        state
    }

    /// 指定ペインのカレントを検索結果ロケーション（合成ビュー）へ進める。
    fn navigate_pane_to_search(state: &mut WindowState, pane_index: usize) {
        let base_fs = state.services.file_system.clone();
        let query = SearchQuery::new("a");
        let search_fs = Arc::new(SearchFileSystem::new(
            base_fs,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            query.clone(),
        ));
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::Search {
                    base: Box::new(VirtualPath::from_physical(PathBuf::from("C:\\"))),
                    query: Box::new(query),
                },
                fs: search_fs,
                kind: NavKind::Push,
                target_name: None,
            });
    }

    /// 対照実験: 合成ビューが絡まない通常の 2 ペイン（別フォルダー同士）なら走査ジョブが
    /// 投入され、`pending_folder_sync` に登録される。ガードの効果を測る土台。
    #[test]
    fn sync_starts_scan_when_neither_side_is_a_synthetic_view() {
        let mut state = dual_pane_state();
        // 両ペインとも兄弟フォルダー（`C:\a` / `C:\b`）へ進め、重なり判定に引っかからない
        // 組み合わせにする（片方が `C:\` のままだと、もう片方の祖先になって重なる）。
        for (index, dir) in [(0usize, "C:\\a"), (1usize, "C:\\b")] {
            state.ui.pane_manager.panes[index]
                .active_tab_mut()
                .navigator
                .begin_navigation(NavCommit {
                    path: VirtualPath::from_physical(PathBuf::from(dir)),
                    fs: state.services.file_system.clone(),
                    kind: NavKind::Push,
                    target_name: None,
                });
        }

        FolderSyncController::start(&mut state);

        assert_eq!(
            state.ui.pending_folder_sync.len(),
            1,
            "合成ビューが絡まなければ走査ジョブが投入されるはず"
        );
    }

    /// 相手ペイン（逆ペイン）のカレントが検索結果なら、走査ジョブを投入せず断る（#2256）。
    #[test]
    fn sync_refuses_a_synthetic_view_on_either_side() {
        // (a) 相手ペイン（逆ペイン）が検索結果
        let mut state = dual_pane_state();
        navigate_pane_to_search(&mut state, 1);
        FolderSyncController::start(&mut state);
        assert!(
            state.ui.pending_folder_sync.is_empty(),
            "相手ペインが検索結果のときは走査ジョブを投入してはいけない"
        );

        // (b) 自ペイン（アクティブペイン）が検索結果
        let mut state = dual_pane_state();
        navigate_pane_to_search(&mut state, 0);
        FolderSyncController::start(&mut state);
        assert!(
            state.ui.pending_folder_sync.is_empty(),
            "自ペインが検索結果のときは走査ジョブを投入してはいけない"
        );
    }

    /// セクション見出し（`pinned://` / `drives://`）がどちら側にあっても走査ジョブを投入せず
    /// 断る（#2289）。同期元がピン留めの一覧だと、配下を列挙できずコピーは必ず失敗するのに
    /// ミラーの削除だけが同期先で成立していた。もう片側は実フォルダー（`C:\b`）なので、
    /// 断ったのは重なり判定ではなくこのガード。対照は
    /// `sync_starts_scan_when_neither_side_is_a_synthetic_view`。
    #[test]
    fn sync_refuses_a_section_listing_on_either_side() {
        for section in [
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
            crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
        ] {
            for section_pane in [0usize, 1usize] {
                let mut state = dual_pane_state();
                for index in [0usize, 1usize] {
                    let dir = if index == section_pane {
                        section
                    } else {
                        "C:\\b"
                    };
                    state.ui.pane_manager.panes[index]
                        .active_tab_mut()
                        .navigator
                        .begin_navigation(NavCommit {
                            path: VirtualPath::from_physical(PathBuf::from(dir)),
                            fs: state.services.file_system.clone(),
                            kind: NavKind::Push,
                            target_name: None,
                        });
                }

                FolderSyncController::start(&mut state);

                assert!(
                    state.ui.pending_folder_sync.is_empty(),
                    "{section} がペイン {section_pane} にあるときは走査ジョブを投入してはいけない"
                );
            }
        }
    }

    /// Shell 名前空間（PC・`shell:` の場所）がどちら側にあっても走査ジョブを投入せず断る
    /// （#2297）。`ShellFileSystem` は読み書きできないため、実フォルダーへ解決するもの
    /// （`shell:SendTo`）でも同じ扱い。
    #[test]
    fn sync_refuses_a_shell_location_on_either_side() {
        let this_pc = VirtualPath::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
        let send_to = VirtualPath::from_string("shell:SendTo");
        assert!(
            send_to.is_shell(),
            "shell:SendTo は実フォルダーへ解決しても Shell 名前空間として扱われるはず"
        );

        for shell_path in [this_pc, send_to] {
            for shell_pane in [0usize, 1usize] {
                let mut state = dual_pane_state();
                for index in [0usize, 1usize] {
                    let fs = state.services.file_system.clone();
                    let path = if index == shell_pane {
                        shell_path.clone()
                    } else {
                        VirtualPath::from_physical(PathBuf::from("C:\\b"))
                    };
                    state.ui.pane_manager.panes[index]
                        .active_tab_mut()
                        .navigator
                        .begin_navigation(NavCommit {
                            path,
                            fs,
                            kind: NavKind::Push,
                            target_name: None,
                        });
                }

                FolderSyncController::start(&mut state);

                assert!(
                    state.ui.pending_folder_sync.is_empty(),
                    "{shell_path:?} がペイン {shell_pane} にあるときは走査ジョブを投入してはいけない"
                );
            }
        }
    }

    /// `sync_refusal` は Shell とごみ箱を別々の理由（＝別の文言）で返す（#2297）。判定順の入れ替えや
    /// キーの取り違えを検出する。
    #[test]
    fn sync_refusal_names_the_shell_toast_but_keeps_the_recycle_bin_on_the_listing_toast() {
        let this_pc = VirtualPath::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
        let send_to = VirtualPath::from_string("shell:SendTo");
        assert!(send_to.is_shell());
        let recycle_bin =
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string());
        assert!(recycle_bin.is_recycle_bin());
        let a = VirtualPath::from_physical(PathBuf::from("C:\\a"));
        let b = VirtualPath::from_physical(PathBuf::from("C:\\b"));

        // 同期先の書き込み可否は Shell / 一覧の判定より後に見る（#2733）。Shell の FS も
        // `as_writable()` が `None` なので、偽を渡しても理由は化けないことを両方で確かめる。
        for target_writable in [true, false] {
            for shell_path in [&this_pc, &send_to] {
                assert_eq!(
                    sync_refusal(shell_path, &b, target_writable),
                    Some(SyncRefusal::ShellLocation)
                );
                assert_eq!(
                    sync_refusal(&a, shell_path, target_writable),
                    Some(SyncRefusal::ShellLocation)
                );
            }

            assert_eq!(
                sync_refusal(&recycle_bin, &b, target_writable),
                Some(SyncRefusal::NonFolderListing)
            );
            assert_eq!(
                sync_refusal(&a, &recycle_bin, target_writable),
                Some(SyncRefusal::NonFolderListing)
            );
        }

        assert_eq!(sync_refusal(&a, &b, true), None);
        assert_eq!(
            sync_refusal(&a, &b, false),
            Some(SyncRefusal::TargetNotWritable)
        );
    }

    /// 指定ペインのカレントを、書き込めない FS（[`MockReadOnlyFs`]）の `dir` へ進める。
    ///
    /// [`MockReadOnlyFs`]: crate::tests::mocks::MockReadOnlyFs
    fn navigate_pane_to_read_only(state: &mut WindowState, pane_index: usize, dir: &str) {
        let fs: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockReadOnlyFs(
            MockFileSystem::new(vec!["C:\\a", "C:\\b"]),
        ));
        assert!(fs.as_writable().is_none());
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::from_physical(PathBuf::from(dir)),
                fs,
                kind: NavKind::Push,
                target_name: None,
            });
    }

    /// 同期先（逆ペイン）が書き込めない FS なら走査ジョブを投入せず断る（#2733）。対照として、
    /// 同期元（アクティブペイン）だけが書き込めないときは走査へ進む——同期元は読むだけで、
    /// 左を書き込み先にする ← はプレビューで塞いである（#1383）。対照が無いと「書き込めない FS が
    /// どちらかにあれば断る」という緩すぎる判定でも通ってしまう。
    #[test]
    fn sync_refuses_a_read_only_target_but_not_a_read_only_source() {
        // (a) 同期先が書き込めない → 断る
        let mut state = dual_pane_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::from_physical(PathBuf::from("C:\\a")),
                fs: state.services.file_system.clone(),
                kind: NavKind::Push,
                target_name: None,
            });
        navigate_pane_to_read_only(&mut state, 1, "C:\\b");
        FolderSyncController::start(&mut state);
        assert!(
            state.ui.pending_folder_sync.is_empty(),
            "同期先が書き込めないときは走査ジョブを投入してはいけない"
        );
        // 断ったのが別のガード（重なり判定など）でなく書き込み可否であることを、同じペインの
        // 状態から引いた理由で確かめる。
        let (left, right) = (
            &state.ui.pane_manager.panes[0],
            &state.ui.pane_manager.panes[1],
        );
        assert_eq!(
            sync_refusal(
                left.get_current_path(),
                right.get_current_path(),
                right.get_current_fs().as_writable().is_some(),
            ),
            Some(SyncRefusal::TargetNotWritable)
        );

        // (b) 同期元だけが書き込めない → 走査する
        let mut state = dual_pane_state();
        navigate_pane_to_read_only(&mut state, 0, "C:\\a");
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::from_physical(PathBuf::from("C:\\b")),
                fs: state.services.file_system.clone(),
                kind: NavKind::Push,
                target_name: None,
            });
        FolderSyncController::start(&mut state);
        assert_eq!(
            state.ui.pending_folder_sync.len(),
            1,
            "同期元が書き込めないだけなら走査ジョブを投入するはず"
        );
    }
}
