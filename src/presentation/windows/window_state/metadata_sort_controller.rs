//! メタデータ列（#1385）で並べ替えるための全件走査。
//!
//! 可視範囲だけの解決（`RoleKind::Metadata` を `RolesController` が投入する経路）では、画面外の行に
//! 値が無く並べられない（グループ化も、メタデータ条件の即時フィルターも同じ。#2570 / #2572）。ソート指定・グループ化の基準・即時フィルターのいずれかがメタデータを読むときは、表示中フォルダーの
//! 未走査ファイルを `MetadataScanJob`（Concurrent レーン）で背景に全件読み、**完了時に 1 回だけ**
//! [`AppMessage::MetadataScanned`] で受け取って比較キーとセル表示の両方へ配る。途中で小分けに
//! 配らないのは、走査中に一覧が並び替わり続けるのを避けるため。
//!
//! パターンマーク（#2578）がメタデータ条件を読むときも同じ走査を使う。表示中の行に未走査の
//! ファイルがあれば `Tab.pending_metadata_mark` に待ちを置いて走査を起こし、**待ちを置いた後に出た
//! 全件走査の完了で 1 回だけ** [`MetadataSortController::apply_pending_mark`] が当てる（その時点の
//! 未走査は不一致）。待ちは同じフォルダーの再列挙では捨てず、場所が変わったときに捨てる。
//!
//! タグ自動付与ルール（#2578）がメタデータ条件を持つ間も走査の需要になる。バッジ・「タグ」列は
//! 一覧モデルの**走査済みの値**で評価するため（未走査は不一致）。ただし需要がタグのルールだけの
//! ときは、そのルールの場所（`under`）に入るファイルだけを対象にする
//! （`TagState::metadata_rules_apply_to`、判定は `tags_for` と同じ `scope_witness`）——場所外の
//! フォルダーを開いただけでは読まない。ルールの編集（`TagController::persist_and_refresh`）と、タグ機能の
//! 有効の印が決まるテーマ・設定の適用（`LayoutController::ensure_tag_rule_scans`。起動時に復元した
//! タブの列挙はこれより先に完了する）も入口に加わる。完了時は並びが変わらなくても再描画する（バッジは行の描画で値を引くため）。
//!
//! 走査を起こすのは [`MetadataSortController::ensure_metadata_scan`] ただ 1 つで、入口は
//! ソートの要求（`ViewSettingsController::request_sort`）、グループ化の設定
//! （`ViewSettingsController::set_group_role`）、列挙完了（保存済みのソートかグループ基準が
//! メタデータ）、監視差分のバッチ後、そして即時フィルター（#2572）の変更——
//! `OmnibarController` の `on_query_changed`・保持の解除・`deactivate_inner`・`apply_held_filter`
//! の 4 つ、パターンマークの待ち（`OmnibarController` の `mark_or_defer`、#2578）、およびタグルールの編集（`TagController::persist_and_refresh`、#2578）。フィルターはメタデータ条件の間、走査が済むまで未走査の項目を隠し（プレースホルダーは
//! 「メタデータを読み込み中」）、完了時の `set_item_metadata` で一致項目が現れる。ストリーミングの途中バッチからは呼ばない（#533: 列挙の途中のモデルへ
//! 値を当てない）。
//!
//! ソートもグループ化もフィルターもマークの待ちもタグのルールもメタデータでないとき（メタデータ以外へ戻したとき）は、同じ入口が
//! 飛行中の走査を取り消す——どの入口から来ても「並べるにも、グループ化するにも、絞るにもメタデータが
//! 要らないなら走査は要らない」で一貫する。
//!
//! 一覧のモデルが別物に置き換わる経路（`ListViewOperation::set_model`）では必ず
//! [`MetadataSortController::cancel_slot`] で飛行中の走査を捨てる——結果の安定 ID は走査を
//! 投入したモデルのもので、新しいモデルでは別の項目を指す。
//!
//! [`AppMessage::MetadataScanned`]: crate::presentation::windows::main_window::app_message::AppMessage::MetadataScanned

use super::roles_controller::{apply_metadata_cells, build_role_item};
use super::{StatusUiController, WindowState};
use crate::application::item_model::SortRole;
use crate::application::job_manager::{
    JobId, JobManager, MetadataScanCompletion, MetadataScanTarget,
};
use crate::application::mark_pattern::MarkPatternSpec;
use crate::application::roles_updater::ViewId;
use crate::presentation::windows::window_state::RolesController;
use std::collections::{HashMap, HashSet};

pub struct MetadataSortController;

impl MetadataSortController {
    /// `slot`（`Tab.metadata_scan`）の飛行中の走査をキャンセルして空にする。
    ///
    /// ペインを可変借用したまま呼べるよう、`Tab` ではなくそのフィールドと `JobManager` を受ける
    /// （`state.services` と `state.ui` は別フィールドなので同時に借りられる）。
    pub(crate) fn cancel_slot(slot: &mut Option<JobId>, job_manager: Option<&JobManager>) {
        if let Some(job_id) = slot.take()
            && let Some(jm) = job_manager
        {
            jm.request_cancel(job_id);
        }
    }

    /// `(pane_index, tab_index)` のタブの飛行中の走査をキャンセルする。
    pub(crate) fn cancel_for_tab(state: &mut WindowState, pane_index: usize, tab_index: usize) {
        let jm = state.services.job_manager.as_ref();
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| p.tabs.get_mut(tab_index))
        {
            // 待ちのパターンマーク（#2578）は捨てない。同じフォルダーの再列挙（隠れたタブの
            // 差し替えもここを通る）を越えて、完了時の走査で当てる。場所が変われば
            // `ensure_metadata_scan` / `apply_pending_mark` の場所の照合が捨てる。
            Self::cancel_slot(&mut tab.metadata_scan, jm);
        }
    }

    /// `view_id` を持つタブの飛行中の走査をキャンセルする。タブ／ペインを閉じる経路用。
    /// タブが既に取り除かれていれば何もしない（結果は `handle_scanned` が view_id 不明で捨てる）。
    pub(crate) fn cancel_for_view(state: &mut WindowState, view_id: ViewId) {
        let jm = state.services.job_manager.as_ref();
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .flat_map(|p| p.tabs.iter_mut())
            .find(|t| t.view_id == view_id)
        {
            Self::cancel_slot(&mut tab.metadata_scan, jm);
            tab.pending_metadata_mark = None;
        }
    }

    /// `(pane_index, tab_index)` のタブの一覧が**メタデータで並べられるべき**なのに値が揃っていない
    /// とき、未走査のファイルを全件走査へ投入する。
    ///
    /// 投入するのは、ソート指定（主キーか副キー）・グループ化の基準・即時フィルター・待ちの
    /// パターンマーク（#2578）・メタデータ条件のタグルール（#2578。この場合は場所に入る
    /// ファイルだけ）のいずれかがメタデータを読み、未走査の行があり、かつそのタブに飛行中の走査が無いときだけ。どれもメタデータを
    /// 要らなければ飛行中の走査を取り消す。ストリーミング列挙の最中は投入しない。
    ///
    /// **待ちのパターンマーク（#2578）の受け皿もここ 1 か所に置く。** 待ちが残っているのに、走査も
    /// ストリーミング列挙も無い（未走査が 0 件・読める対象が 0 件で走査が出なかった）なら、今ある
    /// 値で当てて消費する。走査が出ないまま待ちを残すと、後でファイルが増えたときに古い操作が
    /// 新しいファイルへ当たる（同じフォルダーの再列挙で空になった場合など。PR#2616 レビュー）。
    /// 入口（列挙完了・監視差分・走査完了・マークの確定）はすべてここを通るので、経路ごとに受け皿を
    /// 置かない。
    pub(crate) fn ensure_metadata_scan(
        state: &mut WindowState,
        pane_index: usize,
        tab_index: usize,
    ) {
        Self::submit_scan_if_needed(state, pane_index, tab_index);
        let idle_with_pending = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_index))
            .is_some_and(|tab| {
                tab.pending_metadata_mark.is_some()
                    && tab.metadata_scan.is_none()
                    && tab.streaming_listing.is_none()
            });
        if idle_with_pending {
            Self::apply_pending_mark(state, pane_index, tab_index);
        }
    }

    /// [`ensure_metadata_scan`](Self::ensure_metadata_scan) の本体（走査の投入と取り消し）。
    fn submit_scan_if_needed(state: &mut WindowState, pane_index: usize, tab_index: usize) {
        // 別の場所で置かれた待ちのマーク（#2578）は、需要に数える前に捨てる。
        Self::drop_stale_pending_mark(state, pane_index, tab_index);
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_index))
        else {
            return;
        };
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };
        // ソートは要求済みのものを見る（背景ソートの飛行中は、モデルの指定がまだ古い）。グループ化と
        // 即時フィルター（#2572）はモデルの値が正しい。モデルのソートを含めて判定すると、飛行中に
        // メタデータ以外へ戻したとき古いソートを根拠に走査が止まらない。
        // どれもメタデータでないなら走査は要らない。飛行中のものは（メタデータ列を
        // 押してすぐ別の列へ戻した場合など）読み続けても完了時に無関係の背景ソートを捨てさせるだけなので止める。
        let grouped_by_metadata = matches!(lv.group_role(), Some(SortRole::Metadata(_)));
        // パターンマークの待ち（#2578）も需要。数えないと、待っている走査を「需要なし」で取り消す。
        let list_need = lv.current_sort().has_metadata_role()
            || grouped_by_metadata
            || lv.filter_reads_metadata()
            || tab.pending_metadata_mark.is_some();
        // タグ自動付与ルールがメタデータ条件を持つ間（#2578）もタグの需要。ただしこちらだけが
        // 需要のときは、ルールの場所に入るファイルだけを対象にする（下の絞り込み）。
        let tag_need = state.ui.tags.has_metadata_rules();
        if !list_need && !tag_need {
            Self::cancel_for_tab(state, pane_index, tab_index);
            return;
        }
        let current = tab.navigator.get_current_path().clone();
        // 需要がタグのルールだけなら、そのルールが効きうる未走査のファイルがこの一覧に無いときは
        // 需要なしと同じ（並べ替えをメタデータから戻したときなど、飛行中の全件走査を取り消す）。
        if !list_need {
            let unscanned: HashSet<usize> = lv.unscanned_metadata_ids().into_iter().collect();
            let tags = &state.ui.tags;
            let mut applies = false;
            lv.for_each_unfiltered_item_with_id(&mut |stable_id, item| {
                applies = applies
                    || (unscanned.contains(&stable_id)
                        && tags.metadata_rules_apply_to(
                            crate::application::navigator::scope_witness(&current, item).as_deref(),
                            item,
                        ));
            });
            if !applies {
                Self::cancel_for_tab(state, pane_index, tab_index);
                return;
            }
        }
        if tab.metadata_scan.is_some() || tab.streaming_listing.is_some() {
            return;
        }
        let unscanned: HashSet<usize> = lv.unscanned_metadata_ids().into_iter().collect();
        if unscanned.is_empty() {
            return;
        }
        let mut targets: Vec<MetadataScanTarget> = Vec::new();
        // フィルターに依らず全項目を見る（並びはフィルターと無関係なモデル全体の順序）。
        let tags = &state.ui.tags;
        lv.for_each_unfiltered_item_with_id(&mut |stable_id, item| {
            if !unscanned.contains(&stable_id) {
                return;
            }
            // 需要がタグのルールだけなら、値を読んでもタグが変わらないファイル（場所の外・名前などの
            // 安い条件で落ちる）は読まない。判定は `tags_for` と同じ証人・同じ条件で行う。
            if !list_need
                && !tags.metadata_rules_apply_to(
                    crate::application::navigator::scope_witness(&current, item).as_deref(),
                    item,
                )
            {
                return;
            }
            // サムネイルの要求サイズはメタデータの解決に関係しない（0 以下＝既定）。
            if let Some(role) = build_role_item(stable_id, item, &current, 0, None) {
                targets.push(MetadataScanTarget {
                    stable_id,
                    item: role,
                    modified: item.last_modified,
                    source_path: item.path.clone(),
                });
            }
        });
        if targets.is_empty() {
            return;
        }
        let view_id = tab.view_id;
        let job_id = jm.request_metadata_scan(
            view_id,
            targets,
            state.services.metadata_resolver.clone(),
            state.services.metadata_scan_notifier.clone(),
        );
        let tab = &mut state.ui.pane_manager.panes[pane_index].tabs[tab_index];
        tab.metadata_scan = Some(job_id);
        // 待ちのマーク（#2578）があれば `list_need` が真なので、これは全件走査。待ちはこの完了で
        // 当てる。ここへ来るのは飛行中の走査が無いときだけなので、前の待ち先は完了したか（完了なら
        // 待ちは当たって消えている）取り消された（再列挙・出し直し）かのどちらか——いずれにせよ
        // 待ち先を今出した走査へ付け替える。古い待ち先のまま残すと、以後のどの完了でも当たらない。
        if let Some(pending) = tab.pending_metadata_mark.as_mut() {
            pending.awaiting = Some(job_id);
        }
    }

    /// 全タブの飛行中の走査を取り消し、[`ensure_metadata_scan`](Self::ensure_metadata_scan) で
    /// 投入し直す。窓ハンドルの確定直後（`notifier.set_hwnd` の後）に 1 度だけ呼ぶ。
    ///
    /// 完了通知は窓ハンドルが確定する前だと黙って捨てられる（`notify_metadata_scanned` は
    /// HWND=0 で何もしない）。起動時は保存済みのメタデータ並べ替え（#1385）の初期列挙と、
    /// メタデータ条件のタグルール（#2578）のテーマ適用がどちらも確定前に走査を出すので、
    /// 小さいフォルダーだと確定前に完了して通知が失われ、`Tab.metadata_scan` が埋まったまま
    /// 以降の投入も止まる（#2578 の実機検証で、起動時に復元したタブのバッジが出ない回として
    /// 観測）。確定後に出し直せば必ず届く。
    pub(crate) fn resubmit_all_scans(state: &mut WindowState) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            for tab_index in 0..state.ui.pane_manager.panes[pane_index].tabs.len() {
                let jm = state.services.job_manager.as_ref();
                let tab = &mut state.ui.pane_manager.panes[pane_index].tabs[tab_index];
                Self::cancel_slot(&mut tab.metadata_scan, jm);
                Self::ensure_metadata_scan(state, pane_index, tab_index);
            }
        }
    }

    /// 待ちのパターンマーク（#2578）が置かれた場所と今の場所が違えば捨てる。
    ///
    /// 待ちはモデルの差し替え（同じフォルダーの再列挙）では捨てないので、移動した後に残った待ちを
    /// 別のフォルダーへ当てないための関門。
    fn drop_stale_pending_mark(state: &mut WindowState, pane_index: usize, tab_index: usize) {
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| p.tabs.get_mut(tab_index))
            && let Some(pending) = &tab.pending_metadata_mark
            && pending.location != tab.navigator.get_current_path().to_canonical_url()
        {
            tab.pending_metadata_mark = None;
        }
    }

    /// 待ちのパターンマーク（`Tab.pending_metadata_mark`、#2578）を取り出して当てる。
    ///
    /// 生入力を解析し直し（読めなければ黙って捨てる——置いた時点で解析済みなので通常は起きない）、
    /// `toggle` なら集合トグル、そうでなければ `spec` の動作で当てる。その時点で未走査の行は不一致。
    pub(crate) fn apply_pending_mark(state: &mut WindowState, pane_index: usize, tab_index: usize) {
        Self::drop_stale_pending_mark(state, pane_index, tab_index);
        let Some(pending) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| p.tabs.get_mut(tab_index))
            .and_then(|t| t.pending_metadata_mark.take())
        else {
            return;
        };
        let Ok(spec) = MarkPatternSpec::parse(&pending.pattern) else {
            return;
        };
        if let Some(lv) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_index))
            .and_then(|t| t.list_view.as_deref())
        {
            if pending.toggle {
                lv.toggle_mark_by_pattern(&spec);
            } else {
                lv.mark_by_pattern(&spec);
            }
        }
        StatusUiController::update_status_bar(state);
    }

    /// 走査の完了（`AppMessage::MetadataScanned`）を受けて、結果を比較キーとセル表示へ配る。
    ///
    /// 捨てるもの: `Tab.metadata_scan` が `job_id` と一致しない結果（移動・タブを閉じた後・
    /// キャンセル済み）、走査中に更新された項目（今のモデルの `last_modified` が投入時と違う）、
    /// 今のモデルに無い ID（即時フィルターで隠れた行は、フィルターに依らず走査対象で結果も載る）。更新された項目は未走査のまま残り、最後の
    /// [`ensure_metadata_scan`](Self::ensure_metadata_scan) が読み直す。
    pub(crate) fn handle_scanned(state: &mut WindowState, completion: MetadataScanCompletion) {
        let MetadataScanCompletion {
            job_id,
            view_id,
            results,
        } = completion;

        let Some((pane_index, tab_index)) = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.view_id == view_id)
                    .map(|ti| (pi, ti))
            })
        else {
            return;
        };
        {
            let tab = &mut state.ui.pane_manager.panes[pane_index].tabs[tab_index];
            if tab.metadata_scan != Some(job_id) {
                return;
            }
            tab.metadata_scan = None;
        }

        let reordered = {
            let tab = &state.ui.pane_manager.panes[pane_index].tabs[tab_index];
            let Some(lv) = tab.list_view.as_ref() else {
                return;
            };
            // 今のモデル上の更新日時とパス。走査を投入した時点と違う項目は、走査中に更新か
            // リネームされている（リネームは安定 ID も更新日時も保つので、パスでしか分からない。
            // 旧パスの読み取りは失敗して `None` になり、それを新しい名前の「値なし」として載せると
            // 比較キーが `Scanned(None)` で固まり、読み直されない）。
            let mut now: HashMap<usize, (Option<std::time::SystemTime>, std::path::PathBuf)> =
                HashMap::new();
            lv.for_each_unfiltered_item_with_id(&mut |stable_id, item| {
                now.insert(stable_id, (item.last_modified, item.path.clone()));
            });
            let accepted: Vec<_> = results
                .into_iter()
                .filter(|r| {
                    now.get(&r.stable_id)
                        .is_some_and(|(m, p)| *m == r.modified && *p == r.source_path)
                })
                .map(|r| (r.stable_id, r.metadata))
                .collect();
            if accepted.is_empty() {
                None
            } else {
                // 表示（6 列のセル）。可視範囲の解決と同じ関数を通す。
                for (stable_id, metadata) in &accepted {
                    apply_metadata_cells(lv.as_ref(), *stable_id, metadata.as_deref());
                }
                // 比較キー。並びが変わったら true。
                let reordered = Some(lv.apply_item_metadata(&accepted));
                // 値を受け取った行があれば、並びが変わらなくても再描画する。メタデータ条件の
                // タグ自動付与ルール（#2578）のバッジは行の描画で値を引くので、並びが動かないと
                // 走査前のまま古い表示が残る。
                lv.invalidate();
                reordered
            }
        };

        if reordered.is_some()
            && state.ui.pane_manager.panes[pane_index].active_tab_index() == tab_index
        {
            // 詳細タブ（#1507）のタグのチップも、走査済みの値で効き始めたルール由来のタグを
            // 出すよう組み直す（一覧のバッジは再描画で出るが、チップは組んだ時点の内容のまま）。
            super::PreviewController::refresh_info(state);
        }
        if let Some(reordered) = reordered {
            // 世代は並び替えが起きたかに関わらず進める。5 万件超で背景ソート（#540 経路B）が飛行中だと、
            // そのジョブは値を載せる前のキーのスナップショットで並べており、据え置くと計算を反映しない
            // order がモデルへ被さる（`FolderSizeController::apply_to_size_column` と同じ扱い）。
            state.ui.pane_manager.panes[pane_index].tabs[tab_index].bump_sort_generation();
            let is_active = state.ui.pane_manager.panes[pane_index].active_tab_index() == tab_index;
            if reordered && is_active {
                // 表示順が変わったので解決層の並びも取り直す（`apply_sort_sync` と同じ後始末）。
                RolesController::seed_roles_updater_for_pane(state, pane_index);
                // 即時フィルターのメタデータ条件では、走査完了で可視件数が変わる（#2572）。
                // 状態バーの件数も取り直す。
                StatusUiController::update_status_bar(state);
            }
        }

        // 待っていたパターンマーク（#2578）は、待っていた全件走査の完了なら値を載せた直後に 1 回
        // だけ当てる。再走査の前に取り出す——ここで残すと、更新された項目の読み直しが終わるまで
        // 待たされ続ける。待ちを置く前から飛んでいた走査の完了では当てない（タグルールの場所で
        // 絞った走査だと、場所外の行が未走査のまま不一致で確定する）。
        let awaited = state.ui.pane_manager.panes[pane_index].tabs[tab_index]
            .pending_metadata_mark
            .as_ref()
            .is_some_and(|p| p.awaiting == Some(job_id));
        if awaited {
            Self::apply_pending_mark(state, pane_index, tab_index);
        }

        // 走査中に増えた未走査分（監視差分・更新された項目）を拾う。待ちが残っていれば、ここで
        // 出る全件走査がその待ち先になり、もう走査が出なければ `ensure` が今ある値で当てる。
        Self::ensure_metadata_scan(state, pane_index, tab_index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::{ItemModel, SortRole, SortSpec};
    use crate::application::job_manager::MetadataScanResult;
    use crate::domain::file_system::{FileItem, FileType};
    use crate::domain::item_metadata::{ItemMetadata, MetadataField};
    use crate::presentation::itemviews::columns;
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::OmnibarController;
    use crate::presentation::windows::window_state::ViewSettingsController;
    use crate::presentation::windows::window_state::pane_test_support::{
        ScanProbe, attach_scan_probe, create_test_state, wait_until_jobs_idle,
    };
    use crate::tests::mocks::MockListView;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};
    use windows::Win32::Foundation::HWND;

    const TITLE: SortRole = SortRole::Metadata(MetadataField::Title);
    const ARTIST: SortRole = SortRole::Metadata(MetadataField::Artist);

    fn file(name: &str, secs: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::File,
            0,
            Some(UNIX_EPOCH + Duration::from_secs(secs)),
            0,
        )
    }

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::Directory,
            0,
            Some(UNIX_EPOCH + Duration::from_secs(1)),
            0,
        )
    }

    /// モックの実モデルと 6 列のセルを、`Box` へ入れた後も覗くための観測ハンドル。
    struct Fixture {
        state: WindowState,
        probe: Arc<ScanProbe>,
        model: std::rc::Rc<std::cell::RefCell<Option<Box<dyn ItemModel>>>>,
        cells: crate::presentation::windows::window_state::pane_test_support::CellTextsHandle,
        /// モックのチェック行（表示 index）。
        checked: Arc<std::sync::Mutex<Vec<i32>>>,
        /// モックの呼び出し記録（`invalidate` など）。
        calls: Arc<std::sync::Mutex<Vec<String>>>,
        /// モックに最後に立てられたプレースホルダー。
        placeholder:
            Arc<std::sync::Mutex<crate::presentation::itemviews::item_list_view::ViewPlaceholder>>,
    }

    impl Fixture {
        /// `items` を列挙完了の経路（`apply_items_to_pane`）で載せた、実 `JobManager` つきの状態。
        fn new(items: Vec<FileItem>, titles: &[(&str, &str)], gated: bool) -> Self {
            let mut state = create_test_state();
            let mock = MockListView::new();
            let model = mock.real_model.clone();
            let cells = mock.cell_texts.clone();
            let checked = mock.checked_indices.clone();
            let calls = mock.calls.clone();
            let placeholder = mock.placeholder.clone();
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
            let probe = ScanProbe::new(titles, gated);
            attach_scan_probe(&mut state, &probe);
            DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
                .expect("apply_items_to_pane should succeed");
            Self {
                state,
                probe,
                model,
                cells,
                checked,
                calls,
                placeholder,
            }
        }

        /// チェックされている行の名前（表示順）。
        fn checked_names(&self) -> Vec<String> {
            let names = self.names();
            let mut idx: Vec<usize> = self
                .checked
                .lock()
                .unwrap()
                .iter()
                .map(|&i| i as usize)
                .collect();
            idx.sort_unstable();
            idx.into_iter().map(|i| names[i].clone()).collect()
        }

        fn tab(&self) -> &crate::presentation::windows::window_state::tab::Tab {
            self.state.ui.pane_manager.panes[0].active_tab()
        }

        fn request(&mut self, spec: SortSpec) {
            ViewSettingsController::request_sort(&mut self.state, 0, spec);
        }

        /// 実モデルの表示順の名前。
        fn names(&self) -> Vec<String> {
            let guard = self.model.borrow();
            let model = guard.as_deref().expect("model");
            (0..model.count())
                .filter_map(|i| model.item_at(i).map(|it| it.name.clone()))
                .collect()
        }

        fn unscanned(&self) -> Vec<usize> {
            self.model
                .borrow()
                .as_deref()
                .and_then(|m| m.as_flat())
                .map(|f| f.unscanned_metadata_ids())
                .unwrap_or_default()
        }

        fn cell(&self, id: usize, column: columns::ColumnId) -> Option<String> {
            self.cells.lock().unwrap().get(&(id, column)).cloned()
        }
    }

    /// メタデータでソートすると走査が 1 本投入され、連続で要求しても 2 本目は出ない。名前ソートでは
    /// 出ない。ディレクトリは対象に入らない（作成時から走査済み）。
    ///
    /// 落ちる条件: 入口（`request_sort`）が呼ばない／飛行中の判定が無い（2 回目の要求で JobId が
    /// 替わり、ファイルが 2 度解決される）／ソート指定を見ない（名前ソートでも投入される）。
    #[test]
    fn request_sort_by_metadata_submits_one_scan() {
        let mut f = Fixture::new(
            vec![
                file("a.txt", 10),
                file("b.txt", 20),
                dir("sub"),
                file("c.txt", 30),
            ],
            &[],
            false,
        );

        f.request(SortSpec::single(SortRole::Name, true));
        assert_eq!(f.tab().metadata_scan, None, "名前ソートでは走査しない");

        f.request(SortSpec::single(TITLE, false));
        let first = f.tab().metadata_scan.expect("メタデータソートで走査が出る");
        f.request(SortSpec::single(ARTIST, false));
        assert_eq!(
            f.tab().metadata_scan,
            Some(first),
            "飛行中に再び要求しても 2 本目は出ない"
        );

        wait_until_jobs_idle(&f.state);
        let mut asked = f.probe.asked();
        asked.sort();
        assert_eq!(
            asked,
            vec!["a.txt", "b.txt", "c.txt"],
            "未走査のファイルだけを 1 度ずつ読む（ディレクトリは読まない）"
        );
        let done = f.probe.take_done();
        assert_eq!(done.len(), 1, "完了通知は 1 回だけ");
        assert_eq!(done[0].job_id, first);
    }

    /// 名前ソートのままメタデータでグループ化すると、走査が 1 本投入される。
    ///
    /// 落ちる条件: `set_group_role` が走査を起こさない（グループ化だけでは値が揃わず、全件が
    /// 「値なし」の 1 グループのまま固まる）。
    #[test]
    fn grouping_by_metadata_submits_scan() {
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], false);
        f.request(SortSpec::single(SortRole::Name, true));
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "前提: 名前ソートでは走査しない"
        );

        ViewSettingsController::set_group_role(&mut f.state, Some(ARTIST));

        assert!(
            f.tab().metadata_scan.is_some(),
            "メタデータでグループ化すると走査が出る"
        );
        wait_until_jobs_idle(&f.state);
    }

    /// 保持フィルターを `held` にして入口（`apply_held_filter`）を通す。
    fn hold(f: &mut Fixture, held: &str) {
        f.state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .held_filter = Some(held.to_string());
        OmnibarController::apply_held_filter(&mut f.state, 0);
    }

    /// 名前ソートのままメタデータ条件のフィルターを掛けると、走査が 1 本投入される。
    ///
    /// 落ちる条件: フィルターの入口が `ensure_metadata_scan` を呼ばない／起動条件がフィルターを
    /// 見ない（未走査の項目が隠れたまま固まる）。
    #[test]
    fn metadata_filter_submits_scan() {
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], false);
        f.request(SortSpec::single(SortRole::Name, true));
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "前提: 名前ソートでは走査しない"
        );

        hold(&mut f, "title:a");

        assert!(
            f.tab().metadata_scan.is_some(),
            "メタデータ条件のフィルターで走査が出る"
        );
        wait_until_jobs_idle(&f.state);
    }

    /// 保持を解除すると（ソート・グループも非メタデータなら）飛行中の走査を取り消す。
    ///
    /// 落ちる条件: 解除の入口が `ensure_metadata_scan` を呼ばない／取り消し条件がフィルターを
    /// 読み違える（不要な走査が最後まで読み、完了通知が出る）。
    #[test]
    fn clearing_metadata_filter_cancels_scan() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[],
            true,
        );
        hold(&mut f, "title:a");
        assert!(f.tab().metadata_scan.is_some(), "前提: 走査が飛行中");
        f.probe.wait_until_asked(1);

        assert!(OmnibarController::release_held_filter(
            &mut f.state,
            HWND::default()
        ));

        assert_eq!(f.tab().metadata_scan, None, "解除で走査を取り消す");
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        assert!(
            f.probe.take_done().is_empty(),
            "取り消された走査は通知しない"
        );
    }

    /// メタデータ条件のフィルターで可視 0 件のまま走査ジョブが panic すると（#2646）、一覧の
    /// 「メタデータを読み込み中」を失敗表示へ切り替える。走査は再投入しない。
    ///
    /// 落ちる条件: panic の完了で `metadata_scan` を外すだけにする——「読み込み中」はキーに
    /// `Unscanned` が残るかで決まるので、完了しない待ち表示が残る（PR#2654 レビュー P2）。
    #[test]
    fn metadata_scan_panic_turns_filter_wait_into_error() {
        use crate::presentation::itemviews::item_list_view::ViewPlaceholder;
        use crate::presentation::windows::file_operation_notifier::CompletePayload;
        use crate::presentation::windows::window_state::FileOperationController;
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[],
            true,
        );
        hold(&mut f, "title:a");
        let job = f.tab().metadata_scan.expect("前提: 走査が飛行中");
        assert!(
            f.model
                .borrow()
                .as_deref()
                .is_some_and(|m| m.filter_awaits_metadata()),
            "前提: フィルターが未走査の項目を待っている"
        );

        FileOperationController::handle_file_op_complete(
            &mut f.state,
            HWND::default(),
            CompletePayload {
                subjects: None,
                job_id: job,
                op_type: crate::application::job_manager::file_op::METADATA_SCAN,
                result: Err(crate::domain::error::AppError::InternalError(
                    crate::domain::error::ErrorDetail::key_with(
                        crate::application::job_manager::JOB_PANICKED_KEY,
                        vec![("message", "boom".to_string())],
                    ),
                )),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        assert_eq!(f.tab().metadata_scan, None, "待ちを外し、再投入しない");
        assert!(
            matches!(
                &*f.placeholder.lock().unwrap(),
                ViewPlaceholder::Error { key, .. }
                    if *key == crate::domain::error::AppError::InternalError(
                        crate::domain::error::ErrorDetail::Raw(String::new())
                    )
                    .message_key()
            ),
            "読み込み中を失敗表示へ切り替える"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// `title:` フィルター中に走査が完了すると、一致する項目だけが可視になる（走査前は全件隠れる）。
    ///
    /// 落ちる条件: 完了時にフィルターを評価し直さない（未走査のまま全件隠れ続ける）／値の有無を
    /// 見ずに全件通す。
    #[test]
    fn scan_completion_reveals_metadata_filter_matches() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Alpha"), ("b.txt", "Beta"), ("c.txt", "Alps")],
            false,
        );
        hold(&mut f, "title:alp");
        assert!(f.names().is_empty(), "走査前は未走査の項目が全部隠れる");

        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("完了通知");
        let _ =
            crate::presentation::windows::window_state::status_ui_controller::take_last_part0_write(
            );
        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(
            f.names(),
            vec!["a.txt", "c.txt"],
            "一致する項目だけが現れる"
        );
        // 可視件数が変わったので状態バーの Part 0 を書き直している（修正を外すと None）。
        assert!(
            crate::presentation::windows::window_state::status_ui_controller::take_last_part0_write()
                .is_some(),
            "走査完了で可視件数が変わったら状態バーを更新する"
        );
    }

    /// グループ化がメタデータの間は、ソートをメタデータ以外へ戻しても走査を取り消さない。
    ///
    /// 落ちる条件: 取り消しの判定がソートだけを見る（グループ化の走査がソート操作で消える）。
    #[test]
    fn sorting_away_keeps_scan_while_grouped_by_metadata() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20)],
            &[("a.txt", "Z")],
            true,
        );
        ViewSettingsController::set_group_role(&mut f.state, Some(ARTIST));
        let first = f.tab().metadata_scan.expect("グループ化で走査が出る");
        f.probe.wait_until_asked(1);

        f.request(SortSpec::single(TITLE, false));
        f.request(SortSpec::single(SortRole::Name, true));

        assert_eq!(
            f.tab().metadata_scan,
            Some(first),
            "グループ化がメタデータなら、ソートを戻しても走査は続く"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// メタデータのグループ化を解除すると（ソートも非メタデータなら）飛行中の走査を取り消す。
    ///
    /// 落ちる条件: `set_group_role` が `ensure_metadata_scan` を呼ばない／解除で取り消さない
    /// （不要な走査が最後まで読み、完了通知が出る）。
    #[test]
    fn clearing_metadata_group_cancels_scan() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[],
            true,
        );
        ViewSettingsController::set_group_role(&mut f.state, Some(ARTIST));
        assert!(f.tab().metadata_scan.is_some(), "前提: 走査が飛行中");
        f.probe.wait_until_asked(1);

        ViewSettingsController::set_group_role(&mut f.state, None);

        assert_eq!(f.tab().metadata_scan, None, "解除で走査を取り消す");
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        assert!(
            f.probe.take_done().is_empty(),
            "取り消された走査は通知しない"
        );
    }

    /// 走査の完了で、メタデータのグループが値どおりに組み直される（走査中は「値なし」の 1 グループ）。
    ///
    /// 落ちる条件: 完了時にグループを組み直さない（ソートが名前のままだと並びが変わらず、
    /// グループだけが「値なし」に集まったまま残る）。
    #[test]
    fn scan_completion_rebuilds_metadata_groups() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Zed"), ("b.txt", "Apple"), ("c.txt", "Axe")],
            false,
        );
        ViewSettingsController::set_group_role(&mut f.state, Some(TITLE));
        let totals_and_labels = |f: &Fixture| {
            let guard = f.model.borrow();
            guard
                .as_deref()
                .expect("model")
                .group_spans()
                .iter()
                .map(|s| (s.total, s.label.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            totals_and_labels(&f).len(),
            1,
            "走査前は値なしの 1 グループ"
        );

        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("完了通知");
        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(
            f.names(),
            vec!["b.txt", "c.txt", "a.txt"],
            "グループ順（A → Z）に並び、グループ内は名前順"
        );
        assert_eq!(
            totals_and_labels(&f),
            vec![(2, "A".to_string()), (1, "Z".to_string())],
            "頭文字 A（Apple・Axe）と Z（Zed）のグループになる"
        );
    }

    /// 走査結果で並びが値順になり、6 列のセルが埋まり、世代が進む。
    ///
    /// 落ちる条件: 比較キーへ載せない（並びが変わらない）／セルへ配らない／世代を進めない（飛行中の
    /// 背景ソートの結果が値の載る前の order のまま被さる）。
    #[test]
    fn scan_results_reorder_and_fill_cells() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Z"), ("b.txt", "A"), ("c.txt", "M")],
            false,
        );
        f.request(SortSpec::single(TITLE, false));
        assert_eq!(
            f.names(),
            vec!["a.txt", "b.txt", "c.txt"],
            "値が無い間は全員が同順位で名前順"
        );
        wait_until_jobs_idle(&f.state);
        let generation = f.tab().sort_generation;
        let completion = f.probe.take_done().pop().expect("完了通知");

        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(f.names(), vec!["b.txt", "c.txt", "a.txt"], "タイトルの昇順");
        assert!(f.unscanned().is_empty(), "全員が走査済みになる");
        assert_eq!(f.tab().metadata_scan, None);
        assert!(f.tab().sort_generation != generation, "世代が進む");
        let title_of = |name: &str| {
            let id = ["a.txt", "b.txt", "c.txt"]
                .iter()
                .position(|n| *n == name)
                .unwrap();
            f.cell(id, columns::TITLE)
        };
        assert_eq!(title_of("a.txt").as_deref(), Some("Z"));
        assert_eq!(title_of("b.txt").as_deref(), Some("A"));
        assert_eq!(title_of("c.txt").as_deref(), Some("M"));
        // 値の無い列は空文字（エントリは作らない扱い）。
        assert!(f.cell(0, columns::ARTIST).is_none_or(|t| t.is_empty()));
    }

    /// 走査中にモデルが差し替わったら、走査は取り消され、遅れて届いた結果も新しいモデルに載らない。
    ///
    /// 落ちる条件: `set_model` の経路で走査を捨てない（`metadata_scan` が残る／ジョブが走り続ける）、
    /// または結果の JobId を照合しない（安定 ID が新モデルでは別の項目を指す）。
    #[test]
    fn scan_result_for_replaced_model_is_dropped() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Z"), ("b.txt", "A"), ("c.txt", "M")],
            true,
        );
        f.request(SortSpec::single(TITLE, false));
        let old = f.tab().metadata_scan.expect("走査が飛行中");
        f.probe.wait_until_asked(1);

        // 再列挙（F5・ファイル操作の完了・監視の溢れ）相当: 同じ名前の別のモデルに差し替わる。
        DirectoryListingController::apply_items_to_pane(
            &mut f.state,
            0,
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "差し替えで飛行中の走査を捨てる"
        );

        // 取り消された走査は、待たされていた最初の項目の後で止まり、通知を出さない。
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        assert!(
            f.probe.take_done().is_empty(),
            "取り消された走査は通知しない"
        );
        assert_eq!(f.probe.asked(), vec!["a.txt"], "取り消し後の項目は読まない");

        // 取り消しをすり抜けた通知が遅れて届いても、新しいモデルへは載せない。
        let generation = f.tab().sort_generation;
        let view_id = f.tab().view_id;
        MetadataSortController::handle_scanned(
            &mut f.state,
            MetadataScanCompletion {
                job_id: old,
                view_id,
                results: vec![MetadataScanResult {
                    stable_id: 0,
                    modified: Some(UNIX_EPOCH + Duration::from_secs(10)),
                    source_path: std::path::PathBuf::from(r"C:\late.txt"),
                    metadata: Some(Arc::new(ItemMetadata {
                        title: Some("late".into()),
                        ..Default::default()
                    })),
                }],
            },
        );
        assert_eq!(f.unscanned().len(), 3, "新しいモデルは未走査のまま");
        assert!(f.cell(0, columns::TITLE).is_none());
        assert_eq!(f.tab().sort_generation, generation, "何も適用していない");
    }

    /// 走査中に更新された項目（今のモデルの更新日時が投入時と違う）には古い値を載せず、未走査の
    /// まま残して再走査が投入される。
    ///
    /// 落ちる条件: 更新日時を照合しない（古い値が載り、再走査も起きない）／再走査を起こさない。
    #[test]
    fn scan_result_for_item_modified_during_scan_is_dropped() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20)],
            &[("a.txt", "Z"), ("b.txt", "A")],
            false,
        );
        f.request(SortSpec::single(TITLE, false));
        let first = f.tab().metadata_scan.expect("走査が出る");
        wait_until_jobs_idle(&f.state);
        let mut completion = f.probe.take_done().pop().expect("完了通知");
        // a.txt は走査の後で更新された、という状況: 結果が持つ投入時の更新日時が今と違う。
        for r in &mut completion.results {
            if r.stable_id == 0 {
                r.modified = Some(UNIX_EPOCH + Duration::from_secs(999));
            }
        }

        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(
            f.unscanned(),
            vec![0],
            "更新された a.txt だけが未走査のまま"
        );
        assert!(f.cell(0, columns::TITLE).is_none(), "古い値を載せない");
        assert_eq!(f.cell(1, columns::TITLE).as_deref(), Some("A"));
        let second = f.tab().metadata_scan.expect("読み直しの走査が投入される");
        assert!(second != first, "新しい走査");
        wait_until_jobs_idle(&f.state);
        assert_eq!(
            f.probe.asked(),
            vec!["a.txt", "b.txt", "a.txt"],
            "2 回目は a.txt だけを読む"
        );
    }

    /// 走査中にリネームされた項目には、旧パスで読んだ結果を載せない（PR#2569 の P2）。リネームは
    /// 安定 ID も更新日時も保つので、パスで見分ける。捨てた項目は未走査のまま、新しいパスで読み直す。
    ///
    /// 落ちる条件: 照合を更新日時だけで行う——旧パスの結果（読み取り失敗の `None`）が新しい名前の
    /// 「値なし」として載り、`Scanned(None)` で固まって読み直されない。
    #[test]
    fn scan_result_for_item_renamed_during_scan_is_dropped() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20)],
            &[("a.txt", "Z"), ("b.txt", "A")],
            false,
        );
        f.request(SortSpec::single(TITLE, false));
        let first = f.tab().metadata_scan.expect("走査が出る");
        wait_until_jobs_idle(&f.state);
        let mut completion = f.probe.take_done().pop().expect("完了通知");
        // a.txt は走査の後でリネームされた、という状況: 結果が持つ投入時のパスが今と違う
        // （更新日時は同じ）。
        for r in &mut completion.results {
            if r.stable_id == 0 {
                r.source_path = std::path::PathBuf::from(r"C:\old-name.txt");
            }
        }

        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(
            f.unscanned(),
            vec![0],
            "リネームされた a.txt だけが未走査のまま"
        );
        assert!(
            f.cell(0, columns::TITLE).is_none(),
            "旧パスの結果を載せない"
        );
        assert_eq!(f.cell(1, columns::TITLE).as_deref(), Some("A"));
        let second = f.tab().metadata_scan.expect("読み直しの走査が投入される");
        assert!(second != first, "新しい走査");
        wait_until_jobs_idle(&f.state);
        assert_eq!(
            f.probe.asked(),
            vec!["a.txt", "b.txt", "a.txt"],
            "2 回目は a.txt だけを読む"
        );
    }

    /// 即時フィルターで隠れていたファイルも走査され、値が載り、フィルター解除後に値順の位置にいる。
    ///
    /// 落ちる条件: 走査対象や結果の照合を可視行（`for_each_item`）で組む——隠れた行は「値なし」の
    /// まま末尾に残り、解除しても値順にならない。
    #[test]
    fn hidden_by_filter_files_are_scanned_too() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.jpg", 20), file("c.txt", 30)],
            &[("a.txt", "Z"), ("b.jpg", "A"), ("c.txt", "M")],
            false,
        );
        // *.jpg だけを見せる（a.txt と c.txt が隠れる）。
        f.state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .set_filter(Some("*.jpg"));
        f.request(SortSpec::single(TITLE, false));
        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("完了通知");
        let mut asked = f.probe.asked();
        asked.sort();
        assert_eq!(asked, vec!["a.txt", "b.jpg", "c.txt"], "隠れた行も読む");

        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert!(f.unscanned().is_empty(), "隠れた行にも値が載る");
        f.state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .set_filter(None);
        assert_eq!(
            f.names(),
            vec!["b.jpg", "c.txt", "a.txt"],
            "解除後はタイトルの昇順"
        );
        assert_eq!(f.tab().metadata_scan, None, "読み直しも起きない");
    }

    /// タブを閉じると、そのタブの走査が取り消される（通知は出ない）。
    ///
    /// 落ちる条件: 閉じる経路が走査を止めない——JobId を持つタブが消えた後は誰も取り消せず、走査が
    /// 最後まで走って（読み捨てるだけの）I/O を続ける。
    #[test]
    fn closing_tab_cancels_metadata_scan() {
        use windows::Win32::Foundation::{HWND, LPARAM};

        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Z")],
            true,
        );
        // 走査するタブは 2 枚目（アクティブ）。1 枚目は残る。
        f.state.ui.pane_manager.panes[0].add_tab(
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(r"D:\one")),
        );
        f.state.ui.pane_manager.panes[0].switch_tab(1);
        let mock = MockListView::new();
        let model = mock.real_model.clone();
        f.state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        DirectoryListingController::apply_items_to_pane(
            &mut f.state,
            0,
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");
        f.model = model;
        f.request(SortSpec::single(TITLE, false));
        assert!(f.tab().metadata_scan.is_some(), "前提: 走査が飛行中");
        f.probe.wait_until_asked(1);

        crate::presentation::windows::window_state::PaneLifecycleController::close_tab(
            &mut f.state,
            HWND(std::ptr::null_mut()),
            0,
            LPARAM(1),
        );
        assert_eq!(f.state.ui.pane_manager.panes[0].tabs.len(), 1);

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        assert!(
            f.probe.take_done().is_empty(),
            "閉じたタブの走査は通知しない"
        );
        assert_eq!(f.probe.asked(), vec!["a.txt"], "閉じた後の項目は読まない");
    }

    /// メタデータ以外のソートへ戻すと、飛行中の走査が取り消される（通知は出ない）。
    ///
    /// 落ちる条件: 非メタデータのソートで `ensure_metadata_scan` が何もせず戻る——走査が最後まで
    /// 読み続け、`metadata_scan` が残り、完了通知が届いて無関係の背景ソートを捨てさせる。
    #[test]
    fn switching_away_from_metadata_sort_cancels_the_scan() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Z")],
            true,
        );
        f.request(SortSpec::single(TITLE, false));
        assert!(f.tab().metadata_scan.is_some(), "前提: 走査が飛行中");
        f.probe.wait_until_asked(1);

        f.request(SortSpec::single(SortRole::Name, false));
        assert_eq!(f.tab().metadata_scan, None, "名前へ戻すと走査を捨てる");

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        assert!(
            f.probe.take_done().is_empty(),
            "取り消された走査は通知しない"
        );
        assert_eq!(f.probe.asked(), vec!["a.txt"], "取り消し後の項目は読まない");
    }

    /// 名前が `alp` を含むタイトルの 3 件（a.txt / c.txt が一致、b.txt は不一致）。
    fn marking_fixture(gated: bool) -> Fixture {
        Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Alpha"), ("b.txt", "Beta"), ("c.txt", "Alps")],
            gated,
        )
    }

    /// 未走査の一覧でメタデータ条件のマークを要求すると、すぐには付かず走査が起き、最初の完了で
    /// 一致行だけにマークが付いて待ちが消える。
    ///
    /// 落ちる条件: 待ちを置かずその場で当てる（未走査で全行不一致のまま終わる）／走査を起こさない
    /// （需要判定に待ちを数えない）／完了で当てない／一致しない行まで付ける。
    #[test]
    fn pending_mark_starts_scan_and_applies_on_completion() {
        let mut f = marking_fixture(false);

        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");

        let scan = f.tab().metadata_scan.expect("待ちのために走査が出る");
        let pending = f
            .tab()
            .pending_metadata_mark
            .clone()
            .expect("待ちが置かれる");
        assert_eq!(pending.pattern, "title:alp");
        assert!(!pending.toggle);
        assert_eq!(pending.awaiting, Some(scan), "出した全件走査を待ち先にする");
        assert!(f.checked_names().is_empty(), "走査が済むまで付けない");

        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("完了通知");
        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(f.checked_names(), vec!["a.txt", "c.txt"]);
        assert_eq!(f.tab().pending_metadata_mark, None, "1 回当てたら消える");
    }

    /// 全行が走査済みなら待たずにその場で付き、待ちも走査も残らない。
    ///
    /// 落ちる条件: 走査済みでも待ちを置く（完了通知が来ないので永遠に付かない）。
    #[test]
    fn pending_mark_applies_immediately_when_already_scanned() {
        let mut f = marking_fixture(false);
        f.request(SortSpec::single(TITLE, false));
        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("完了通知");
        MetadataSortController::handle_scanned(&mut f.state, completion);
        assert!(f.unscanned().is_empty(), "前提: 全員が走査済み");

        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");

        assert_eq!(f.checked_names(), vec!["a.txt", "c.txt"], "即座に付く");
        assert_eq!(f.tab().pending_metadata_mark, None);
        assert_eq!(f.tab().metadata_scan, None);
    }

    /// 同じフォルダーの再列挙（列挙完了・F5）でモデルが差し替わっても待ちは残り、旧モデル向けの
    /// 走査の完了では何もマークせず、差し替え後の走査の完了で当たる（ストリーミング列挙の途中で
    /// 確定したマークが、列挙完了の差し替えで黙って消えない）。
    ///
    /// 落ちる条件: モデル差し替えの経路が待ちを捨てる（トーストで「マークします」と言ったまま
    /// 付かない）／旧モデルの走査の完了で当てる（別モデルの同じ位置の行へマークが付く）。
    #[test]
    fn pending_mark_survives_relisting_same_folder() {
        let mut f = marking_fixture(true);
        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");
        let old = f.tab().metadata_scan.expect("走査が飛行中");
        assert!(f.tab().pending_metadata_mark.is_some());
        f.probe.wait_until_asked(1);

        DirectoryListingController::apply_items_to_pane(
            &mut f.state,
            0,
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");
        assert!(
            f.tab().pending_metadata_mark.is_some(),
            "同じフォルダーの差し替えでは待ちを捨てない"
        );
        // 待ち先は差し替え後に出た走査へ付け替わる（取り消した旧走査のままだと、以後のどの完了でも
        // 当たらず、更新され続けるファイルがあると待ちが解けない）。
        assert_eq!(
            f.tab()
                .pending_metadata_mark
                .as_ref()
                .and_then(|p| p.awaiting),
            f.tab().metadata_scan,
            "待ち先は差し替え後の走査"
        );
        assert_ne!(f.tab().metadata_scan, Some(old));

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        let view_id = f.tab().view_id;
        MetadataSortController::handle_scanned(
            &mut f.state,
            MetadataScanCompletion {
                job_id: old,
                view_id,
                results: vec![MetadataScanResult {
                    stable_id: 0,
                    modified: Some(UNIX_EPOCH + Duration::from_secs(10)),
                    source_path: PathBuf::from(r"C:\a.txt"),
                    metadata: Some(Arc::new(ItemMetadata {
                        title: Some("Alpha".into()),
                        ..Default::default()
                    })),
                }],
            },
        );
        assert!(f.checked_names().is_empty(), "古い完了で何もマークされない");

        // 差し替え後のモデルへ出た走査の完了で当たる。
        let current = f.tab().metadata_scan.expect("差し替え後の走査が出ている");
        assert_ne!(current, old);
        let completion = f
            .probe
            .take_done()
            .into_iter()
            .find(|c| c.job_id == current)
            .expect("差し替え後の走査の完了通知");
        MetadataSortController::handle_scanned(&mut f.state, completion);
        assert_eq!(f.checked_names(), vec!["a.txt", "c.txt"]);
        assert_eq!(f.tab().pending_metadata_mark, None);
    }

    /// 待ちがある間に、その場で当たるパターンマーク（メタデータ条件でないもの）を確定すると、
    /// 待ちは捨てる（後から確定した操作が優先する）。
    ///
    /// 落ちる条件: 即時に当てる経路が待ちを残す（`-U *` で全解除した後、走査の完了で前の
    /// 条件のマークが黙って付く）。
    #[test]
    fn immediate_mark_discards_pending_mark() {
        let mut f = marking_fixture(true);
        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");
        let scan = f.tab().metadata_scan.expect("走査が飛行中");
        assert!(f.tab().pending_metadata_mark.is_some());

        OmnibarController::apply_mark_pattern(&mut f.state, "-U *");
        assert_eq!(
            f.tab().pending_metadata_mark,
            None,
            "即時のマークで待ちを捨てる"
        );

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        if let Some(completion) = f.probe.take_done().into_iter().find(|c| c.job_id == scan) {
            MetadataSortController::handle_scanned(&mut f.state, completion);
        }
        assert!(
            f.checked_names().is_empty(),
            "走査の完了で前の条件が当たらない"
        );
    }

    /// 需要がタグのルールだけで、そのルールがこの一覧のどのファイルにも効かない（場所の外）なら、
    /// メタデータの並べ替えから戻したときに飛行中の全件走査を取り消す。
    ///
    /// 落ちる条件: タグの需要を「ルールがある」だけで立てる（効かないフォルダーでも走査が最後まで
    /// 読み続け、完了で無関係の背景ソートを捨てさせる）。
    #[test]
    fn tag_need_without_applicable_rules_still_cancels_scan() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Z")],
            true,
        );
        set_metadata_rule(&mut f, r"D:\elsewhere");
        f.request(SortSpec::single(TITLE, false));
        assert!(f.tab().metadata_scan.is_some(), "前提: 走査が飛行中");
        f.probe.wait_until_asked(1);

        f.request(SortSpec::single(SortRole::Name, false));
        assert_eq!(f.tab().metadata_scan, None, "名前へ戻すと走査を捨てる");

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// 待ちのまま同じフォルダーが空に再列挙される（全ファイル削除後の F5 など）と、走査が出ない
    /// ので待ちはその場で消費され、後から条件に合うファイルが増えても古い操作が当たらない
    /// （PR#2616 レビュー P2）。
    ///
    /// 落ちる条件: 再列挙の完了で走査が出ないとき待ちを残す（未走査 0 件の `ensure` が何もせず戻る）。
    #[test]
    fn pending_mark_is_consumed_when_relisting_leaves_nothing_to_scan() {
        let mut f = marking_fixture(true);
        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");
        assert!(f.tab().pending_metadata_mark.is_some());
        f.probe.wait_until_asked(1);

        DirectoryListingController::apply_items_to_pane(&mut f.state, 0, Vec::new(), None, true)
            .expect("apply_items_to_pane should succeed");
        assert_eq!(
            f.tab().pending_metadata_mark,
            None,
            "走査が出ないので待ちを消費する"
        );

        // 後から条件に合うファイルが現れ、別の理由（並べ替え）で走査されても、古い待ちは当たらない。
        DirectoryListingController::apply_items_to_pane(
            &mut f.state,
            0,
            vec![file("a.txt", 10)],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        for completion in f.probe.take_done() {
            MetadataSortController::handle_scanned(&mut f.state, completion);
        }
        assert!(
            f.checked_names().is_empty(),
            "古い待ちで新しいファイルがマークされない"
        );
    }

    /// 待ちを置いた場所と今の場所が違えば（移動した後）、待ちは当てずに捨てる。
    ///
    /// 落ちる条件: 適用の経路に場所の照合が無い（移動先のフォルダーの同じ名前・位置の行へ
    /// マークが付く）。
    #[test]
    fn pending_mark_dropped_when_location_changes() {
        let mut f = marking_fixture(true);
        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");
        f.state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_metadata_mark
            .as_mut()
            .expect("待ちが置かれる")
            .location = "file:///D:/elsewhere".to_string();

        MetadataSortController::apply_pending_mark(&mut f.state, 0, 0);

        assert!(f.checked_names().is_empty(), "別の場所の待ちは当てない");
        assert_eq!(f.tab().pending_metadata_mark, None, "捨てる");
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// 待ちを置く前から飛んでいた走査（タグルールの場所で絞った走査でありうる）の完了では当てず、
    /// 残った未走査を全件走査し直して、その完了で当てる。
    ///
    /// 落ちる条件: どの完了でも待ちを当てる（場所外の行が未走査のまま不一致で確定し、待ちが
    /// 消費されて全件走査も起きない）。
    #[test]
    fn pending_mark_waits_past_a_scan_started_before_it() {
        let mut f = marking_fixture(true);
        f.request(SortSpec::single(TITLE, false));
        let first = f.tab().metadata_scan.expect("並べ替えの走査が飛行中");

        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");
        assert_eq!(
            f.tab().pending_metadata_mark.as_ref().map(|p| p.awaiting),
            Some(None),
            "置く前から飛んでいた走査は待ち先にしない"
        );

        // 先の走査が場所で絞られていて、この一覧の行を 1 件も読まずに完了した、という完了を渡す。
        let view_id = f.tab().view_id;
        MetadataSortController::handle_scanned(
            &mut f.state,
            MetadataScanCompletion {
                job_id: first,
                view_id,
                results: Vec::new(),
            },
        );
        assert!(f.checked_names().is_empty(), "待ち先でない完了では当てない");
        let second = f.tab().metadata_scan.expect("残りを全件走査し直す");
        assert_eq!(
            f.tab()
                .pending_metadata_mark
                .as_ref()
                .and_then(|p| p.awaiting),
            Some(second),
            "出し直した全件走査を待ち先にする"
        );

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        let completion = f
            .probe
            .take_done()
            .into_iter()
            .find(|c| c.job_id == second)
            .expect("出し直した走査の完了通知");
        MetadataSortController::handle_scanned(&mut f.state, completion);
        assert_eq!(f.checked_names(), vec!["a.txt", "c.txt"]);
        assert_eq!(f.tab().pending_metadata_mark, None);
    }

    /// トグルの待ちは、完了時に集合トグルとして当たる（一致行が全部マーク済みなら解除）。
    ///
    /// 落ちる条件: 待ちが `toggle` を落として付与で当てる（一致行が付いたまま残る）。
    #[test]
    fn pending_toggle_respects_toggle_semantics() {
        let mut f = marking_fixture(false);
        *f.checked.lock().unwrap() = vec![0, 2];
        f.state.ui.ui_components.omnibar_mark_pattern = Some("title:alp".to_string());

        OmnibarController::toggle_mark_with_last_pattern(&mut f.state);

        assert_eq!(
            f.tab().pending_metadata_mark.as_ref().map(|p| p.toggle),
            Some(true)
        );
        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("完了通知");
        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert!(
            f.checked_names().is_empty(),
            "一致行が全部マーク済みなので解除になる"
        );
        assert_eq!(f.tab().pending_metadata_mark, None);
    }

    // ─── タグ自動付与ルールのメタデータ条件（#2578 M2）────────────────────

    /// タグ機能を配線し、メタデータ条件のルール 1 本（場所 `under`、空なら限定なし）を載せる。
    fn set_metadata_rule(f: &mut Fixture, under: &str) {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::config::AppConfig;
        use crate::domain::tag::TagColor;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
        let store = Arc::new(TagManager::new());
        let tag = store.create("大きい", TagColor::Red).id;
        store.set_rules(vec![TagRule::new(tag, "width:>1", under, true)]);
        f.state.ui.tags = TagState::new(store);
        f.state.ui.tags.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );
    }

    /// ルールを今のストアへ差し替える（`under` 空は限定なし）。
    fn replace_rules(f: &Fixture, condition: &str, under: &str) {
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagStore;
        let store = f.state.ui.tags.store().expect("store").clone();
        let tag = store.tags()[0].id.clone();
        store.set_rules(vec![TagRule::new(tag, condition, under, true)]);
    }

    /// メタデータ条件のタグルールだけが需要のとき、走査はルールの場所に入るときだけ起こる。
    /// 場所が別フォルダーのルールだけなら走査は出ず、場所が表示中フォルダー（配下を含む）か
    /// 場所なしなら出る。
    ///
    /// 落ちる条件: タグを需要に数えない（場所なしでも走査が出ない）／場所で絞らない（別
    /// フォルダーのルールだけでも走査が出る）。
    #[test]
    fn tag_metadata_rule_triggers_scan_only_in_scope() {
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], false);
        assert_eq!(f.tab().metadata_scan, None, "前提: 需要なし");
        let here = f.state.ui.pane_manager.panes[0]
            .get_current_path()
            .to_canonical_url();

        // 場所が別フォルダー: 走査しない。
        set_metadata_rule(&mut f, r"D:\elsewhere");
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "場所外のルールだけでは走査しない"
        );

        // 場所が表示中のフォルダー: その配下のファイルを読む。
        replace_rules(&f, "width:>1", &here);
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        assert!(
            f.tab().metadata_scan.is_some(),
            "場所に入るファイルがあれば走査する"
        );
        wait_until_jobs_idle(&f.state);
        let mut asked = f.probe.asked();
        asked.sort();
        assert_eq!(asked, vec!["a.txt", "b.txt"]);
        let completion = f.probe.take_done().pop().expect("完了通知");
        MetadataSortController::handle_scanned(&mut f.state, completion);
        assert_eq!(f.tab().metadata_scan, None);
        assert!(f.unscanned().is_empty());
    }

    /// 場所なしのメタデータ条件のルールも走査の需要になる。
    ///
    /// 落ちる条件: 場所なしのルールを `metadata_rules_apply_to(None)` が拒む。
    #[test]
    fn tag_metadata_rule_without_scope_triggers_scan() {
        let mut f = Fixture::new(vec![file("a.txt", 10)], &[], false);
        set_metadata_rule(&mut f, "");
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        assert!(f.tab().metadata_scan.is_some());
        wait_until_jobs_idle(&f.state);
    }

    /// タグ機能の無効（オプトアウト）では、メタデータ条件のルールがあっても走査しない。
    ///
    /// 落ちる条件: 需要をストアのルールだけで数え、`[tags] enabled = false` を見ない。
    #[test]
    fn tag_metadata_rule_does_not_scan_when_tags_are_off() {
        use crate::domain::config::{AppConfig, TagConfig};
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
        let mut f = Fixture::new(vec![file("a.txt", 10)], &[], false);
        set_metadata_rule(&mut f, "");
        let config = AppConfig {
            tags: Some(TagConfig {
                enabled: Some(false),
            }),
            ..Default::default()
        };
        f.state
            .ui
            .tags
            .refresh_colors(&ColorTokens::new(false, AccentColors::DEFAULT), &config);

        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);

        assert_eq!(f.tab().metadata_scan, None);
    }

    /// ルールの編集（`persist_and_refresh`）で、表示中タブの走査が出る／ルールを消すと取り消される。
    ///
    /// 落ちる条件: `persist_and_refresh` が入口を呼ばない（ルールを足しても開いている一覧は
    /// 次に再列挙するまで走査されずバッジが出ない）／需要が消えても走査を取り消さない。
    #[test]
    fn rule_change_triggers_scan() {
        use crate::presentation::windows::window_state::TagController;
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], true);
        set_metadata_rule(&mut f, r"D:\elsewhere");
        replace_rules(&f, "width:>1", "");
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "前提: 編集しただけでは走査しない"
        );

        TagController::persist_and_refresh(&mut f.state);
        assert!(
            f.tab().metadata_scan.is_some(),
            "メタデータのルールを足すと表示中タブの走査が出る"
        );

        replace_rules(&f, "*.txt", "");
        TagController::persist_and_refresh(&mut f.state);
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "メタデータのルールが無くなれば走査は取り消される"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// ルールの編集は裏のタブにも走査をかける（タブの切り替えは再列挙も走査も起こさないので、
    /// 表示中のタブだけだと切り替えた先のバッジがいつまでも出ない）。
    ///
    /// 落ちる条件: `ensure_rule_metadata_scans` が各ペインの表示中タブしか回さない。
    #[test]
    fn rule_change_scans_background_tabs() {
        use crate::presentation::windows::window_state::TagController;
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], true);
        set_metadata_rule(&mut f, r"D:\elsewhere");
        // 一覧を持つタブ 0 を裏へ回す。
        let pane = &mut f.state.ui.pane_manager.panes[0];
        let front = pane.add_tab(crate::domain::virtual_path::VirtualPath::from_string(
            r"D:\elsewhere",
        ));
        pane.set_active_tab_index(front);
        assert_ne!(f.state.ui.pane_manager.panes[0].active_tab_index(), 0);

        replace_rules(&f, "width:>1", "");
        TagController::persist_and_refresh(&mut f.state);
        assert!(
            f.state.ui.pane_manager.panes[0].tabs[0]
                .metadata_scan
                .is_some(),
            "裏のタブにも走査が出る"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// 起動時、タグ機能の有効の印が立つ前（色表を組む前）に列挙が完了した一覧も、テーマの
    /// 適用で色表を組んだ直後の `ensure_tag_rule_scans` で走査される。
    ///
    /// 落ちる条件: テーマ適用の経路がメタデータ条件のルールの走査を起こし直さない（起動時に
    /// 復元したタブでバッジが次の移動まで出ない。#2578 の実機検証で見つかった）。
    #[test]
    fn theme_apply_starts_rule_scan_for_listings_completed_before_tags_were_enabled() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::config::AppConfig;
        use crate::domain::tag::TagColor;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
        use crate::presentation::windows::window_state::LayoutController;
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], true);
        let store = Arc::new(TagManager::new());
        let tag = store.create("大きい", TagColor::Red).id;
        store.set_rules(vec![TagRule::new(tag, "width:>1", "", true)]);
        // 色表をまだ組んでいない＝起動直後の状態。
        f.state.ui.tags = TagState::new(store);
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "前提: 有効の印が立つ前の列挙完了では走査しない"
        );

        f.state.ui.tags.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );
        LayoutController::ensure_tag_rule_scans(&mut f.state);
        assert!(
            f.tab().metadata_scan.is_some(),
            "色表を組んだ直後に走査を起こし直す"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// 窓ハンドル確定後の出し直しは、確定前に出た飛行中の走査を取り消して新しい走査を出す
    /// （確定前の走査の完了通知は捨てられうるので、それを待ち続けない）。
    ///
    /// 落ちる条件: 飛行中の走査があると `ensure` が何もせず戻るので、取り消さずに `ensure` だけを
    /// 呼ぶと古い（通知の届かない）走査が残る。
    #[test]
    fn resubmit_all_scans_replaces_scans_started_before_the_window_was_ready() {
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], true);
        set_metadata_rule(&mut f, "");
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        let before = f.tab().metadata_scan.expect("前提: 走査が飛行中");

        MetadataSortController::resubmit_all_scans(&mut f.state);

        let after = f.tab().metadata_scan.expect("出し直した走査が飛行中");
        assert_ne!(after, before, "確定前の走査を新しい走査で置き換える");
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// 走査の完了は、並びが変わらなくても再描画する（バッジは行の描画で値を引くため）。
    ///
    /// 落ちる条件: `reordered == false` のとき再描画しない（名前順のままタグだけが走査で
    /// 決まる一覧で、走査前のバッジが残る）。
    #[test]
    fn scan_completion_invalidates_even_when_order_is_unchanged() {
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], false);
        set_metadata_rule(&mut f, "");
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("完了通知");
        f.calls.lock().unwrap().clear();

        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(f.names(), vec!["a.txt", "b.txt"], "並びは動かない");
        assert!(
            f.calls.lock().unwrap().iter().any(|c| c == "invalidate"),
            "並びが動かなくても再描画する"
        );
    }
}
