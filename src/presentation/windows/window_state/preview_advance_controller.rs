//! プレビューを次/前の「ファイル」へ送る（#1408 M1）。
//!
//! プレビューペインは一覧のカーソルへ追随する設計（[`PreviewController`]）なので、「送る」の
//! 実体は一覧のカーソル移動でしかない。この器は
//!
//! 1. 送り先の行を決める（ディレクトリと `..` を飛ばす）
//! 2. カーソル（ハイライト）だけを動かす（チェック集合は触らない）
//! 3. プレビューを送り先へ追随させる
//!
//! の 3 手を 1 つの動詞にまとめる。#2 の後始末で [`PreviewController::update_for_selection`]
//! を**明示的に呼ぶ**のは、`set_selected_item` がビューの外から呼ぶ操作だから。実機でも
//! `ILVN_COMMAND_TARGET_CHANGED` はその場では飛ばず、`invalidate()` が起こす次の `WM_PAINT`
//! の出口（`item_list_view.rs::wnd_proc` → `notify_command_target_if_changed`）でようやく
//! 飛ぶ。モックのビューにはメッセージループが無いのでこの経路は永久に飛ばない。合流点を
//! 直接呼べば実機でもテストでも決定的に追随する。二重に呼ばれても `update_for_selection` は
//! `preview_shown` の比較で弾くので害はない。
//!
//! **プレビューを明示的に追随させるのはここが最初である。** ビューの外からカーソルを動かす
//! 既存の経路（`SearchController::perform_search_and_jump` / `toggle_selection_and_advance`）が
//! 明示的に呼んでいるのは `RolesController::update_roles_viewport_for_active_tab`（#1116）
//! だけで、プレビュー側は次の `WM_PAINT` に任せている——あちらはカーソルを動かすことが目的で、
//! プレビューは付随だからである。ここは**プレビューを動かすことが目的**なので、同じ経路に
//! 任せると「送ったのに変わらない」がテストから見えない。

use super::layout_state::PendingAdvance;
use super::tab::PendingAdvanceLanding;
use super::{
    DirectoryListingController, NavigationController, PreviewController, RolesController,
    WindowState,
};
use crate::application::job_manager::{ExpansionTarget, JobId};
use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use windows::Win32::Foundation::HWND;

/// 送りの向き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceDirection {
    Next,
    Prev,
}

/// 誰が送りを起こしたか（#2015）。
///
/// 送りの規則はどちらでも同じで、違うのは**越境の待ちの寿命**だけ——スライドショーが起こした
/// 越境は、スライドショーを止めた時点で待っている列挙ごと捨てる（[`PendingAdvance::origin`]）。
///
/// [`PendingAdvance::origin`]: super::layout_state::PendingAdvance::origin
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceOrigin {
    /// 利用者の操作（コマンド・右クリック・束縛）。
    User,
    /// スライドショーの tick。どの走行かを一緒に運ぶ（非同期の完了が届いたとき、その走行が
    /// まだ走っているかを突き合わせる。前の走行の失敗で今の走行を止めないため）。
    Slideshow(super::SlideshowRunId),
}

/// 隣のフォルダーへ越えたあと、カーソルをどちらの端へ置くか（#1408）。
///
/// **「先頭/末尾の行」ではなく「先頭/末尾の**ファイル**」である。** 素直に index 0 へ置くと
/// `..` にカーソルが乗り、送ったのにプレビューがフォルダー情報になる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceLanding {
    /// 次のフォルダーへ進んだ（`Next`）ので、そのフォルダーの最初のファイルから読み始める。
    FirstFile,
    /// 前のフォルダーへ戻った（`Prev`）ので、そのフォルダーの最後のファイルから読み戻る。
    LastFile,
}

impl AdvanceLanding {
    /// この向きで越えたときの着地点。
    pub fn for_direction(dir: AdvanceDirection) -> Self {
        match dir {
            AdvanceDirection::Next => Self::FirstFile,
            AdvanceDirection::Prev => Self::LastFile,
        }
    }
}

pub struct PreviewAdvanceController;

impl PreviewAdvanceController {
    /// 端に達したことを知らせる唯一の出口（#2015）。
    ///
    /// スライドショー中は tick のたびに `advance` を叩き続けるので、端で送りを続けられない
    /// ことをここで止めておかないと、次の tick でまた同じ端へぶつかってトーストが積み上がる
    /// （3 つの出口それぞれで個別に止めると、非同期の越境失敗（`on_siblings_ready` の 2 か所）
    /// だけ止め忘れて毎 tick トーストが出続ける、という穴が再発しやすい）。停止できたときは
    /// スライドショー側のトースト（`toast-preview-slideshow-ended`）だけを出し、通常の
    /// 「端に達した」トーストは出さない——**1 枚だけ**にするため。
    fn report_no_more(state: &mut WindowState) {
        use super::{SlideshowController, StopReason};
        use crate::presentation::components::toast_notification::ToastOptions;

        if SlideshowController::stop(state, StopReason::Ended) {
            return;
        }
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!(
                "toast-preview-advance-no-more"
            )));
        }
    }

    /// `preview-next` / `preview-prev` の本体。
    ///
    /// プレビューが非表示のとき（[`PreviewController::is_active`] が false）はカーソルを動かさず
    /// トースト（`toast-preview-advance-unavailable`）で返る。
    ///
    /// その方向にもうファイル行が無いときは**フォルダーの端**である。設定
    /// [`AppConfig::preview_advance_across_folders`] が on なら隣のフォルダーへ続け
    /// （[`cross_to_sibling`](Self::cross_to_sibling)）、off（既定）ならカーソルを動かさず
    /// [`report_no_more`](Self::report_no_more) で返る。
    ///
    /// [`AppConfig::preview_advance_across_folders`]:
    ///     crate::domain::config::AppConfig::preview_advance_across_folders
    pub fn advance(state: &mut WindowState, dir: AdvanceDirection) {
        Self::advance_from(state, dir, AdvanceOrigin::User);
    }

    /// [`advance`](Self::advance) の本体。`origin` は越境の待ち（[`PendingAdvance`]）に控える
    /// だけで、送りの規則そのものは変えない（#2015）。
    pub fn advance_from(state: &mut WindowState, dir: AdvanceDirection, origin: AdvanceOrigin) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if !PreviewController::is_active(state) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-advance-unavailable"
                )));
            }
            return;
        }

        let pane_index = state.ui.pane_manager.active_pane_index();
        let target = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| {
                let len = lv.get_item_count().max(0) as usize;
                let from = lv.get_focused_item_index().map(|i| i.max(0) as usize);
                let is_file = |i: usize| lv.item_at(i).is_some_and(|item| !item.file_type.is_dir());
                Self::next_file_index(len, from, dir, &is_file)
            });

        let Some(index) = target else {
            Self::cross_to_sibling(state, pane_index, dir, origin);
            return;
        };

        if let Some(lv) = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.set_selected_item(index as i32);
            lv.ensure_visible(index as i32);
        }
        // ビューの借用を手放した後に呼ぶ（プログラム的スクロールは親へ通知されないため、
        // #1116 と同じ手当て）。
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
        // 上のモジュール doc のとおり、合流点を明示的に呼ぶ。マークが 2 件以上残っていても
        // ダイジェストではなく送り先を出す（#2430）。
        PreviewController::follow_cursor(state, pane_index);
    }

    /// フォルダーの端に達した。設定が on なら隣のフォルダーへ続ける（#1408）。
    ///
    /// **親フォルダーを列挙するのは非同期**（ワーカーのレーンへ投げ、`AppMessage::
    /// TreeExpandComplete` で戻る）。ここで同期に読むと、SMB / クラウドでは UI スレッドが
    /// 数十秒止まる（#881）。列挙が返ってきたところが [`on_siblings_ready`](Self::on_siblings_ready)。
    ///
    /// 越えられない場所は先に弾く:
    ///
    /// - 設定が off（既定）——ここが「端で止まる」の実装そのもの。
    /// - 検索結果（`search://`）・合成一覧（`tag://` などの疑似ルート）——行が「現在地の子」では
    ///   ないので、親の一覧に「いま居るフォルダー」が現れない。隣という概念が無い。
    /// - 親が無い（ドライブ直下・書庫のルート・疑似ルートそのもの）。
    ///
    /// 既に別の越境を待っているときは投げ直さない（連打で列挙が積み上がらないように）。
    fn cross_to_sibling(
        state: &mut WindowState,
        pane_index: usize,
        dir: AdvanceDirection,
        origin: AdvanceOrigin,
    ) {
        // 端に達したときだけ読む（選択が動くたびに走る経路ではない）ので `load` でよい。
        let allowed = state
            .services
            .config_repository
            .as_ref()
            .is_some_and(|repo| repo.load().preview_advance_across_folders());

        let target = allowed
            .then(|| Self::sibling_scan_request(state, pane_index))
            .flatten();

        let Some((fs, parent, from_folder_name, visibility)) = target else {
            Self::report_no_more(state);
            return;
        };

        // 待っている最中の連打では投げ直さない（先の要求の結果で越える）。
        if state.ui.layout_state.preview_advance.is_some() {
            return;
        }

        let view_id = state.ui.pane_manager.panes[pane_index].active_tab().view_id;
        let Some(job_id) = state.services.job_manager.as_ref().and_then(|jm| {
            jm.request_tree_expansion(
                fs,
                parent.to_fs_path(),
                ExpansionTarget::PreviewSibling,
                visibility,
            )
        }) else {
            return;
        };
        state.ui.layout_state.preview_advance = Some(PendingAdvance {
            job_id,
            view_id,
            dir,
            origin,
            parent,
            from_folder_name,
            generation: state.ui.layout_state.preview_generation,
        });
    }

    /// 越境の投入に要る材料。越えられない場所なら `None`（判定を 1 か所へ集める）。
    ///
    /// 返すのは（親を列挙する FS・親のパス・いま居るフォルダーの名前・列挙フィルタ）。
    /// フィルタの解決は一覧・ツリー・パンくずと同じ 1 本（#835 / #1457）を
    /// 通す——ここだけ別の基準で読むと、一覧に出ていないフォルダーへ送りが飛ぶ。
    fn sibling_scan_request(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<(
        std::sync::Arc<dyn crate::domain::FileSystem>,
        VirtualPath,
        String,
        crate::application::visibility_filter::VisibilityFilter,
    )> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let current = pane.get_current_path();
        if current.is_search() || current.is_synthetic_view() {
            return None;
        }
        let parent = current.parent()?;
        let from_folder_name = current.file_name()?;
        let fs = pane.active_tab().navigator.get_current_fs();
        let visibility = DirectoryListingController::resolve_visibility(state, &parent);
        Some((fs, parent, from_folder_name, visibility))
    }

    /// 親フォルダーの列挙が返ってきた（`AppMessage::TreeExpandComplete` の
    /// [`ExpansionTarget::PreviewSibling`] 宛）。隣のフォルダーを選んでそこへ移る。
    ///
    /// 受理の条件は 2 つ。**`job_id`** が待っているものと一致すること（より新しい要求が
    /// 出ていれば古い結果は捨てる）と、**`view_id`** が今のアクティブタブと一致すること
    /// （列挙を待つ間にタブやペインを切り替えられる。照合しないと、利用者が見ている別のタブが
    /// 勝手に移動する）。
    pub fn on_siblings_ready(
        state: &mut WindowState,
        window: HWND,
        job_id: JobId,
        result: Result<Vec<FileItem>, AppError>,
    ) {
        let Some(pending) = state.ui.layout_state.preview_advance.take() else {
            return;
        };
        if pending.job_id != job_id {
            // より新しい要求が待っている。取り出した控えを戻して古い結果を捨てる。
            state.ui.layout_state.preview_advance = Some(pending);
            return;
        }

        let pane_index = state.ui.pane_manager.active_pane_index();
        // **プレビューを閉じていたら、もう送りの結果は要らない。**
        //
        // 世代（下）では捕まえられない。`PreviewController::toggle` の OFF 分岐は
        // `preview_shown` を落としてジョブを取り消すだけで `bump_generation` を通らない
        // （世代が進むのは `submit_preview` と `invalidate` だけ）ので、閉じても世代は
        // 一致したままになる。ここを欠くと「`F3` で閉じたのに、遅れて届いた送りの結果だけが
        // 現在地を隣のフォルダーへ動かす」——利用者から見れば、閉じた機能が場所を書き換える。
        //
        // 判定を**結果の適用側**へ置くのは、閉じる経路が増えても効かせるため。`toggle` の
        // OFF 分岐で `preview_advance` を落とす手もあるが、それだと閉じ方が増えるたびに
        // 落とし忘れの穴が空く。
        let still_here = PreviewController::is_active(state)
            && state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .is_some_and(|pane| {
                // タブが入れ替わっていないこと。
                if pane.active_tab().view_id != pending.view_id {
                    return false;
                }
                // **かつ、そのタブがまだ送りを起こしたフォルダーに居ること。** `view_id` は
                // タブごとに 1 度採番されるだけで移動しても変わらないので、これを欠くと
                // 「待っている間に同じタブで別の場所へ移った」が素通りし、古い親の一覧から
                // 選んだ隣へ飛ぶ。
                //
                // **親だけでは足りない。** 待っている間に同じ親の下の別のフォルダーへ移ると
                // （`work\sub` の送り中に `work\other` を開く）親は一致してしまい、利用者が
                // 今開いたばかりの場所から引き剥がされる。起点のフォルダー名まで見る。名前は
                // どちらも同じ `current.file_name()` から採っているので、綴りの揺れは無い。
                let current = pane.get_current_path();
                let same_parent = current
                    .parent()
                    .is_some_and(|now| now.to_canonical_url() == pending.parent.to_canonical_url());
                let same_folder = current.file_name().as_deref() == Some(&pending.from_folder_name);
                same_parent && same_folder
            })
            // **かつ、プレビューが映しているものが変わっていないこと。** 場所の照合だけだと、
            // 同じフォルダーに居たまま別のファイルを選んだ利用者を隣のフォルダーへ連れて行く
            // ——待ちが長い FS ほど「送りをやめて別のものを見る」操作と競合する。
            && state.ui.layout_state.preview_generation == pending.generation;
        if !still_here {
            // 待っている間に別のタブ／ペインへ移った、あるいは同じタブで別の場所へ移った。
            // **黙って捨てる**——トーストも出さない（利用者はもう別の場所を見ており、そこで
            // 何かが起きたと読めてしまう）。
            return;
        }

        let mut items = match result {
            Ok(items) => items,
            Err(_) => {
                Self::report_no_more(state);
                return;
            }
        };
        // 隣の順は**表示順**で決める。`TreeExpansionJob::new_for_directory` はディレクトリだけを
        // 残して `name.cmp` で並べて返すが、あれは**自然順の設定（#1357）を見ない**素の比較なので、
        // 一覧で `file2` → `file10` に見える利用者に対して隣の順だけ `file10` → `file2` になる。
        //
        // ここで揃うのは自然順までで、**そのフォルダーに保存された並べ替え（#478）は見ない**
        // ——隣の順は常に名前順である（仕様。`docs/dev/specs/operations/commands.md`）。
        crate::application::item_model::sort_in_display_order(&mut items);

        let Some(sibling) = Self::pick_sibling(&items, &pending.from_folder_name, pending.dir)
        else {
            Self::report_no_more(state);
            return;
        };

        // 行から行き先を組むのは `child_for_listing_item` の 1 本へ通す（#1715 / #1774 の規則を
        // 書き写さない）。基点は**列挙を投げたときの親**——現在地から取り直すと、上の照合を
        // すり抜けた場合に古い隣を新しい親の鎖へ継ぐことになる。
        let destination = pending
            .parent
            .child_for_listing_item(&sibling.path.to_string_lossy(), &sibling.name);

        // 投げる**前**の列挙ジョブを控える。下で「変わったか」を見るために要る。
        let before = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.active_tab().in_flight_listing);

        NavigationController::navigate_to_path(state, window, pane_index, destination, None);

        // 着地点は**投げたあと**に、その列挙ジョブへ結びつけて預ける（#1049 の
        // `pending_selection` と同じ形）。投げる前に置くと、ナビゲーションが失敗して列挙が
        // 始まらなかったときに着地点だけが残り、そのタブの次の列挙が食う。
        //
        // **`in_flight_listing` が「変わったとき」だけ結ぶ。** `navigate_to_path` は行き先を
        // 解決できないと（クラウド未認証・接続断・書庫の鍵）エラーを出して**帰るだけ**で、
        // `in_flight_listing` に触らない。そのときファイル監視由来の再列挙が走っていれば
        // 値は Some のままなので、素直に読むと**旧フォルダーの再列挙**へ着地点が結ばれ、
        // 完了時に先頭のファイルへカーソルとプレビューが飛ぶ（エラー通知と同時に、頼んで
        // いない場所へ移る）。
        let landing = AdvanceLanding::for_direction(pending.dir);
        let mut bound = false;
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .map(|pane| pane.active_tab_mut())
            && let Some(job) = tab.in_flight_listing
            && Some(job) != before
        {
            tab.pending_advance_landing = Some(PendingAdvanceLanding {
                job,
                landing,
                origin: pending.origin,
            });
            bound = true;
        }
        // 隣へ**移れなかった**（`navigate_to_path` がエラーを出して帰った）のがスライドショーの
        // 越境なら、ここで止める（#2015）。続けると次の tick がまた同じ隣へ向かい、間隔ごとに
        // 同じエラーを出し続ける。エラーはナビゲーション側が既に出しているので無言でよい。
        if !bound && let AdvanceOrigin::Slideshow(run) = pending.origin {
            super::SlideshowController::stop_run(state, run, super::StopReason::Silent);
        }
    }

    /// 親の一覧から隣のフォルダーを選ぶ純関数（#1408）。
    ///
    /// `items` は**表示順**（`sort_in_display_order` 済み）。`from` は今居るフォルダーの名前で、
    /// その行から向きの側にある**最初のディレクトリ**を返す。ファイルは隣の候補にしない
    /// （送りが移れるのはフォルダーだけ）。`..` も候補にしない。
    ///
    /// 起点が見つからない（親の一覧に今居るフォルダーが無い＝消された／権限で見えない）ときは
    /// `None`。**そこで「先頭から」に倒さない**——押した人にとっては「隣へ 1 つ」であって、
    /// 知らない場所へ飛ぶ操作ではない。
    pub(crate) fn pick_sibling<'a>(
        items: &'a [FileItem],
        from: &str,
        dir: AdvanceDirection,
    ) -> Option<&'a FileItem> {
        let is_folder =
            |item: &FileItem| item.file_type == crate::domain::file_system::FileType::Directory;
        // 起点は**まず完全一致で、無ければ大小を無視して**引く。`from` はナビゲーターが持つ
        // パスの綴りで、正規化（`PathResolver::normalize`）は大小を畳まない——アドレスバーや
        // コマンドラインで `C:\work\SUB` と打って入ると、親の列挙が返す実際の綴り `sub` と
        // 一致せず、越境が黙って効かない（#1456 の「引き当てキーと I/O の実引数を同じ変数で
        // 兼ねない」と同型）。完全一致を先に見るので、大小だけが違う 2 つが並ぶ FS
        // （クラウド・SFTP）でも正しい方を選ぶ。
        let at = items
            .iter()
            .position(|item| is_folder(item) && item.name == from)
            .or_else(|| {
                items
                    .iter()
                    .position(|item| is_folder(item) && item.name.eq_ignore_ascii_case(from))
            })?;
        match dir {
            AdvanceDirection::Next => items[at + 1..].iter().find(|item| is_folder(item)),
            AdvanceDirection::Prev => items[..at].iter().rev().find(|item| is_folder(item)),
        }
    }

    /// 送り先の行を決める純関数。
    ///
    /// `from` は現在のカーソル行（無ければ `None`）。`is_file(i)` は i 行目が「送りの対象になる
    /// ファイル」か（ディレクトリと `..` は false）。`from` 自身は含めずその次/前から走査し、
    /// 折り返しはしない（端に達したら `None`）。
    pub(crate) fn next_file_index(
        len: usize,
        from: Option<usize>,
        dir: AdvanceDirection,
        is_file: &dyn Fn(usize) -> bool,
    ) -> Option<usize> {
        match dir {
            AdvanceDirection::Next => {
                let start = from.map(|f| f + 1).unwrap_or(0);
                (start..len).find(|&i| is_file(i))
            }
            AdvanceDirection::Prev => {
                let end = from.unwrap_or(len);
                (0..end).rev().find(|&i| is_file(i))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{FileItem, FileType};
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item, push_second_pane,
    };

    fn parent_dir_item() -> FileItem {
        FileItem::new(
            "..".to_string(),
            std::path::PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    fn dir_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// プレビューを開いた状態で `items` を一覧へ載せ、`target` の行へカーソルを置く。
    fn state_with_items(items: Vec<FileItem>, target: &str) -> WindowState {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, Some(target), true)
            .expect("apply_items_to_pane should succeed");
        state
    }

    fn focused_index(state: &WindowState) -> Option<i32> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()?
            .get_focused_item_index()
    }

    /// チェック（マーク）が付いている行の実体パス。
    ///
    /// **`get_selected_item_indices()` は使わない。** あれは実ビューではハイライト選択を返し
    /// （`ports.rs` が `selected_indices()` へ委譲する）、`MockListView` ではチェック集合を
    /// 返す——意味がモックと実物で食い違うので、チェックを見る道具にはならない。
    fn checked_paths(state: &WindowState) -> Vec<std::path::PathBuf> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("一覧がある")
            .checked_paths()
    }

    /// 送りがフォルダー行を飛ばして次のファイルへ進むこと。
    ///
    /// **`..` の取りこぼしはここでは見えない。** `..` は必ず表示順の先頭にあり、Next の走査は
    /// カーソルの次から始まるので一度も評価されない。`..` を踏むのは Prev で先頭まで戻るとき
    /// だけなので、そちらは
    /// [`advancing_backwards_stops_at_the_first_file`](self::advancing_backwards_stops_at_the_first_file)
    /// が見る（`FileItem::is_dir` を使った誤実装を入れて、落ちるのがあちらだけであることを
    /// 確認済み）。
    #[test]
    fn advancing_skips_folders_and_the_parent_entry() {
        let mut state = state_with_items(
            vec![
                parent_dir_item(),     // 0: ..
                dir_item("folder-a"),  // 1: フォルダー
                mk_item("first.txt"),  // 2: ファイル
                dir_item("folder-b"),  // 3: フォルダー
                mk_item("second.txt"), // 4: ファイル
            ],
            "first.txt",
        );
        assert_eq!(
            focused_index(&state),
            Some(2),
            "前提: first.txt にカーソルがある"
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(
            focused_index(&state),
            Some(4),
            "フォルダーを飛ばして次のファイル行へ進むこと"
        );
    }

    #[test]
    fn advancing_at_the_last_file_reports_the_boundary() {
        let mut state = state_with_items(
            vec![
                mk_item("first.txt"),
                dir_item("folder-a"),
                mk_item("second.txt"),
            ],
            "second.txt",
        );
        assert_eq!(focused_index(&state), Some(2));

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(
            focused_index(&state),
            Some(2),
            "末尾のファイルからさらに Next してもカーソルは動かないこと"
        );
    }

    /// 先頭のファイルより前へは行かないこと。**`..` を飛ばすかを実際に見る唯一のテスト。**
    ///
    /// 並びの先頭に `..`、その次にフォルダーを置き、最初のファイルから Prev する。判定に
    /// `FileItem::is_dir`（`FileType::Directory` としか比較せず、`ParentDir` に false を返す）を
    /// 使った実装だと、`..` を「ファイル」と読んで index 0 へカーソルが飛ぶ。Next 方向の
    /// テストではこの誤りは捕まらない（`..` は先頭にしか無く、前へ走査しないと踏まない）。
    #[test]
    fn advancing_backwards_stops_at_the_first_file() {
        let mut state = state_with_items(
            vec![
                parent_dir_item(),     // 0: ..
                dir_item("folder-a"),  // 1: フォルダー
                mk_item("first.txt"),  // 2: 最初のファイル
                mk_item("second.txt"), // 3
            ],
            "first.txt",
        );
        assert_eq!(
            focused_index(&state),
            Some(2),
            "前提: 最初のファイルにカーソルがある"
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Prev);

        assert_eq!(
            focused_index(&state),
            Some(2),
            "`..` もフォルダーもファイルではないので、カーソルは動かないこと"
        );
    }

    /// 送りが動かすのは**カーソル（ハイライト）だけ**で、チェック（マーク）は残ること。
    ///
    /// 見るのは `checked_paths()` である。`get_selected_item_indices()` は**実ビューでは
    /// ハイライトを返す**（`ports.rs` は `selected_indices()` へ委譲する）のに、`MockListView`
    /// はチェック集合を返す——つまりあちらを「チェック」として読むテストは、モックの上でしか
    /// 成り立たない主張になる。`checked_paths()` は両方でチェック集合を指す。
    #[test]
    fn advancing_moves_the_highlight_without_touching_the_checks() {
        let mut state = state_with_items(
            vec![
                mk_item("first.txt"),
                mk_item("second.txt"),
                mk_item("third.txt"),
            ],
            "first.txt",
        );
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.toggle_selection(1);
            lv.toggle_selection(2);
        }
        let before = checked_paths(&state);
        assert_eq!(before.len(), 2, "前提: 2 件チェック済み: {before:?}");

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(focused_index(&state), Some(1), "カーソルは動く");
        assert_eq!(
            checked_paths(&state),
            before,
            "送ってもチェック集合は変わらないこと"
        );
    }

    /// 送った後に `preview_shown` が送り先のファイルを指していること。
    ///
    /// **`update_for_selection` の明示呼び出しを外すと落ちる**（モックのビューには
    /// `WM_PAINT` を起こすメッセージループが無いので、それに乗る通知経路は永久に飛ばない）。
    #[test]
    fn advancing_updates_the_preview_without_waiting_for_a_paint() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        let shown = state
            .ui
            .layout_state
            .preview_shown
            .as_ref()
            .expect("プレビュー表示中なら対象が決まっているはず");
        assert!(
            matches!(shown, crate::presentation::windows::window_state::layout_state::PreviewShown::File { name, .. } if name == "second.txt"),
            "送り先（second.txt）を映していること: {shown:?}"
        );
    }

    /// 2 件以上マークしたままでも、送ると送り先のファイルを映すこと（#2430）。マークがあると
    /// プレビューはダイジェストを出すが、送りはマークを残すので、ダイジェストのままだと
    /// 「送ったのに変わらない」（スライドショーも見えないまま末尾まで進む）。
    ///
    /// 送りの後に遅れて届く通知（実機では次の `WM_PAINT` の出口で `ILVN_COMMAND_TARGET_CHANGED`
    /// が飛び、通常の `update_for_selection` を呼ぶ）でも送り先を保ち、カーソルが別の行へ
    /// 動いたらダイジェストへ戻ることまで見る。
    #[test]
    fn advancing_with_marks_left_shows_the_destination_instead_of_the_digest() {
        use crate::presentation::windows::window_state::layout_state::PreviewShown;
        let mut state = state_with_items(
            vec![mk_item("a.txt"), mk_item("b.txt"), mk_item("c.txt")],
            "a.txt",
        );
        let shown = |state: &WindowState| {
            state
                .ui
                .layout_state
                .preview_shown
                .clone()
                .expect("プレビュー表示中なら対象が決まっているはず")
        };
        {
            let lv = state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("一覧がある");
            lv.toggle_selection(0);
            lv.toggle_selection(1);
        }
        PreviewController::update_for_selection(&mut state, 0);
        assert!(
            matches!(shown(&state), PreviewShown::Multi { count: 2, .. }),
            "前提: 2 件マークでダイジェスト"
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);
        assert!(
            matches!(shown(&state), PreviewShown::File { ref name, .. } if name == "b.txt"),
            "マークが残っていても送り先（b.txt）を映すこと: {:?}",
            shown(&state)
        );

        // 遅れて届く選択通知でダイジェストへ戻らないこと。
        PreviewController::update_for_selection(&mut state, 0);
        assert!(
            matches!(shown(&state), PreviewShown::File { ref name, .. } if name == "b.txt"),
            "送りの後の通知でも送り先を保つこと: {:?}",
            shown(&state)
        );

        // カーソルを別の行へ動かすとマーク基準のダイジェストへ戻る。
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("一覧がある")
            .set_selected_item(2);
        PreviewController::update_for_selection(&mut state, 0);
        assert!(
            matches!(shown(&state), PreviewShown::Multi { count: 2, .. }),
            "カーソルが着地行を離れたらダイジェストへ戻ること: {:?}",
            shown(&state)
        );
    }

    /// 送りの着地の例外は**送り元のビュー**だけに効くこと（#2430 PR レビュー）。左右で同じ
    /// フォルダーを開き、右で 2 件マークしてカーソルを `b.txt` に置いた状態で、左の送りを
    /// `b.txt` に着地させてから右を見ると、右は送っていないのでダイジェストのままであること。
    /// 印をパスだけで照合すると、右でもダイジェストが消えて単一プレビューになる。
    #[test]
    fn the_advance_exception_does_not_leak_into_another_pane_on_the_same_folder() {
        use crate::presentation::windows::window_state::layout_state::PreviewShown;
        let items = || vec![mk_item("a.txt"), mk_item("b.txt"), mk_item("c.txt")];
        let mut state = state_with_items(items(), "a.txt");
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::MockListView::new()));
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            1,
            items(),
            Some("b.txt"),
            true,
        )
        .expect("apply_items_to_pane should succeed");
        {
            let right = state.ui.pane_manager.panes[1]
                .active_tab()
                .list_view
                .as_ref()
                .expect("一覧がある");
            right.toggle_selection(0);
            right.toggle_selection(2);
            right.set_selected_item(1);
        }

        // 左（ペイン 0）で送り、b.txt へ着地させる。
        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);
        assert_eq!(focused_index(&state), Some(1), "前提: 左の着地は b.txt");

        // 右（ペイン 1, カーソルも b.txt）へフォーカスを移したときの追随。
        PreviewController::update_for_selection(&mut state, 1);
        let shown = state
            .ui
            .layout_state
            .preview_shown
            .clone()
            .expect("プレビュー表示中なら対象が決まっているはず");
        assert!(
            matches!(shown, PreviewShown::Multi { count: 2, .. }),
            "送っていない右ペインはマーク基準のダイジェストのままであること: {shown:?}"
        );
    }

    #[test]
    fn advancing_while_the_preview_is_hidden_does_nothing() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        state.ui.layout_state.preview_visible = false;

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(
            focused_index(&state),
            Some(0),
            "プレビュー非表示ならカーソルを動かさないこと"
        );
    }

    // ─── `next_file_index`（純関数）───────────────────────────────────────

    #[test]
    fn next_file_index_from_none_finds_the_first_file_forward() {
        let is_file = |i: usize| i != 0; // index 0 だけディレクトリ相当
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, None, AdvanceDirection::Next, &is_file),
            Some(1)
        );
    }

    #[test]
    fn next_file_index_from_none_finds_the_last_file_backward() {
        let is_file = |i: usize| i != 2; // index 2 だけディレクトリ相当
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, None, AdvanceDirection::Prev, &is_file),
            Some(1)
        );
    }

    #[test]
    fn next_file_index_does_not_wrap_around() {
        let is_file = |_: usize| true;
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, Some(2), AdvanceDirection::Next, &is_file),
            None
        );
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, Some(0), AdvanceDirection::Prev, &is_file),
            None
        );
    }

    // ─── 隣のフォルダーへ続ける（#1408 の越境）─────────────────────────────

    /// 親フォルダーの一覧（表示順）。`..` とファイル行を混ぜてあるのは、どちらも隣の候補に
    /// しないことを見るため。
    fn parent_listing() -> Vec<FileItem> {
        vec![
            parent_dir_item(),
            dir_item("aaa"),
            dir_item("bbb"),
            mk_item("readme.txt"),
            dir_item("ccc"),
        ]
    }

    #[test]
    fn picking_a_sibling_takes_the_next_folder_after_the_one_we_came_from() {
        let items = parent_listing();
        let picked = PreviewAdvanceController::pick_sibling(&items, "bbb", AdvanceDirection::Next);
        assert_eq!(
            picked.map(|item| item.name.as_str()),
            Some("ccc"),
            "間に挟まるファイル行は隣の候補にしないこと"
        );
    }

    #[test]
    fn picking_a_sibling_backwards_takes_the_previous_folder() {
        let items = parent_listing();
        let picked = PreviewAdvanceController::pick_sibling(&items, "bbb", AdvanceDirection::Prev);
        assert_eq!(
            picked.map(|item| item.name.as_str()),
            Some("aaa"),
            "`..` を隣のフォルダーとして選ばないこと"
        );
    }

    #[test]
    fn picking_a_sibling_at_the_end_of_the_parent_returns_none() {
        let items = parent_listing();
        assert!(
            PreviewAdvanceController::pick_sibling(&items, "ccc", AdvanceDirection::Next).is_none(),
            "最後のフォルダーの先には進まない"
        );
        assert!(
            PreviewAdvanceController::pick_sibling(&items, "aaa", AdvanceDirection::Prev).is_none(),
            "最初のフォルダーより前には戻らない"
        );
    }

    /// 起点が親の一覧に無い（消された／権限で見えない）ときは `None`。
    ///
    /// **「見つからないなら先頭から」に倒さない。** 押した人にとっては「隣へ 1 つ」であって、
    /// 知らない場所へ飛ぶ操作ではない。
    #[test]
    fn picking_a_sibling_without_the_starting_folder_returns_none() {
        let items = parent_listing();
        assert!(
            PreviewAdvanceController::pick_sibling(&items, "gone", AdvanceDirection::Next)
                .is_none()
        );
    }

    /// 越境は既定オフ。端に達しても親の列挙を投げない。
    ///
    /// 設定を読む前に投げる実装（あるいは既定を on と読む実装）だと、`preview_advance` に
    /// 控えが立って落ちる。
    #[test]
    fn crossing_is_off_by_default_so_the_boundary_does_not_scan_the_parent() {
        let mut state = state_with_items(vec![mk_item("only.txt")], "only.txt");

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert!(
            state.ui.layout_state.preview_advance.is_none(),
            "既定では親フォルダーを列挙しないこと"
        );
    }

    /// 設定を on にすれば端で親を列挙し、**待っている間は投げ直さない**。
    ///
    /// 再入の関門を落とすと、送りを連打したぶんだけ列挙が積み上がる（NAS では 1 回が数秒
    /// 掛かる経路なので、押した回数だけ往復が残る）。
    #[test]
    fn crossing_scans_the_parent_once_while_it_is_waiting() {
        use crate::domain::config::{AppConfig, PreviewConfig};
        use crate::presentation::windows::window_state::pane_test_support::FixedConfigStore;

        let (mut state, _requested) = state_in_subfolder();
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(AppConfig {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        })));
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![mk_item("only.txt")],
            Some("only.txt"),
            true,
        )
        .expect("apply_items_to_pane should succeed");

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);
        let first = state
            .ui
            .layout_state
            .preview_advance
            .as_ref()
            .map(|pending| pending.job_id);
        assert!(first.is_some(), "端で親フォルダーの列挙を投げること");

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);
        let second = state
            .ui
            .layout_state
            .preview_advance
            .as_ref()
            .map(|pending| pending.job_id);
        assert_eq!(second, first, "待っている間は投げ直さないこと");
    }

    /// `C:\work\sub` を開いた状態。親（`C:\work`）があるので越境の対象になる。
    ///
    /// **列挙ジョブを回す `JobManager` を必ず据える**（返り値の 2 つ目が投入先パスの受信口）。
    /// これが無いと `navigate_to_path` はジョブ投入の手前で return し、`in_flight_listing` が
    /// 立たないので**着地点が常に預けられない**——つまり「捨てるべき結果を捨てたか」を見る
    /// テストが、捨てたからではなく**そもそも何も起きないから**緑になる（実際にそうなっていて、
    /// 照合を消す変異が 4 本とも素通りした）。
    fn state_in_subfolder() -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_with_fs,
        };
        use crate::tests::mocks::MockFileSystem;

        let fs = std::sync::Arc::new(MockFileSystem::new(vec![
            "C:\\",
            "C:\\work",
            "C:\\work\\sub",
            "C:\\work\\other",
        ]));
        let mut state = create_test_state_with_fs(fs);
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_path(VirtualPath::from_physical(std::path::PathBuf::from(
                "C:\\work\\sub",
            )))
            .expect("起点のフォルダーを開けること");
        let requested = attach_listing_job_manager(&mut state);
        (state, requested)
    }

    /// 親の一覧の行として渡すフォルダー。**パスは相対**にしてある。
    ///
    /// 絶対パスにすると `child_for_listing_item` が先頭の「絶対パスならそのまま」分岐で抜け、
    /// **基点を一切見ない**——基点を取り違える実装でも同じ行き先になるので、行き先を突き合わせる
    /// テストが何も守らなくなる。相対なら `join(display_name)` に落ち、基点が効く（ID ベースの
    /// クラウドで `id_based_child` が効くのと同じ位置）。
    fn sibling_row(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn waiting_for_siblings(state: &mut WindowState, job_id: JobId) {
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let generation = state.ui.layout_state.preview_generation;
        state.ui.layout_state.preview_advance = Some(PendingAdvance {
            job_id,
            view_id,
            dir: AdvanceDirection::Next,
            origin: AdvanceOrigin::User,
            parent: VirtualPath::from_physical(std::path::PathBuf::from("C:\\work")),
            from_folder_name: "sub".to_string(),
            generation,
        });
    }

    /// スライドショーの越境で、隣へのナビゲーションが**始まらなかった**ら走行を止めること。
    ///
    /// `JobManager` を据えない `state` では `navigate_to_path` がジョブ投入の手前で帰るので、
    /// `in_flight_listing` が変わらない＝「移れなかった」の形が作れる。**`on_siblings_ready` の
    /// 末尾の `!bound` の分岐を外すと落ちる**——次の tick がまた同じ隣へ向かい、間隔ごとに同じ
    /// エラーを出し続ける（PR#2077 レビュー P2）。利用者の越境（`User`）では止めるものが無い。
    #[test]
    fn a_crossing_that_cannot_navigate_ends_the_slideshow() {
        use crate::presentation::windows::window_state::SlideshowRun;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;

        let fs = std::sync::Arc::new(MockFileSystem::new(vec![
            "C:\\",
            "C:\\work",
            "C:\\work\\sub",
            "C:\\work\\tail",
        ]));
        let mut state = create_test_state_with_fs(fs);
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_path(VirtualPath::from_physical(std::path::PathBuf::from(
                "C:\\work\\sub",
            )))
            .expect("起点のフォルダーを開けること");
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let run = crate::presentation::windows::window_state::SlideshowRunId(1);
        state.ui.layout_state.slideshow = Some(SlideshowRun {
            id: run,
            view_id,
            interval_ms: 1000,
        });
        let job_id = JobId::from_raw(8);
        waiting_for_siblings(&mut state, job_id);
        state
            .ui
            .layout_state
            .preview_advance
            .as_mut()
            .expect("待ちを置いた")
            .origin = AdvanceOrigin::Slideshow(run);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "前提: 列挙ジョブは投入されない（JobManager が無い）"
        );

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "隣へ移れなかったスライドショーは止まること"
        );
        assert!(landing(&state).is_none(), "着地点は預けられていないこと");
    }

    fn landing(state: &WindowState) -> Option<AdvanceLanding> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .pending_advance_landing
            .map(|pending| pending.landing)
    }

    /// 隣が決まったら、**その隣へナビゲートし、着地点をその列挙ジョブへ結びつける**こと。
    ///
    /// 見るのは 2 つ。**行き先**（控えた親を基点に組むこと。現在地から親を取り直す実装だと、
    /// 上の照合をすり抜けた場合に古い隣を新しい親の鎖へ継ぐ）と、**着地点がジョブに結ばれて
    /// いること**（結ばないと、ナビゲーションが失敗したときに置き去りになり、そのタブの次の
    /// 列挙が食う）。
    #[test]
    fn crossing_navigates_to_the_sibling_and_binds_the_landing_to_that_listing() {
        let (mut state, requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        let went_to = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("隣のフォルダーへの列挙が投入されること");
        assert_eq!(
            went_to.to_canonical_url(),
            VirtualPath::from_physical(std::path::PathBuf::from("C:\\work\\tail"))
                .to_canonical_url(),
            "控えた親（C:\\work）を基点に隣を組むこと"
        );
        assert_eq!(
            landing(&state),
            Some(AdvanceLanding::FirstFile),
            "次のフォルダーの最初のファイルへ着地すると預けること"
        );
        let bound = state.ui.pane_manager.panes[0]
            .active_tab()
            .pending_advance_landing
            .map(|pending| pending.job);
        assert_eq!(
            bound,
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing,
            "着地点を、いま投げた列挙ジョブへ結びつけること"
        );
    }

    /// 待っている間に**同じタブで別の場所へ移った**結果は捨てる。
    ///
    /// `view_id` はタブごとに 1 度採番されるだけで移動しても変わらないので、タブの照合だけ
    /// では通ってしまう。通すと、古い親の一覧から選んだ隣へタブが飛ぶ。
    #[test]
    fn a_sibling_scan_for_a_folder_we_have_left_is_dropped() {
        let (mut state, _requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // 待っている間に別の場所（親が `C:\` になる場所）へ移った。
        let _ = state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_path(VirtualPath::from_physical(std::path::PathBuf::from(
                "C:\\work",
            )));

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![dir_item("sub"), dir_item("tail")]),
        );

        assert_eq!(landing(&state), None, "離れた場所の結果で動かさないこと");
    }

    /// より新しい要求が待っているときに届いた古い結果は捨て、**控えは残す**。
    ///
    /// 控えごと捨てると、あとから届く新しい結果が「待っていない」と見なされて無視され、
    /// 越境が二度と起きなくなる。
    #[test]
    fn a_stale_sibling_scan_is_dropped_without_losing_the_pending_one() {
        let (mut state, _requested) = state_in_subfolder();
        waiting_for_siblings(&mut state, JobId::from_raw(7));

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            JobId::from_raw(8),
            Ok(vec![dir_item("sub"), dir_item("tail")]),
        );

        assert!(
            state.ui.layout_state.preview_advance.is_some(),
            "待っている要求を捨てないこと"
        );
        assert_eq!(landing(&state), None, "古い結果で移動しないこと");
    }

    /// 待っている間に**プレビューを閉じて**いたら、その結果では動かさない。
    ///
    /// 世代の照合では捕まえられない穴である。`PreviewController::toggle` の OFF 分岐は
    /// `bump_generation` を通らないので、閉じても世代は一致したまま——「`F3` で閉じたのに、
    /// 遅れて届いた送りの結果だけが現在地を隣のフォルダーへ動かす」が起きる。
    #[test]
    fn a_sibling_scan_is_dropped_when_the_preview_was_closed() {
        let (mut state, _requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // 待っている間に `F3` で閉じた（世代は進まない）。
        let before = state.ui.layout_state.preview_generation;
        state.ui.layout_state.preview_visible = false;
        assert_eq!(
            state.ui.layout_state.preview_generation, before,
            "前提: 閉じても世代は進まない（進むなら世代の照合だけで足りてしまう）"
        );

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        assert_eq!(
            landing(&state),
            None,
            "閉じたあとに現在地を書き換えないこと"
        );
    }

    /// 待っている間に**同じ親の下の別のフォルダー**へ移っていたら、その結果では動かさない。
    ///
    /// 親だけを照合する実装だと、`work\sub` の送りを待つ間に `work\other` を開いた利用者が、
    /// 開いたばかりの場所から `sub` の隣へ引き剥がされる（親はどちらも `work` なので通る）。
    /// 起点のフォルダー名まで見て初めて捨てられる。
    #[test]
    fn a_sibling_scan_for_a_folder_we_left_for_its_sibling_is_dropped() {
        let (mut state, _requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // 待っている間に、同じ親の下の別のフォルダーを開いた。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_path(VirtualPath::from_physical(std::path::PathBuf::from(
                "C:\\work\\other",
            )))
            .expect("隣のフォルダーへ移れること");
        // **前提を明示する。** ここが `sub` のままだと、照合から起点名を落とす変異を入れても
        // 緑のまま通る（実際に一度そうなった）。
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .get_current_path()
                .file_name()
                .as_deref(),
            Some("other"),
            "前提: 別のフォルダーへ移っている"
        );

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        assert_eq!(
            landing(&state),
            None,
            "開いたばかりの隣のフォルダーから引き剥がさないこと"
        );
    }

    /// ナビゲーションが列挙を始めなかったときは、**着地点を結ばない**。
    ///
    /// `navigate_to_path` は行き先を解決できないとエラーを出して帰るだけで `in_flight_listing`
    /// に触らない。そこにファイル監視由来の再列挙が走っていると、素直に読む実装は**その旧
    /// フォルダーの列挙**へ着地点を結び、完了時に先頭のファイルへカーソルが飛ぶ。
    ///
    /// 「投げても列挙が始まらない」は、`JobManager` を外して作る（`state_in_subfolder` は
    /// 既定で据えるので、ここだけ明示的に落とす）。
    #[test]
    fn a_landing_is_not_bound_to_a_listing_that_was_already_running() {
        let (mut state, _requested) = state_in_subfolder();
        state.services.job_manager = None;
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // 送りとは無関係の再列挙が進行中。
        let unrelated = JobId::from_raw(42);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(unrelated);

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        assert_eq!(
            landing(&state),
            None,
            "自分が始めたのではない列挙へ着地点を結ばないこと"
        );
    }

    /// 待っている間に**同じフォルダーの別のファイルを選んで**いたら、その結果では動かさない。
    ///
    /// 場所の照合しか無い実装だと、タブもフォルダーも変わっていないので通ってしまい、送りを
    /// やめて別のものを見ようとした利用者が隣のフォルダーへ連れて行かれる。プレビューの世代は
    /// 「出すものが変わったときだけ」進むので、これを照合に足すと検出できる。
    #[test]
    fn a_sibling_scan_is_dropped_when_the_preview_moved_to_another_file() {
        let (mut state, _requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // 待っている間に別のファイルを選んだ＝プレビューが差し替わった。
        state.ui.layout_state.preview_generation = crate::application::preview::PreviewTarget(
            state.ui.layout_state.preview_generation.0 + 1,
        );

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        assert_eq!(
            landing(&state),
            None,
            "送りをやめて別のものを選んだ利用者を連れて行かないこと"
        );
    }

    /// 列挙を待つ間に別のタブ／ペインへ移っていたら、その結果では動かさない。
    ///
    /// `view_id` を見ないと、利用者がいま見ている別の場所が勝手に移動する。
    #[test]
    fn a_sibling_scan_that_belongs_to_another_tab_is_dropped() {
        use crate::application::roles_updater::ViewId;

        let (mut state, _requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // 待っている間にタブが入れ替わった（別のビューが表に出た）。
        if let Some(pending) = state.ui.layout_state.preview_advance.as_mut() {
            pending.view_id = ViewId(u64::MAX);
        }

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![dir_item("sub"), dir_item("tail")]),
        );

        assert_eq!(landing(&state), None, "別のタブを動かさないこと");
    }
}
