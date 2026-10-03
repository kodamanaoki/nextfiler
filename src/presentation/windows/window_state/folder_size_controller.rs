//! フォルダーサイズのオンデマンド計算（#39）のコマンド本体と結果の反映。
//!
//! 選択項目の合計サイズを求めるジョブを投げ、途中経過と結果を
//! [`AppMessage::FolderSizeUpdate`] で受け取る。走査を UI スレッドで回すと、ネットワーク越しの
//! フォルダーでアプリが数十秒固まる（#1198 の轍）。
//!
//! **進捗ダイアログは出さない**（`FOLDER_SIZE` は `Dedicated`）。オンデマンドで気軽に押す操作
//! なので、押すたびにダイアログが開いては閉じるのでは使い物にならない。代わりに途中経過を
//! ステータスバーへ出し、中断は「別の場所へ移動する」「もう一度計算する」で起こす。
//!
//! 結果の出し先は 2 つある。
//!
//! - **ステータスバー**: 全対象の合計。直前に何を計算したかの読み取り口で、移動か次の計算まで残る。
//!   ただし出るのは**投入元のペイン・タブを見ているとき**だけ（`folder_size_segment`）。他の
//!   セグメントはアクティブペインのアクティブタブの話なので、そこへ別の場所の合計は混ぜない。
//! - **サイズ列**: 対象 1 件ごとの値。行に紐づくので、カーソルを動かしても残り、複数のフォルダーを
//!   順に測って見比べられる（フォルダーの行は通常 `<dir>` のまま）。
//!
//! [`AppMessage::FolderSizeUpdate`]: crate::presentation::windows::main_window::app_message::AppMessage::FolderSizeUpdate

use super::WindowState;
use crate::application::folder_size::{FolderSizeEntry, FolderSizeTarget, FolderSizeTotals};
use crate::application::folder_size_cache::{FolderSizeCache, FolderSizeCacheEntry};
use crate::application::item_model::format_with_commas;
use crate::application::job_manager::{FolderSizePhase, FolderSizeUpdate, JobId};
use crate::application::roles_updater::ViewId;
use crate::domain::FileSystem;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::{VirtualPath, location_match_key};
use crate::presentation::components::specs::ListViewOperation;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::itemviews::columns;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 進行中／直前のフォルダーサイズ計算（#39）。
///
/// ステータスバーはこれを読んで表示を組み立て、`None` なら何も出さない。
pub struct FolderSizeState {
    pub job_id: JobId,
    /// 投入元のペイン。結果をサイズ列へ載せる先。
    pub pane_index: usize,
    /// 投入元のタブ。完了までにタブを切り替えていたら列へは載せない（タブ切替は
    /// `NavKind::Replace` でナビゲーション側のキャンセル対象外のため、これが無いと
    /// **同じペインの別のタブ**へ数字を書いてしまう。#1054 / #1087 と同じ二段構え）。
    pub view_id: ViewId,
    /// 対象ごとの結果。完了通知を受けた時点で揃っている。
    pub collected: Arc<Mutex<Vec<FolderSizeEntry>>>,
    /// ここまでの合計。走査中は途中経過。
    pub totals: FolderSizeTotals,
    /// まだ走査中か。ステータスバーが「計算中」と「結果」を出し分けるのに使う。
    pub running: bool,
    /// 保持フィルター（#1347・#2229）のマスク付きで測ったなら、その照合語。
    /// `Some` なら [`FolderSizeController::apply_to_size_column`] はサイズ列へ書かない
    /// （理由は同メソッドのドキュメント）。
    pub mask: Option<String>,
    /// ディスク占有（#1481）も求める計算（「ディスク使用量を計算」）か。`true` ならステータスバーが
    /// 占有サイズ（とハードリンクの重複除外）を添える。サイズ列とキャッシュは論理値のまま。
    pub on_disk: bool,
}

/// 永続キャッシュ（#1415）に当たって `≈` で復元した 1 行。背景確認（#2327）の単位。
#[derive(Clone, Debug)]
pub(crate) struct CachedSizeHit {
    /// キャッシュのキー（正規 URL）。結果を受けたとき、今の一覧から行を引き直すのにも使う
    /// （安定 ID は再列挙で変わり、名前は合成一覧で重なる）。
    pub url: String,
    /// `Physical` の位置なら実パス。それ以外は背景確認の対象外。
    pub physical: Option<std::path::PathBuf>,
    /// 引いた時点の記録。無効化を「この記録が今も現役なら」に絞るのに使う。
    pub entry: FolderSizeCacheEntry,
}

/// 背景確認（#2327）の結果。`AppMessage::FolderSizeCacheChecked` のペイロード。
///
/// 投入元のペイン・タブを持たないのは、反映先がそこに限らないため（同じ記録を別のペイン・タブ・
/// 窓も `≈` で出している。[`FolderSizeController::discard_cached_rows`]）。
pub struct FolderSizeCheckResult {
    /// 直接 stat した mtime が記録と食い違った行。
    pub(crate) stale: Vec<CachedSizeHit>,
}

/// `hits` を 1 件ずつ `stat` し、記録（秒単位）と食い違ったものを返す。**背景スレッドで呼ぶ**
/// （テストからは `stat` を差し替えて同期に呼ぶ）。
///
/// stat できなかった（消えた・読めない）行は陳腐化と断定しない——消えたなら監視か次の列挙が
/// 行ごと片付ける。記録に mtime が無い行・実パスが無い行も飛ばす。`cancel` が立ったら
/// そこまでの分を返す。
fn stale_hits(
    hits: Vec<CachedSizeHit>,
    cancel: &AtomicBool,
    stat: impl Fn(&std::path::Path) -> Option<std::time::SystemTime>,
) -> Vec<CachedSizeHit> {
    let mut stale = Vec::new();
    for hit in hits {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let (Some(path), Some(saved)) = (hit.physical.as_deref(), hit.entry.modified) else {
            continue;
        };
        let Some(now) = stat(path) else {
            continue;
        };
        if crate::application::folder_size_cache::to_unix_secs(now) != saved {
            stale.push(hit);
        }
    }
    stale
}

pub struct FolderSizeController;

impl FolderSizeController {
    /// `IDM_TOOLS_FOLDER_SIZE` の本体。選択項目の合計サイズ計算を投入する。
    pub fn start(state: &mut WindowState, pane_index: usize) {
        Self::start_with(state, pane_index, false);
    }

    /// `IDM_TOOLS_FOLDER_SIZE_ON_DISK` の本体（#1481）。論理合計に加えディスク占有も求める。
    pub fn start_on_disk(state: &mut WindowState, pane_index: usize) {
        Self::start_with(state, pane_index, true);
    }

    fn start_with(state: &mut WindowState, pane_index: usize, on_disk: bool) {
        let Some((fs, targets)) = Self::collect_targets(state, pane_index) else {
            return;
        };
        if targets.is_empty() {
            Self::toast_warn(state, crate::fl!("toast-folder-size-no-target"));
            return;
        }
        // `collect_targets` が `Some` なら範囲内なので、この `else` には届かない。添字へ戻さず
        // `get()` のままにしているのは、範囲外を `None` で畳む規則をこのファイルで 1 つにするため。
        let Some(view_id) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab().view_id)
        else {
            return;
        };

        // 走らせられるのは 1 本だけ。押し直しは前の計算の取り消しでもある（結果の出し先が
        // ステータスバー 1 か所しか無いので、2 本走ると数字が交互に書き換わる）。
        Self::cancel_in_flight(state);

        let mask = Self::scope_mask(state);
        let collected = Arc::new(Mutex::new(Vec::new()));
        let Some(job_id) = state.services.job_manager.as_ref().and_then(|jm| {
            jm.request_folder_size(targets, fs, collected.clone(), mask.clone(), on_disk)
        }) else {
            return;
        };

        state.ui.folder_size = Some(FolderSizeState {
            job_id,
            pane_index,
            view_id,
            collected,
            totals: FolderSizeTotals::default(),
            running: true,
            mask,
            on_disk,
        });
        super::StatusUiController::update_status_info(state);
    }

    /// 保持フィルター（#1347）の照合語を、フォルダーサイズ計算の配下展開にも効かせるかを
    /// 決める（#2229）。
    ///
    /// [`OmnibarController::held_scope_mask`] へそのまま委譲する。`collect_targets` が対象を
    /// 取るのは常に一覧（[`Pane::get_selected_file_items`]）で、ツリー側の選択は見ない
    /// （ツリー用の別入口が無い）ため、ツリーにフォーカスがあるかどうかで場合分けする必要は無い。
    ///
    /// [`Pane::get_selected_file_items`]: crate::presentation::components::pane::Pane::get_selected_file_items
    fn scope_mask(state: &WindowState) -> Option<String> {
        super::OmnibarController::held_scope_mask(state)
    }

    /// 走査ジョブからの通知（途中経過・完了・中断）を受ける。
    ///
    /// in-flight の `JobId` と一致しないものは、キャンセル済みの古い要求が投函した残り。
    /// 捨てないと、新しい計算の表示を古い数字が上書きする。
    pub fn handle_update(state: &mut WindowState, payload: FolderSizeUpdate) {
        let Some(current) = state.ui.folder_size.as_mut() else {
            return;
        };
        if current.job_id != payload.job_id {
            return;
        }

        match payload.phase {
            FolderSizePhase::Running => {
                current.totals = payload.totals;
            }
            FolderSizePhase::Finished => {
                current.totals = payload.totals;
                current.running = false;
                Self::apply_to_size_column(state);
                Self::record_to_cache(state);
            }
            // 中断は表示ごと畳む。途中までの合計を残すと、実際より小さい数字が最終値の顔で
            // 残り続ける。
            FolderSizePhase::Cancelled => {
                state.ui.folder_size = None;
            }
        }
        super::StatusUiController::update_status_info(state);
    }

    /// 進行中の計算を捨てる（移動・再計算時）。
    ///
    /// 表示も一緒に消す。移動先で前の場所の合計が残っていると、今いる場所の数字に見える。
    pub fn cancel_in_flight(state: &mut WindowState) {
        let Some(previous) = state.ui.folder_size.take() else {
            return;
        };
        if previous.running
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(previous.job_id);
        }
    }

    /// 対象ペインの現在 FS と、集計対象の項目を取り出す。
    ///
    /// フォルダーだけでなく選択中のファイルも対象にする（「選択したものは合わせて何バイトか」に
    /// 答えるため）。`..` は落とす——その `FileItem` の path は親フォルダー自身なので、
    /// フォーカスフォールバックで拾うと親フォルダー全体を測ってしまう（#1113 / #939 と同じ入口ガード）。
    ///
    /// 範囲外の `pane_index` は `None`（`NavigationController::get_focused_item` と同じ規則,
    /// #2181 / #2184）。添字で引くと panic するが、呼び出し元は「対象なし」として畳めばよい。
    fn collect_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<(Arc<dyn FileSystem>, Vec<FolderSizeTarget>)> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let current_path = pane.get_current_path();
        let targets = pane
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir)
            .map(|item| {
                let is_dir = item.file_type.is_dir();
                // 永続キャッシュ（#1415）のキーはフォルダーだけ（ファイルはキャッシュしない）。
                let cache_key = is_dir
                    .then(|| {
                        crate::application::navigator::canonical_url_of(
                            current_path,
                            &item.name,
                            &item.path,
                        )
                    })
                    .flatten();
                FolderSizeTarget {
                    path: current_path
                        .child_for_listing_item(&item.path.to_string_lossy(), &item.name),
                    is_dir,
                    name: item.name,
                    size: item.size,
                    cache_key,
                    modified: item.last_modified,
                }
            })
            .collect();
        Some((pane.get_current_fs(), targets))
    }

    /// 対象ごとの結果をサイズ列へ載せ、並べ替えの比較キーにも載せる（#1426）。
    ///
    /// 行の特定は**表示 index ではなく名前**で行い、書き込みキーは安定 ID にする。走査中に
    /// 並べ替えや差分更新が入って行が動いていても、正しい行へ載せるため（#548 が避けた誤適用）。
    /// 読めなかった対象には何も書かない——0 バイトと書くと「空のフォルダー」に見える。
    ///
    /// 出し先は**表示（サイズ列のセルテキスト）と比較キー（数値）の 2 つ**で、同じ 1 回の走査から
    /// 両方へ配る。文字列だけでは並べ替えられず、数値だけではフォルダー行の ` <dir>` が残るため、
    /// どちらか片方に寄せることはできない。
    ///
    /// **マスク付きで測った結果はサイズ列へ書かない（#2229）。** 保持フィルターを解除した後も、
    /// マスクで絞った値がそのフォルダーの「サイズ」として一覧に残ってしまう——絞った値は
    /// マスクという前提込みの数字であって、フォルダーそのものの合計ではない。結果はステータス
    /// バー（マスク付きの文言）だけで見せる。
    fn apply_to_size_column(state: &mut WindowState) {
        let Some(current) = state.ui.folder_size.as_ref() else {
            return;
        };
        if current.mask.is_some() {
            return;
        }
        let pane_index = current.pane_index;
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        // 投入時と別のタブを見ているなら載せない（そのタブの行ではない）。
        if pane.active_tab().view_id != current.view_id {
            return;
        }
        let Some(list_view) = pane.active_tab().list_view.as_ref() else {
            return;
        };

        let measured: Vec<(String, u64)> = current
            .collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|entry| {
                entry
                    .outcome
                    .as_ref()
                    .ok()
                    .map(|totals| (entry.target.name.clone(), totals.bytes))
            })
            .collect();

        let mut updates: Vec<(usize, u64)> = Vec::new();
        list_view.for_each_item(&mut |_index, stable_id, item| {
            if let Some((_, bytes)) = measured.iter().find(|(name, _)| *name == item.name) {
                updates.push((stable_id, *bytes));
            }
        });
        if updates.is_empty() {
            return;
        }
        for &(stable_id, bytes) in &updates {
            list_view.apply_resolved_cell_text(stable_id, columns::SIZE, format_with_commas(bytes));
        }
        let reordered = list_view.apply_measured_sizes(&updates);

        // ここから先はビューの借用を手放してから触る。
        //
        // 世代は**並べ替えが起きたかに関わらず**進める。5 万件超で背景ソート（#540 経路B）が
        // 飛行中だと、そのジョブは計算前のキーのスナップショットで並べており、世代を据え置くと
        // 完了通知が世代一致と見なされて計算を反映しない order がモデルへ被さる。進めておけば
        // `handle_sort_done` が世代不一致を見て、利用者の要求したロールで同期に掛け直す
        // （自然順切替 `apply_natural_sort` と同じ扱い）。
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .bump_sort_generation();
        if reordered {
            // 表示順が変わったので解決層の並びも取り直す（`apply_sort_sync` と同じ後始末）。
            super::RolesController::seed_roles_updater_for_pane(state, pane_index);
        }
    }

    /// 完了時、フォルダー対象の結果を永続キャッシュ（#1415）へ記録する。
    ///
    /// [`apply_to_size_column`](Self::apply_to_size_column) とは**独立**に行う——表示は
    /// 投入元のタブを見ているときしか書けないが、計算結果そのものは次にそのフォルダーを
    /// 開いたときのために残す価値がある（タブを切り替えていても記録する）。
    ///
    /// `mask` 付きの計算は記録しない（保持フィルターの照合語という前提込みの値なので、
    /// 素の合計として保存すると次回の照合がマスク無しの表示と食い違う）。ファイル対象・
    /// `cache_key` が無い対象（`collect_targets` がファイルには `None` を積む）・読めなかった
    /// 対象は素通りする。partial な結果（読めない枝・飛ばしたリンクあり）は
    /// [`FolderSizeCache::record`] 自身が拒否する。
    fn record_to_cache(state: &WindowState) {
        let Some(current) = state.ui.folder_size.as_ref() else {
            return;
        };
        if current.mask.is_some() {
            return;
        }
        let Some(cache) = state.services.folder_size_cache.as_ref() else {
            return;
        };
        let now = std::time::SystemTime::now();
        let collected = current.collected.lock().unwrap_or_else(|e| e.into_inner());
        for entry in collected.iter() {
            if !entry.target.is_dir {
                continue;
            }
            let Some(key) = entry.target.cache_key.as_deref() else {
                continue;
            };
            let Ok(totals) = &entry.outcome else {
                continue;
            };
            cache.record(key, *totals, entry.target.modified, now);
        }
    }

    /// 一覧確定直後、永続キャッシュ（#1415）に載っている値をフォルダー行へ復元する。
    ///
    /// `cache.is_empty()` なら即 `false`（走査そのものを省く）。フォルダー行（`..` を除く）
    /// ごとに正規 URL を組み、`cache.lookup` が返した値を [`ListViewOperation::apply_cached_cell_text`]
    /// でサイズ列へ**キャッシュ由来の印（stale）付きで**書く——その場で測った値ではないので、
    /// 描画は薄い色になる（`ItemListView` の描画側）。
    ///
    /// 比較キー（並べ替え）へは実測と同じ [`ListViewOperation::apply_measured_sizes`] で載せる
    /// ——キャッシュ由来でも並べ替えには使える値だから（呼び出し側は set_model 直後で、解決層の
    /// seed はこの後に走るので、並びが変わっても後始末は要らない）。
    ///
    /// mtime 照合に食い違うフォルダーは `cache.lookup` がエントリごと削除して `None` を返すので、
    /// ここでは黙って飛ばす（測り直しは呼び出し側の明示操作でしか起きない）。
    ///
    /// 当たった行を返す。一覧の mtime は NTFS では中身の変化に
    /// 追随しないので、呼び出し側はこれを [`begin_stale_check`](Self::begin_stale_check) へ渡して
    /// 背景で直接 stat し直す（#2327）。
    pub(crate) fn apply_cached_sizes(
        lv: &dyn ListViewOperation,
        current: &VirtualPath,
        cache: &FolderSizeCache,
    ) -> Vec<CachedSizeHit> {
        if cache.is_empty() {
            return Vec::new();
        }
        // 走査中はビューへ書かない（`for_each_item` はビューの状態を借りたままコールバックを
        // 回すので、中で書くと状態への可変参照が 2 本生きる）。集めてから書く
        // （`apply_to_size_column` と同じ形）。
        let mut updates: Vec<(usize, u64)> = Vec::new();
        let mut hits: Vec<CachedSizeHit> = Vec::new();
        lv.for_each_item(&mut |_index, stable_id, item| {
            if item.file_type == FileType::ParentDir || !item.file_type.is_dir() {
                return;
            }
            let Some(location) =
                crate::application::navigator::child_location_of(current, &item.name, &item.path)
            else {
                return;
            };
            let url = location.to_canonical_url();
            if let Some(entry) = cache.lookup(&url, item.last_modified) {
                updates.push((stable_id, entry.bytes));
                hits.push(CachedSizeHit {
                    physical: match location {
                        VirtualPath::Physical(path) => Some(path),
                        _ => None,
                    },
                    url,
                    entry,
                });
            }
        });
        if updates.is_empty() {
            return Vec::new();
        }
        for &(stable_id, bytes) in &updates {
            lv.apply_cached_cell_text(
                stable_id,
                columns::SIZE,
                format!("≈{}", format_with_commas(bytes)),
            );
        }
        lv.apply_measured_sizes(&updates);
        hits
    }

    /// キャッシュに当たった行（[`apply_cached_sizes`](Self::apply_cached_sizes) の戻り値）を、
    /// **背景スレッドで直接 stat して**陳腐化を確かめ始める（#2327）。
    ///
    /// ローカル NTFS では、子フォルダーの直下が変わっても親の一覧に載る子の更新日時は
    /// 誰かがそのフォルダーを直接開くまで古いままで（実測）、`cache.lookup` の照合では
    /// 見抜けない。記録時の値（`FolderSizeJob` が直接 stat した値）と今の直接 stat を比べる。
    ///
    /// - 対象は `Physical` の位置（ローカル・UNC・マップドライブ。検索結果の行も含む）で、
    ///   記録に mtime があるものだけ。クラウドは一覧の値が API 由来で `lookup` の照合で足り、
    ///   書庫は変わらない。
    /// - **UI スレッドで stat しない**（SMB で数十秒ブロックしうる、#1198）。結果は
    ///   `AppMessage::FolderSizeCacheChecked` で [`handle_stale_checked`](Self::handle_stale_checked)
    ///   へ戻る。
    /// - 同じタブの前の確認は止める（[`Tab::folder_size_check_cancel`]）。新しい列挙が確定した
    ///   時点で前の一覧の確認は用済みで、遅い NAS で待つだけのスレッドを積み上げないため。
    /// - 直下の変化しか分からない（孫以下の変化はフォルダー自身の mtime を動かさない）。そこは
    ///   従来どおり `≈` の表示（計算時点の値）で示す。
    ///
    /// [`Tab::folder_size_check_cancel`]: super::tab::Tab::folder_size_check_cancel
    pub(crate) fn begin_stale_check(
        state: &mut WindowState,
        pane_index: usize,
        tab_index: usize,
        hits: Vec<CachedSizeHit>,
    ) {
        let hwnd_raw = state.ui.main_window.map_or(0, |h| h.0 as isize);
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| p.tabs.get_mut(tab_index))
        else {
            return;
        };
        if let Some(previous) = tab.folder_size_check_cancel.take() {
            previous.store(true, Ordering::Relaxed);
        }
        let hits: Vec<CachedSizeHit> = hits
            .into_iter()
            .filter(|hit| hit.physical.is_some() && hit.entry.modified.is_some())
            .collect();
        if hits.is_empty() || hwnd_raw == 0 {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        tab.folder_size_check_cancel = Some(cancel.clone());

        let spawned = std::thread::Builder::new()
            .name("nf-folder-size-check".to_string())
            .spawn(move || {
                let stale = stale_hits(
                    hits,
                    &cancel,
                    crate::infrastructure::local_filesystem::query::direct_modified,
                );
                if stale.is_empty() {
                    return;
                }
                use crate::presentation::windows::main_window::app_message::{
                    AppMessage, post_app_message,
                };
                // 取り消されていても、見つけた分は投函する。キャッシュの無効化は表示と無関係な
                // 事実で、ビューへの反映は受信側が今の各一覧の位置で引き直す。
                post_app_message(
                    windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                    AppMessage::FolderSizeCacheChecked(FolderSizeCheckResult { stale }),
                );
            });
        // `thread::spawn` は生成失敗で panic する（UI スレッドからの経路）。確認は次の列挙に委ねる。
        if let Err(e) = spawned {
            log::warn!("Failed to spawn folder size cache check: {e}");
        }
    }

    /// 背景確認（#2327）の結果を受ける。
    ///
    /// 1. **キャッシュは表示と無関係に**無効化する（stat の結果は事実なので）。ただし
    ///    [`FolderSizeCache::invalidate_if_unchanged`] で、確認に使った記録が今も現役のときだけ
    ///    ——確認中に測り直された新しい記録は消さない。
    /// 2. 表示を外すのは、1 で消せた行と、記録が既に無い行（別のペインの確認・監視が先に消した）。
    ///    記録が測り直しで置き換わっていた行だけは触らない（`≈` がどちらの記録由来か分からない）。
    /// 3. 外す先は**投入元のタブに限らない**。同じ記録を別のペイン・タブ・窓も `≈` で出している
    ///    ことがあり、親の監視にはこの変化が届かないので、ここで外さないと再列挙まで残る。
    ///    この窓の全タブへは [`discard_cached_rows`](Self::discard_cached_rows) で、他の窓へは
    ///    `AppMessage::FolderSizeCacheDiscarded` でキーを配る（キャッシュはプロセス内で共有）。
    pub fn handle_stale_checked(state: &mut WindowState, result: FolderSizeCheckResult) {
        let Some(cache) = state.services.folder_size_cache.clone() else {
            return;
        };
        let discard: Vec<String> = result
            .stale
            .iter()
            .filter(|hit| {
                cache.invalidate_if_unchanged(&hit.url, &hit.entry)
                    || cache.lookup(&hit.url, None).is_none()
            })
            .map(|hit| location_match_key(&hit.url))
            .collect();
        if discard.is_empty() {
            return;
        }
        Self::discard_cached_rows(state, &discard);

        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        let own = state.ui.main_window;
        for hwnd in crate::presentation::windows::window_registry::all() {
            if Some(hwnd) != own {
                post_app_message(hwnd, AppMessage::FolderSizeCacheDiscarded(discard.clone()));
            }
        }
    }

    /// この窓の全ペイン・全タブ（隠れたタブも）で、位置のキー（`location_match_key`）が `keys` に
    /// 含まれるフォルダー行の `≈` 表示と比較キーを外す（#2327）。
    ///
    /// - 行は名前でなく、各タブの今の場所から `child_location_of` で組んだ位置のキーで引く
    ///   （`apply_cached_sizes` と同じ組み方。`pinned://` / `tag://` / `search://` の一覧には
    ///   別の場所の同名フォルダーが並ぶ）。
    /// - 外すのは stale な上書きだけ（`discard_cached_sizes`）なので、その場で測った値は消えない。
    /// - 外したタブは世代を進め（飛行中の背景ソートは外す前のキーで並べている）、並びが変わった
    ///   アクティブタブのペインは解決層を seed し直す（[`apply_to_size_column`](Self::apply_to_size_column)
    ///   と同じ後始末、#1426）。
    pub fn discard_cached_rows(state: &mut WindowState, keys: &[String]) {
        let mut reseed: Vec<usize> = Vec::new();
        for (pane_index, pane) in state.ui.pane_manager.panes.iter_mut().enumerate() {
            let active = pane.active_tab_index();
            for (tab_index, tab) in pane.tabs.iter_mut().enumerate() {
                let listing = tab.navigator.get_current_path().clone();
                let Some(lv) = tab.list_view.as_ref() else {
                    continue;
                };
                let mut ids: Vec<usize> = Vec::new();
                lv.for_each_item(&mut |_index, stable_id, item| {
                    if !item.file_type.is_dir() || item.file_type == FileType::ParentDir {
                        return;
                    }
                    let Some(location) = crate::application::navigator::child_location_of(
                        &listing, &item.name, &item.path,
                    ) else {
                        return;
                    };
                    if keys.contains(&location_match_key(&location.to_canonical_url())) {
                        ids.push(stable_id);
                    }
                });
                if ids.is_empty() {
                    continue;
                }
                let reordered = lv.discard_cached_sizes(&ids);
                tab.bump_sort_generation();
                if reordered && tab_index == active && !reseed.contains(&pane_index) {
                    reseed.push(pane_index);
                }
            }
        }
        for pane_index in reseed {
            super::RolesController::seed_roles_updater_for_pane(state, pane_index);
        }
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::presentation::components::specs::ListViewOperation;
    use crate::presentation::windows::window_state::pane_test_support::{
        MeasurementHandles, create_test_state, seed_list_with_viewport_observing_measurement,
    };
    use std::path::{Path, PathBuf};

    fn dir_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn file_item(name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            crate::domain::FileType::File,
            size,
            None,
            0,
        )
    }

    fn target(name: &str, is_dir: bool) -> FolderSizeTarget {
        let path = crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(format!(
            r"C:\{name}"
        )));
        FolderSizeTarget {
            cache_key: is_dir.then(|| path.to_canonical_url()),
            path,
            name: name.to_string(),
            size: 0,
            is_dir,
            modified: None,
        }
    }

    fn entry(name: &str, bytes: u64) -> FolderSizeEntry {
        FolderSizeEntry {
            target: target(name, true),
            outcome: Ok(FolderSizeTotals {
                bytes,
                files: 1,
                ..Default::default()
            }),
        }
    }

    /// 一覧に `items` を載せ、`entries` を測り終えた状態の in-flight を据える。返すのは
    /// 結果の出し先（サイズ列のセルテキストと比較キー）の観測ハンドル。
    fn state_with_measurement(
        items: Vec<FileItem>,
        entries: Vec<FolderSizeEntry>,
    ) -> (WindowState, MeasurementHandles) {
        let mut state = create_test_state();
        let cells = seed_list_with_viewport_observing_measurement(&mut state, items, 10);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.folder_size = Some(FolderSizeState {
            job_id: JobId::from_raw(1),
            pane_index: 0,
            view_id,
            collected: Arc::new(Mutex::new(entries)),
            totals: FolderSizeTotals::default(),
            running: true,
            mask: None,
            on_disk: false,
        });
        (state, cells)
    }

    /// [`state_with_measurement`] と同じだが、マスク付き（保持フィルターの照合語で絞った）
    /// 計算として据える。
    fn state_with_masked_measurement(
        items: Vec<FileItem>,
        entries: Vec<FolderSizeEntry>,
        mask: &str,
    ) -> (WindowState, MeasurementHandles) {
        let (mut state, cells) = state_with_measurement(items, entries);
        state.ui.folder_size.as_mut().unwrap().mask = Some(mask.to_string());
        (state, cells)
    }

    fn finished(bytes: u64) -> FolderSizeUpdate {
        FolderSizeUpdate {
            job_id: JobId::from_raw(1),
            totals: FolderSizeTotals {
                bytes,
                files: 1,
                ..Default::default()
            },
            phase: FolderSizePhase::Finished,
        }
    }

    /// 完了で、測った対象の行のサイズ列へ値が載る。**測っていない行には何も書かない**
    /// （書くと、一覧が持つファイルサイズを計算結果で塗り替えることになる）。
    #[test]
    fn finishing_writes_the_measured_size_into_the_size_column() {
        let (mut state, handles) = state_with_measurement(
            vec![dir_item("sub"), file_item("a.txt", 10)],
            vec![entry("sub", 12_345)],
        );

        FolderSizeController::handle_update(&mut state, finished(12_345));

        let cells = handles.cells.lock().unwrap();
        assert_eq!(
            cells.get(&(0, columns::SIZE)).map(String::as_str),
            Some("12,345"),
            "測ったフォルダーの行にカンマ区切りで載るべき: {cells:?}"
        );
        assert!(
            !cells.contains_key(&(1, columns::SIZE)),
            "測っていない行には書かない: {cells:?}"
        );
    }

    /// マスク付き（保持フィルターの照合語で絞った）結果はサイズ列へ書かない（#2229）。
    /// 保持を解除した後もマスクで絞った値がフォルダーの「サイズ」として残ってしまうため。
    #[test]
    fn masked_result_is_not_written_to_the_size_column() {
        let (mut state, handles) = state_with_masked_measurement(
            vec![dir_item("sub")],
            vec![entry("sub", 12_345)],
            "*.jpg",
        );

        FolderSizeController::handle_update(&mut state, finished(12_345));

        assert!(
            handles.cells.lock().unwrap().is_empty(),
            "マスク付きの結果はサイズ列へ書いてはならない"
        );
        assert!(
            handles.measured.lock().unwrap().is_empty(),
            "マスク付きの結果は並べ替えの比較キーにも載せてはならない"
        );
        assert!(
            !state.ui.folder_size.as_ref().unwrap().running,
            "列へ書けなくても計算自体は終わっている"
        );
    }

    // ─── 永続キャッシュへの記録（#1415） ────────────────────────────────────

    fn cache_state(
        items: Vec<FileItem>,
        entries: Vec<FolderSizeEntry>,
    ) -> (
        WindowState,
        Arc<crate::application::folder_size_cache::FolderSizeCache>,
    ) {
        let (mut state, _handles) = state_with_measurement(items, entries);
        let cache = Arc::new(crate::application::folder_size_cache::FolderSizeCache::new());
        state.services.folder_size_cache = Some(cache.clone());
        (state, cache)
    }

    /// 完了で、Ok・非 partial なフォルダー対象がキャッシュへ記録される。ファイル対象は
    /// `cache_key` が無いので記録されない。
    #[test]
    fn finishing_records_into_the_cache() {
        let dir_target = target("sub", true);
        let file_target = target("a.txt", false);
        let (mut state, cache) = cache_state(
            vec![dir_item("sub"), file_item("a.txt", 10)],
            vec![
                FolderSizeEntry {
                    target: dir_target.clone(),
                    outcome: Ok(FolderSizeTotals {
                        bytes: 12_345,
                        files: 1,
                        ..Default::default()
                    }),
                },
                FolderSizeEntry {
                    target: file_target,
                    outcome: Ok(FolderSizeTotals {
                        bytes: 10,
                        files: 1,
                        ..Default::default()
                    }),
                },
            ],
        );

        FolderSizeController::handle_update(&mut state, finished(12_355));

        let key = dir_target.cache_key.as_deref().unwrap();
        assert_eq!(
            cache.lookup(key, None).map(|e| e.bytes),
            Some(12_345),
            "フォルダー対象は記録されるはず"
        );
        assert_eq!(
            cache.snapshot().len(),
            1,
            "ファイル対象（cache_key 無し）は記録されないはず: {:?}",
            cache.snapshot()
        );
    }

    /// マスク付きの結果はキャッシュへも記録しない（表示と同じ理由）。
    #[test]
    fn masked_result_is_not_cached() {
        let (mut state, cache) = cache_state(vec![dir_item("sub")], vec![entry("sub", 999)]);
        state.ui.folder_size.as_mut().unwrap().mask = Some("*.jpg".to_string());

        FolderSizeController::handle_update(&mut state, finished(999));

        assert!(
            cache.is_empty(),
            "マスク付きの結果はキャッシュしてはならない"
        );
    }

    /// partial な結果（読めない枝がある等）は記録しない（`FolderSizeCache::record` 自身が拒否する）。
    #[test]
    fn partial_result_is_not_cached() {
        let dir_target = target("sub", true);
        let (mut state, cache) = cache_state(
            vec![dir_item("sub")],
            vec![FolderSizeEntry {
                target: dir_target,
                outcome: Ok(FolderSizeTotals {
                    bytes: 999,
                    files: 1,
                    unreadable: 1,
                    ..Default::default()
                }),
            }],
        );

        FolderSizeController::handle_update(&mut state, finished(999));

        assert!(cache.is_empty(), "partial な結果はキャッシュしてはならない");
    }

    /// タブが違っても記録はする（表示（サイズ列）とは独立）。
    #[test]
    fn a_result_for_another_tab_is_still_cached() {
        let dir_target = target("sub", true);
        let (mut state, cache) = cache_state(
            vec![dir_item("sub")],
            vec![FolderSizeEntry {
                target: dir_target.clone(),
                outcome: Ok(FolderSizeTotals {
                    bytes: 999,
                    files: 1,
                    ..Default::default()
                }),
            }],
        );
        state.ui.folder_size.as_mut().unwrap().view_id = ViewId(u64::MAX);

        FolderSizeController::handle_update(&mut state, finished(999));

        let key = dir_target.cache_key.as_deref().unwrap();
        assert_eq!(
            cache.lookup(key, None).map(|e| e.bytes),
            Some(999),
            "別タブでも計算結果自体は記録されるべき"
        );
    }

    // ─── 一覧確定時のキャッシュ適用（#1415） ────────────────────────────────

    /// `create_test_state` の表示フォルダー（`C:\`）で `item` を開いたときの正規 URL。
    /// 本番の `apply_cached_sizes` と同じ `canonical_url_of` で組む。
    fn listing_key(item: &FileItem) -> String {
        let current =
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(r"C:\"));
        crate::application::navigator::canonical_url_of(&current, &item.name, &item.path)
            .expect("ローカルのフォルダー行は正規 URL を持つ")
    }

    fn secs(n: u64) -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(n)
    }

    /// キャッシュを据えてから一覧を確定させる（`apply_items_to_pane` 経由）。
    fn list_with_cache(
        items: Vec<FileItem>,
        cache: Arc<FolderSizeCache>,
    ) -> (WindowState, MeasurementHandles) {
        let mut state = create_test_state();
        state.services.folder_size_cache = Some(cache);
        let handles = seed_list_with_viewport_observing_measurement(&mut state, items, 10);
        (state, handles)
    }

    fn totals(bytes: u64) -> FolderSizeTotals {
        FolderSizeTotals {
            bytes,
            files: 1,
            ..Default::default()
        }
    }

    /// 一覧確定で、キャッシュに載っているフォルダー行のサイズ列へ `≈` 付きで**キャッシュ由来として**
    /// 書かれ、比較キーにも載る。実測側（`cells`）には書かれない——書くと薄い表示にならない。
    #[test]
    fn completed_listing_applies_cached_sizes_as_stale() {
        let sub = dir_item("sub");
        let cache = Arc::new(FolderSizeCache::new());
        cache.record(&listing_key(&sub), totals(12_345), None, secs(1_000));

        let (_state, handles) = list_with_cache(vec![sub, file_item("a.txt", 10)], cache);

        let cached = handles.cached_cells.lock().unwrap();
        assert_eq!(
            cached.get(&(0, columns::SIZE)).map(String::as_str),
            Some("≈12,345"),
            "キャッシュの値がフォルダー行へ載るべき: {cached:?}"
        );
        assert!(
            !cached.contains_key(&(1, columns::SIZE)),
            "ファイル行には書かない: {cached:?}"
        );
        assert_eq!(*handles.measured.lock().unwrap(), vec![(0, 12_345)]);
        assert!(
            handles.cells.lock().unwrap().is_empty(),
            "キャッシュ由来の値を実測として書いてはならない"
        );
    }

    /// 行の mtime が記録時と食い違えば適用しない（エントリも捨てられる）。
    #[test]
    fn cached_size_with_changed_mtime_is_not_applied() {
        let sub = FileItem::new(
            "sub".to_string(),
            PathBuf::from(r"C:\sub"),
            FileType::Directory,
            0,
            Some(secs(600)),
            0,
        );
        let cache = Arc::new(FolderSizeCache::new());
        cache.record(
            &listing_key(&sub),
            totals(12_345),
            Some(secs(500)),
            secs(1_000),
        );

        let (_state, handles) = list_with_cache(vec![sub], cache.clone());

        assert!(handles.cached_cells.lock().unwrap().is_empty());
        assert!(handles.measured.lock().unwrap().is_empty());
        assert!(cache.is_empty(), "食い違ったエントリは捨てられるべき");
    }

    /// 隠れたタブへ着地した列挙の確定（`handle_list_dir_complete` の非アクティブ経路）でも適用する。
    #[test]
    fn hidden_tab_completion_applies_cached_sizes() {
        use crate::application::job_manager::ListDirCompletion;
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::windows::window_state::DirectoryListingController;

        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let cache = Arc::new(FolderSizeCache::new());
        state.services.folder_size_cache = Some(cache.clone());

        // 既存の隠れたタブのテスト
        // （`handle_list_dir_complete_registers_a_settled_listing_that_lands_on_a_hidden_tab`）
        // と同じ組み方。隠れたタブにだけ観測用のモックを差し込む。
        let hidden_path = VirtualPath::from_physical(PathBuf::from(r"C:\hidden"));
        let hidden = state.ui.pane_manager.panes[0].add_tab(hidden_path.clone());
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            hidden,
            "前提: 足したタブは隠れている"
        );
        let mock = crate::tests::mocks::ui_mock::MockListView::new();
        let cached_cells = mock.cached_cells.clone();
        let job = JobId::from_raw(1);
        {
            let tab = &mut state.ui.pane_manager.panes[0].tabs[hidden];
            tab.list_view = Some(Box::new(mock));
            tab.in_flight_listing = Some(job);
        }

        let sub = FileItem::new(
            "sub".to_string(),
            PathBuf::from(r"C:\hidden\sub"),
            FileType::Directory,
            0,
            Some(secs(500)),
            0,
        );
        let key =
            crate::application::navigator::canonical_url_of(&hidden_path, &sub.name, &sub.path)
                .expect("正規 URL を持つ");
        cache.record(&key, totals(777), Some(secs(500)), secs(1_000));
        // 背景確認（#2327）の起動も見る。投函先が無いと起こさないので存在しない窓を据える。
        state.ui.main_window = Some(windows::Win32::Foundation::HWND(std::ptr::dangling_mut()));

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: hidden_path.clone(),
                result: Ok(PreparedListing {
                    path: hidden_path,
                    fs,
                    items: vec![sub],
                    kind: NavKind::Settle,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            cached_cells
                .lock()
                .unwrap()
                .get(&(0, columns::SIZE))
                .map(String::as_str),
            Some("≈777"),
            "隠れたタブの確定でもキャッシュが適用されるべき"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs[hidden]
                .folder_size_check_cancel
                .is_some(),
            "隠れたタブの確定でも背景確認を起こすべき（#2327）"
        );
    }

    // ─── 背景 stat による陳腐化確認（#2327） ────────────────────────────────

    /// `create_test_state` の表示フォルダー（`C:\`）で mtime 付きのフォルダー行。
    fn dir_item_modified(name: &str, modified: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::Directory,
            0,
            Some(secs(modified)),
            0,
        )
    }

    /// `sub`（記録 mtime 500）をキャッシュに載せて一覧を確定し、復元で当たった行を返す。
    fn listed_with_cached_sub() -> (
        WindowState,
        MeasurementHandles,
        Arc<FolderSizeCache>,
        Vec<CachedSizeHit>,
    ) {
        let sub = dir_item_modified("sub", 500);
        let cache = Arc::new(FolderSizeCache::new());
        cache.record(
            &listing_key(&sub),
            totals(12_345),
            Some(secs(500)),
            secs(1_000),
        );
        let (state, handles) = list_with_cache(vec![sub, file_item("a.txt", 10)], cache.clone());
        let current = state.ui.pane_manager.panes[0].get_current_path().clone();
        let hits = FolderSizeController::apply_cached_sizes(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_deref()
                .unwrap(),
            &current,
            &cache,
        );
        (state, handles, cache, hits)
    }

    fn checked(_state: &WindowState, stale: Vec<CachedSizeHit>) -> FolderSizeCheckResult {
        FolderSizeCheckResult { stale }
    }

    /// 復元で当たった行は、ローカルなら実パスと引いた記録を持って返る（背景確認の入力）。
    #[test]
    fn cached_hits_carry_the_physical_path_and_the_entry() {
        let (_state, _handles, _cache, hits) = listed_with_cached_sub();

        assert_eq!(hits.len(), 1, "フォルダー行 1 件だけが当たるはず");
        assert_eq!(hits[0].url, listing_key(&dir_item("sub")));
        assert_eq!(hits[0].physical.as_deref(), Some(Path::new(r"C:\sub")));
        assert_eq!(hits[0].entry.modified, Some(500));
    }

    /// 直接 stat の値が記録と秒単位で食い違う行だけが陳腐化。同じ秒・stat 失敗・記録に mtime が
    /// 無い・実パスが無い行は陳腐化と断定しない。
    #[test]
    fn stale_hits_detects_only_changed_mtimes() {
        let (_state, _handles, _cache, hits) = listed_with_cached_sub();
        let base = hits[0].clone();
        let with = |name: &str, physical: Option<&str>, modified: Option<u64>| {
            let mut hit = base.clone();
            hit.url = name.to_string();
            hit.physical = physical.map(PathBuf::from);
            hit.entry.modified = modified;
            hit
        };
        let input = vec![
            with("changed", Some(r"C:\changed"), Some(500)),
            with("same_second", Some(r"C:\same_second"), Some(500)),
            with("vanished", Some(r"C:\vanished"), Some(500)),
            with("no_mtime", Some(r"C:\changed"), None),
            with("no_path", None, Some(500)),
        ];
        let stat = |path: &Path| match path.to_str() {
            Some(r"C:\changed") => Some(secs(600)),
            Some(r"C:\same_second") => Some(secs(500) + std::time::Duration::from_millis(900)),
            _ => None,
        };

        let stale = stale_hits(input, &AtomicBool::new(false), stat);

        let names: Vec<&str> = stale.iter().map(|h| h.url.as_str()).collect();
        assert_eq!(names, vec!["changed"]);
    }

    /// 取り消されたら以降の行は stat しない。
    #[test]
    fn stale_hits_stops_when_cancelled() {
        let (_state, _handles, _cache, hits) = listed_with_cached_sub();
        let cancel = AtomicBool::new(true);
        let stale = stale_hits(hits, &cancel, |_| {
            panic!("取り消し後に stat してはならない")
        });
        assert!(stale.is_empty());
    }

    /// 陳腐化が分かった行は `≈` 表示と比較キーが外れ、キャッシュからも消える。
    #[test]
    fn checked_result_clears_the_stale_row() {
        let (mut state, handles, cache, hits) = listed_with_cached_sub();
        let before = state.ui.pane_manager.panes[0].active_tab().sort_generation;
        let result = checked(&state, hits);

        FolderSizeController::handle_stale_checked(&mut state, result);

        assert!(
            !handles
                .cached_cells
                .lock()
                .unwrap()
                .contains_key(&(0, columns::SIZE)),
            "`≈` 表示が外れるべき"
        );
        assert!(
            handles.measured.lock().unwrap().is_empty(),
            "比較キーも外れるべき"
        );
        assert!(cache.is_empty(), "キャッシュのエントリも消えるべき");
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab().sort_generation,
            before,
            "飛行中の背景ソートを捨てさせるため世代を進めるべき"
        );
    }

    /// 同じ記録を `≈` で出している**別のタブ**の表示も外す（PR#2332 レビュー P2）。親の監視には
    /// この変化が届かないので、確認を出したタブだけ外すと、他のタブには再列挙まで古い値が残る。
    #[test]
    fn checked_result_clears_other_tabs_showing_the_same_entry() {
        let (mut state, first, _cache, hits) = listed_with_cached_sub();
        // 同じ場所を開いた 2 枚目のタブを確定させる（1 枚目は隠れたタブになる）。
        let path = state.ui.pane_manager.panes[0].get_current_path().clone();
        let second_tab = state.ui.pane_manager.panes[0].add_tab(path);
        state.ui.pane_manager.panes[0].set_active_tab_index(second_tab);
        let second = seed_list_with_viewport_observing_measurement(
            &mut state,
            vec![dir_item_modified("sub", 500), file_item("a.txt", 10)],
            10,
        );
        assert!(
            second
                .cached_cells
                .lock()
                .unwrap()
                .contains_key(&(0, columns::SIZE)),
            "前提: 2 枚目も `≈` で復元している"
        );
        let result = checked(&state, hits);

        FolderSizeController::handle_stale_checked(&mut state, result);

        for (label, handles) in [("隠れた 1 枚目", &first), ("アクティブな 2 枚目", &second)]
        {
            assert!(
                !handles
                    .cached_cells
                    .lock()
                    .unwrap()
                    .contains_key(&(0, columns::SIZE)),
                "{label}の `≈` も外れるべき"
            );
            assert!(
                handles.measured.lock().unwrap().is_empty(),
                "{label}の比較キーも外れるべき"
            );
        }
    }

    /// 確認中に測り直されて新しい記録になっていたら、キャッシュもビューも触らない。
    #[test]
    fn checked_result_keeps_a_rerecorded_entry() {
        let (mut state, handles, cache, hits) = listed_with_cached_sub();
        let url = hits[0].url.clone();
        cache.record(&url, totals(99), Some(secs(700)), secs(2_000));
        let result = checked(&state, hits);

        FolderSizeController::handle_stale_checked(&mut state, result);

        assert_eq!(
            cache.lookup(&url, None).map(|e| e.bytes),
            Some(99),
            "測り直した記録を古い確認で消してはならない"
        );
        assert!(
            handles
                .cached_cells
                .lock()
                .unwrap()
                .contains_key(&(0, columns::SIZE)),
            "現役でない記録の確認結果で表示を外さない"
        );
    }

    /// 外して並びが変わったら解決層を seed し直す（#1426 と同じ後始末）。
    #[test]
    fn checked_result_reseeds_when_reordered() {
        use crate::application::roles_updater::RoleKind;
        use crate::presentation::windows::window_state::pane_test_support::in_flight_job;

        let (mut state, handles, _cache, hits) = listed_with_cached_sub();
        *handles.reorder.lock().unwrap() = true;
        let before = in_flight_job(&state, 0, RoleKind::Icon);
        let result = checked(&state, hits);

        FolderSizeController::handle_stale_checked(&mut state, result);

        assert_ne!(
            in_flight_job(&state, 0, RoleKind::Icon),
            before,
            "表示順が変わったのに解決層が再投入されていない"
        );
    }

    /// 記録が既に無い（別のペインの確認・監視が先に消した）行も `≈` を外す。残すと、陳腐と
    /// 分かった値が次の再列挙まで居座る。
    #[test]
    fn checked_result_clears_a_row_whose_entry_is_already_gone() {
        let (mut state, handles, cache, hits) = listed_with_cached_sub();
        assert!(
            cache.invalidate_if_unchanged(&hits[0].url, &hits[0].entry),
            "前提: 別の確認が先に消した"
        );
        let result = checked(&state, hits);

        FolderSizeController::handle_stale_checked(&mut state, result);

        assert!(
            !handles
                .cached_cells
                .lock()
                .unwrap()
                .contains_key(&(0, columns::SIZE)),
            "記録が既に無くても `≈` は外すべき"
        );
    }

    /// 行は名前でなく位置のキーで引く。同じ名前でも別の場所の確認結果では外さない
    /// （`pinned://` / `search://` には別の場所の同名フォルダーが並ぶ）。
    #[test]
    fn checked_result_matches_rows_by_location_not_name() {
        let (mut state, handles, cache, hits) = listed_with_cached_sub();
        let mut elsewhere = hits[0].clone();
        elsewhere.url =
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(r"D:\other\sub"))
                .to_canonical_url();
        elsewhere.physical = Some(PathBuf::from(r"D:\other\sub"));
        let result = checked(&state, vec![elsewhere]);

        FolderSizeController::handle_stale_checked(&mut state, result);

        assert!(
            handles
                .cached_cells
                .lock()
                .unwrap()
                .contains_key(&(0, columns::SIZE)),
            "同名でも別の場所の結果で `C:\\sub` の `≈` を外してはならない"
        );
        assert!(
            cache.lookup(&hits[0].url, None).is_some(),
            "`C:\\sub` の記録も残るべき"
        );
    }

    /// 列挙の確定で背景確認が起き（取り消し印が立て替わる）、次の確定で前の確認が止まる。
    /// 経路はアクティブタブの確定（`apply_items_to_pane`）。
    #[test]
    fn listing_completion_starts_the_check_and_cancels_the_previous_one() {
        let (mut state, _handles, cache, _hits) = listed_with_cached_sub();
        // 投函先が無いと起こさないので、存在しない窓を据える（stat は失敗して投函しない）。
        state.ui.main_window = Some(windows::Win32::Foundation::HWND(std::ptr::dangling_mut()));
        let items = || vec![dir_item_modified("sub", 500), file_item("a.txt", 10)];

        crate::presentation::windows::window_state::DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            items(),
            None,
            true,
        )
        .unwrap();
        let first = state.ui.pane_manager.panes[0]
            .active_tab()
            .folder_size_check_cancel
            .clone()
            .expect("キャッシュに当たった行があれば確認を起こすはず");
        assert!(!first.load(Ordering::Relaxed));
        assert!(!cache.is_empty(), "前提: 記録は残っている");

        crate::presentation::windows::window_state::DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            items(),
            None,
            true,
        )
        .unwrap();
        assert!(
            first.load(Ordering::Relaxed),
            "次の確定で前の確認を止めるはず"
        );
        let second = state.ui.pane_manager.panes[0]
            .active_tab()
            .folder_size_check_cancel
            .clone()
            .expect("新しい確認を起こすはず");
        assert!(!Arc::ptr_eq(&first, &second));
    }

    /// 閉じたタブの確認は止まる。
    #[test]
    fn dropping_the_tab_cancels_its_check() {
        let (mut state, _handles, _cache, _hits) = listed_with_cached_sub();
        let cancel = Arc::new(AtomicBool::new(false));
        let path = state.ui.pane_manager.panes[0].get_current_path().clone();
        let extra = state.ui.pane_manager.panes[0].add_tab(path);
        state.ui.pane_manager.panes[0].tabs[extra].folder_size_check_cancel = Some(cancel.clone());

        drop(state.ui.pane_manager.panes[0].tabs.remove(extra));

        assert!(cancel.load(Ordering::Relaxed));
    }

    // ─── 並べ替えへの反映（#1426） ──────────────────────────────────────────
    //
    // 並べ替えそのものの正しさは `FileItemModel::set_measured_sizes` 側のテストが受け持つ
    // （モックはモデルを持たないので、ここで並びを assert しても実装を壊した状態で緑になる）。
    // ここで固定するのは配線——**何を・どのキーで・どの経路へ渡すか**である。

    /// 完了で、測った行の**比較キー**にもバイト数が載る。表示用の文字列だけでは並べ替えられない。
    #[test]
    fn finishing_puts_the_measured_bytes_on_the_sort_key() {
        let (mut state, handles) = state_with_measurement(
            vec![dir_item("sub"), file_item("a.txt", 10)],
            vec![entry("sub", 12_345)],
        );

        FolderSizeController::handle_update(&mut state, finished(12_345));

        assert_eq!(
            *handles.measured.lock().unwrap(),
            vec![(0, 12_345)],
            "測ったフォルダーの安定 ID へ、書式化した文字列ではなくバイト数が渡るべき"
        );
    }

    /// 反映は進行中の背景ソート（#540 経路B）を無効化する。そのジョブは**計算前のキーの
    /// スナップショット**で並べており、世代を据え置くと計算を反映しない order がモデルへ被さる
    /// （`ViewSettingsController::apply_natural_sort` と同じ扱い）。
    #[test]
    fn finishing_invalidates_in_flight_background_sorts() {
        let (mut state, _handles) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 999)]);
        let job = JobId::from_raw(42);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_sort = Some(job);
        let before = state.ui.pane_manager.panes[0].active_tab().sort_generation;

        FolderSizeController::handle_update(&mut state, finished(999));

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert_ne!(
            tab.sort_generation, before,
            "世代が進んでいない（旧キーの order が被さる）"
        );
        assert_eq!(
            tab.in_flight_sort,
            Some(job),
            "要求そのものは捨てない（世代不一致で同期に掛け直される）"
        );
    }

    /// どの行にも結び付かない結果（走査中に対象が消えた等）では何もしない。無条件に世代を
    /// 進めると、進行中の背景ソートを理由なく同期へ落とすことになる。
    #[test]
    fn a_measurement_that_matches_no_row_changes_nothing() {
        let (mut state, handles) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("gone", 999)]);
        let before = state.ui.pane_manager.panes[0].active_tab().sort_generation;

        FolderSizeController::handle_update(&mut state, finished(999));

        assert!(handles.measured.lock().unwrap().is_empty());
        assert!(handles.cells.lock().unwrap().is_empty());
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().sort_generation,
            before
        );
    }

    /// 反映で行が動いた（＝サイズ列で並べ替え中だった）なら、解決層の並びも取り直す。
    /// 取り直さないと、画面上の行と Icon / サムネイルの解決対象がずれる（#540 の
    /// `apply_sort_sync` と同じ後始末）。
    #[test]
    fn a_reordering_measurement_reseeds_the_role_resolver() {
        use crate::application::roles_updater::RoleKind;
        use crate::presentation::windows::window_state::pane_test_support::in_flight_job;

        let (mut state, handles) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 999)]);
        *handles.reorder.lock().unwrap() = true;
        let before = in_flight_job(&state, 0, RoleKind::Icon);

        FolderSizeController::handle_update(&mut state, finished(999));

        assert_ne!(
            in_flight_job(&state, 0, RoleKind::Icon),
            before,
            "表示順が変わったのに解決層が再投入されていない"
        );
    }

    /// 行が動かないロール（名前列など）では解決層に触らない。触ると、計算するたびに可視行の
    /// アイコンとサムネイルが解決し直しになる。
    #[test]
    fn a_measurement_without_reordering_leaves_the_role_resolver_alone() {
        use crate::application::roles_updater::RoleKind;
        use crate::presentation::windows::window_state::pane_test_support::in_flight_job;

        let (mut state, _handles) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 999)]);
        let before = in_flight_job(&state, 0, RoleKind::Icon);

        FolderSizeController::handle_update(&mut state, finished(999));

        assert_eq!(in_flight_job(&state, 0, RoleKind::Icon), before);
    }

    /// 読めなかった対象には何も書かない。`0` と書くと「空のフォルダー」に見え、
    /// 読めなかったことが表示から消える。
    #[test]
    fn an_unreadable_target_gets_no_cell_text() {
        let failed = FolderSizeEntry {
            target: target("sub", true),
            outcome: Err("アクセスが拒否されました".to_string()),
        };
        let (mut state, handles) = state_with_measurement(vec![dir_item("sub")], vec![failed]);

        FolderSizeController::handle_update(&mut state, finished(0));

        assert!(
            handles.cells.lock().unwrap().is_empty(),
            "読めなかった対象のセルは空のままにすべき"
        );
        assert!(
            handles.measured.lock().unwrap().is_empty(),
            "読めなかった対象は並べ替えの比較キーにも載せない（0 バイトの位置へ並ぶ）"
        );
    }

    /// 投入時と別のタブを見ていたら列へは載せない。載せると**同じペインの別のタブ**の行へ
    /// 数字を書く（タブ切替はナビゲーション側のキャンセル対象外なので現実に起こる）。
    #[test]
    fn a_result_for_another_tab_does_not_touch_the_column() {
        let (mut state, handles) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 999)]);
        // 完了までに別のタブへ切り替わった状況を作る。
        state.ui.folder_size.as_mut().unwrap().view_id = ViewId(u64::MAX);

        FolderSizeController::handle_update(&mut state, finished(999));

        assert!(
            handles.cells.lock().unwrap().is_empty(),
            "別タブの行へ書いてはならない"
        );
        assert!(
            handles.measured.lock().unwrap().is_empty(),
            "別タブの並びを計算結果で変えてはならない"
        );
        assert!(
            !state.ui.folder_size.as_ref().unwrap().running,
            "列へ載せられなくても計算自体は終わっている"
        );
    }

    /// 古い要求の通知は捨てる。捨てないと、押し直した新しい計算の表示を前の数字が上書きする。
    #[test]
    fn an_update_from_a_stale_job_is_ignored() {
        let (mut state, _cells) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 10)]);

        FolderSizeController::handle_update(
            &mut state,
            FolderSizeUpdate {
                job_id: JobId::from_raw(2),
                totals: FolderSizeTotals {
                    bytes: 999,
                    ..Default::default()
                },
                phase: FolderSizePhase::Finished,
            },
        );

        let current = state.ui.folder_size.as_ref().expect("in-flight は残るべき");
        assert_eq!(current.totals.bytes, 0, "古い通知で数字が動いてはならない");
        assert!(current.running, "古い通知で完了扱いにしてはならない");
    }

    /// 中断は表示ごと畳む。途中までの合計を残すと、実際より小さい数字が最終値の顔で残る。
    #[test]
    fn cancellation_clears_the_display() {
        let (mut state, _cells) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 10)]);

        FolderSizeController::handle_update(
            &mut state,
            FolderSizeUpdate {
                job_id: JobId::from_raw(1),
                totals: FolderSizeTotals {
                    bytes: 10,
                    ..Default::default()
                },
                phase: FolderSizePhase::Cancelled,
            },
        );

        assert!(state.ui.folder_size.is_none());
    }

    // ─── ナビゲーションでの破棄（配線。`NavigationController::request_navigation` 側） ────
    //
    // 上のテスト群は `FolderSizeController` 単体の振る舞いで、「移動したら捨てる」がナビゲーションの
    // 唯一の入口に**結線されているか**は別物（#708）。ここが抜けると、移動先で前の場所の合計が
    // 「今いる場所の数字」として残り続ける。#1054 の
    // `navigation_cancels_pending_shortcut_resolution` と同型。

    /// 進行中の計算と、その in-flight `JobId` を持つ state を作る（走査は実際には走らせない）。
    fn state_with_pending_measurement() -> (WindowState, JobId) {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state_with_fs, enable_role_resolve_jobs,
        };

        let fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![
            "C:\\",
            "C:\\elsewhere",
        ]));
        let mut state = create_test_state_with_fs(fs);
        // ナビゲーションは `JobManager` が無いと列挙投入の手前で return するので、破棄の配線まで
        // 到達しない（付けないとテストが「素通りして緑」になる）。
        enable_role_resolve_jobs(&mut state);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = JobId::from_raw(7);
        state.ui.folder_size = Some(FolderSizeState {
            job_id,
            pane_index: 0,
            view_id,
            collected: Arc::new(Mutex::new(Vec::new())),
            totals: FolderSizeTotals {
                bytes: 4_096,
                ..Default::default()
            },
            running: true,
            mask: None,
            on_disk: false,
        });
        (state, job_id)
    }

    fn null_window() -> windows::Win32::Foundation::HWND {
        windows::Win32::Foundation::HWND(std::ptr::null_mut())
    }

    /// 別の場所へ移動したら計算も表示も捨てる。残すと、移動先で前の場所の合計が今いる場所の
    /// 数字に見える。
    #[test]
    fn navigation_discards_the_measurement() {
        let (mut state, _job_id) = state_with_pending_measurement();

        super::super::NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            0,
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );

        assert!(
            state.ui.folder_size.is_none(),
            "移動したら計算結果は捨てるべき"
        );
    }

    /// 同一パスの再列挙（`NavKind::Replace` ＝ `F5`・ファイル操作完了・監視由来の refresh）では
    /// 残す。ここで捨てると、**背景の自動 refresh が走っただけで数字が消える**。
    #[test]
    fn a_same_path_refresh_keeps_the_measurement() {
        let (mut state, job_id) = state_with_pending_measurement();

        let _ = super::super::NavigationController::refresh_pane(&mut state, 0, None);

        let current = state
            .ui
            .folder_size
            .as_ref()
            .expect("同一パスの再列挙で捨ててはいけない");
        assert_eq!(current.job_id, job_id);
        assert_eq!(current.totals.bytes, 4_096);
    }

    /// 捨てるのは**投入元ペインが移動したときだけ**。ペインを見ずに捨てると、別ペインを
    /// 動かしただけで走査中の計算が消える（#1106 / #1087 と同じ扱い）。
    #[test]
    fn other_panes_navigation_keeps_the_measurement() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let (mut state, job_id) = state_with_pending_measurement();
        push_second_pane(&mut state);

        super::super::NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            1,
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );

        assert_eq!(
            state.ui.folder_size.as_ref().map(|f| f.job_id),
            Some(job_id),
            "別ペインの移動で投入元ペインの計算を捨ててはいけない"
        );
    }

    /// 走査中は途中経過を取り込み、完了扱いにはしない（ステータスバーの「計算中」表示の根拠）。
    #[test]
    fn a_running_update_advances_the_total_without_finishing() {
        let (mut state, _cells) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 10)]);

        FolderSizeController::handle_update(
            &mut state,
            FolderSizeUpdate {
                job_id: JobId::from_raw(1),
                totals: FolderSizeTotals {
                    bytes: 4_096,
                    ..Default::default()
                },
                phase: FolderSizePhase::Running,
            },
        );

        let current = state.ui.folder_size.as_ref().unwrap();
        assert_eq!(current.totals.bytes, 4_096);
        assert!(current.running);
    }

    // ---- collect_targets（#2184。#2181 の FilePropertiesController と同型）----

    /// ペインの FS と `services.file_system` を**別物**にした state を作る。戻り値は
    /// `(state, ローカル FS)`。
    ///
    /// `create_test_state_with_fs` は両方に同じモックを据えるため、そのままではローカル固定を
    /// 返す退行（#1123 の形）がテストを素通りしてしまう。
    fn state_with_distinct_local_fs(
        pane_fs: Arc<crate::tests::mocks::MockFileSystem>,
    ) -> (WindowState, Arc<crate::tests::mocks::MockFileSystem>) {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        let mut state = create_test_state_with_fs(pane_fs);
        let local_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        state.services.file_system = local_fs.clone();
        (state, local_fs)
    }

    /// 指定した 1 件だけを載せたリストビューを差し込み、その行にカーソルを置く。
    fn focus_single_item(state: &mut WindowState, item: FileItem) {
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(
            crate::application::item_model::FileItemModel::new(vec![item]),
        ));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
    }

    /// `job_manager: None` のまま in-flight（`job_id = 7`）を据える。`start` が範囲内で
    /// 対象ありなら `cancel_in_flight` がこれを take し、JobManager 不在で再投入されないので
    /// `folder_size` は `None` になる——範囲外の早期 return と「素通り」を区別する観測点。
    fn state_with_in_flight_without_job_manager() -> (WindowState, JobId) {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = JobId::from_raw(7);
        state.ui.folder_size = Some(FolderSizeState {
            job_id,
            pane_index: 0,
            view_id,
            collected: Arc::new(Mutex::new(Vec::new())),
            totals: FolderSizeTotals::default(),
            running: true,
            mask: None,
            on_disk: false,
        });
        assert!(state.services.job_manager.is_none());
        (state, job_id)
    }

    /// 範囲外の `pane_index` は `None`（添字で引いていた頃は index out of bounds で panic）。
    #[test]
    fn collect_targets_is_none_for_an_out_of_range_pane() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        focus_single_item(&mut state, dir_item("sub"));
        assert_eq!(state.ui.pane_manager.panes.len(), 1);

        assert!(FolderSizeController::collect_targets(&state, 1).is_none());
    }

    /// `Some` 側は従来どおり——そのペインの現在 FS と選択項目（フォーカス行フォールバック）。
    #[test]
    fn collect_targets_keeps_the_pane_fs_and_targets() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, local_fs) = state_with_distinct_local_fs(pane_fs.clone());
        focus_single_item(&mut state, dir_item("sub"));

        let (got_fs, targets) =
            FolderSizeController::collect_targets(&state, 0).expect("範囲内のペインは Some");

        assert!(
            std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&pane_fs)),
            "ペインの現在 FS を返すこと"
        );
        assert!(
            !std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&local_fs)),
            "services.file_system（ローカル固定）を返してはならない"
        );
        assert_eq!(
            targets
                .iter()
                .map(|t| (t.name.as_str(), t.is_dir))
                .collect::<Vec<_>>(),
            vec![("sub", true)]
        );
    }

    /// 呼び出し元は `None` を「対象なし」へ畳む——in-flight の計算にも触らない。
    /// 添字で引いていた頃は入口ごと panic していた。
    #[test]
    fn start_with_an_out_of_range_pane_leaves_the_in_flight_measurement_alone() {
        let (mut state, job_id) = state_with_in_flight_without_job_manager();
        focus_single_item(&mut state, dir_item("sub"));

        FolderSizeController::start(&mut state, 1);

        assert_eq!(
            state.ui.folder_size.as_ref().map(|f| f.job_id),
            Some(job_id),
            "範囲外は cancel_in_flight に届かない"
        );
    }

    /// 対照：範囲内で対象ありなら in-flight を take する（JobManager 不在なので再投入はされず
    /// `None` で終わる）。これが通らないと上のテストは「素通り」でも緑になる。
    #[test]
    fn start_within_range_takes_the_in_flight_measurement() {
        let (mut state, _job_id) = state_with_in_flight_without_job_manager();
        focus_single_item(&mut state, dir_item("sub"));

        FolderSizeController::start(&mut state, 0);

        assert!(state.ui.folder_size.is_none());
    }

    /// JobManager を載せて対象ありの状態を作り、`run` で計算を始めたあとの `on_disk` を返す。
    fn on_disk_after_start(run: impl FnOnce(&mut WindowState)) -> bool {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        super::super::pane_test_support::enable_role_resolve_jobs(&mut state);
        focus_single_item(&mut state, dir_item("sub"));

        run(&mut state);

        state
            .ui
            .folder_size
            .as_ref()
            .expect("JobManager があり対象ありなら計算が始まるはず")
            .on_disk
    }

    /// 「ディスク使用量を計算」（#1481）は占有も求める印を state へ残し、通常の計算は残さない。
    /// ステータスバーが占有を添えるかはこの印だけで決まる。
    #[test]
    fn start_on_disk_marks_the_state_and_start_does_not() {
        assert!(on_disk_after_start(
            |s| FolderSizeController::start_on_disk(s, 0)
        ));
        assert!(!on_disk_after_start(|s| FolderSizeController::start(s, 0)));
    }

    /// 占有モードの完了でも、キャッシュへ記録されるのは論理値（`bytes`）。占有値を混ぜると、
    /// 次回の `≈` 表示がサイズ列の値でなくなる。
    #[test]
    fn on_disk_finish_still_records_the_logical_size() {
        let dir_target = target("sub", true);
        let (mut state, cache) = cache_state(
            vec![dir_item("sub")],
            vec![FolderSizeEntry {
                target: dir_target.clone(),
                outcome: Ok(FolderSizeTotals {
                    bytes: 12_345,
                    files: 1,
                    allocated: 4_096,
                    ..Default::default()
                }),
            }],
        );
        state.ui.folder_size.as_mut().unwrap().on_disk = true;

        FolderSizeController::handle_update(&mut state, finished(12_345));

        let key = dir_target.cache_key.as_deref().unwrap();
        assert_eq!(cache.lookup(key, None).map(|e| e.bytes), Some(12_345));
    }

    // ---- scope_mask（#2229）----

    /// 固定の `AppConfig` を返す `ConfigStore`（`omnibar_controller` のテストと同じ流儀）。
    struct FixedConfigStore(crate::domain::config::AppConfig);

    impl crate::domain::config::ConfigStore for FixedConfigStore {
        fn load(&self) -> crate::domain::config::AppConfig {
            self.0.clone()
        }
        fn save(
            &self,
            _config: &crate::domain::config::AppConfig,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// 設定オン＋保持中なら `scope_mask` は `Some`。
    #[test]
    fn scope_mask_is_some_when_enabled_and_held() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = Some("*.txt".to_string());
        state.services.config_repository = Some(Arc::new(FixedConfigStore(
            crate::domain::config::AppConfig {
                filter: Some(crate::domain::config::FilterConfig {
                    clear_on_go_up: None,
                    hide_patterns: None,
                    held_scopes_operations: Some(true),
                }),
                ..Default::default()
            },
        )));

        assert_eq!(
            FolderSizeController::scope_mask(&state),
            Some("*.txt".to_string())
        );
    }

    /// 設定オフなら、保持中でも `scope_mask` は `None`。
    #[test]
    fn scope_mask_is_none_when_disabled() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = Some("*.txt".to_string());
        state.services.config_repository = Some(Arc::new(FixedConfigStore(
            crate::domain::config::AppConfig {
                filter: Some(crate::domain::config::FilterConfig {
                    clear_on_go_up: None,
                    hide_patterns: None,
                    held_scopes_operations: Some(false),
                }),
                ..Default::default()
            },
        )));

        assert_eq!(FolderSizeController::scope_mask(&state), None);
    }
}
