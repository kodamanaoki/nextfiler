//! プレビューのスライドショー（一定間隔の自動送り、#2015）。
//!
//! **送りの規則は 1 行も持たない。** プレビューは一覧のカーソルへ追随する設計で、送りの動詞
//! [`PreviewAdvanceController::advance`] が「フォルダーと `..` を飛ばす・カーソルだけ動かす・
//! プレビューを明示追随・端でトースト・設定 on なら隣のフォルダーへ非同期に越境」を全部持って
//! いる。ここは主窓の `WM_TIMER` からその動詞を叩くだけの薄い器で、規則を書き写さない
//! （書き写すと、手動送りと自動送りで挙動がずれたときにどちらが正か分からなくなる）。
//!
//! ## タイマーは「プレビューの中身が変わった」合流点で張り直す
//!
//! [`PreviewController::update_for_selection`] の `preview_shown` を書き換える 1 か所
//! （唯一の合流点）から [`SlideshowController::on_preview_changed`] を呼び、走行中なら
//! `SetTimer` を打ち直す。手動送り・矢印キー・越境の着地——プレビューの中身を変えるどの経路も
//! ここを通るので、「動いた時点から間隔を数え直す」が 1 か所の変更で全経路に効く。合流点でなく
//! 個々の送り経路（矢印キー・右クリック・越境完了）へ張り直しを書き足す設計だと、新しい送り経路
//! が増えるたびに書き忘れの穴が空く。
//!
//! ## 端は 1 か所で止める（[`PreviewAdvanceController::report_no_more`]）
//!
//! 「これ以上ファイルが無い」の出口は [`PreviewAdvanceController`] 内に 3 か所あった
//! （越境そのものが不要な場合・列挙が失敗した場合・隣が見つからなかった場合）。越境が非同期に
//! 失敗した場合も含めてスライドショーを止めないと、次の tick でまた `advance` が同じ端へ
//! ぶつかってトーストが出る——間隔ごとにトーストが積み上がる。3 つの出口すべてに止める処理を
//! 個別に書くと 1 つ書き忘れるだけで再発するので、`report_no_more` という 1 本の出口へ畳んで
//! そこでだけ止める。
//!
//! ## tick は「送りがまだ進行中」なら送らない
//!
//! `SetTimer` は周期で鳴り続けるが、1 回の送りは同期に終わらない——プレビューの生成
//! （`preview_in_flight`）、越境の親の列挙（`preview_advance`）、越境先の一覧の着地
//! （`pending_advance_landing`）はどれも非同期で、遅い FS では間隔より長くかかる。進行中に
//! 重ねて送ると、生成中のジョブを捨てて「読み込み中」のまま次へ飛ぶ／同じ隣への列挙を投げ直して
//! 先行するナビゲーションを取り消す、という形で壊れる。tick は進行中なら**何もしないで帰り**、
//! 終わった側（`handle_preview_ready` と `update_for_selection` の合流点）がタイマーを張り直して
//! 間隔を数え直す。

use super::{AdvanceOrigin, PreviewAdvanceController, PreviewController, WindowState};
use crate::application::roles_updater::ViewId;
use crate::presentation::constants::timer::SLIDESHOW_TIMER_ID;

/// 走行の識別子。開始のたびに 1 つ進む（`LayoutState::slideshow_runs`）。
///
/// 非同期の送り（越境の列挙・着地）はこの走行より長生きしうる——利用者が止めて、すぐ次を
/// 始めた後に、**前の走行**が投げた列挙の失敗が届く。そのとき「失敗したら止める」を走行の
/// 照合なしに掛けると、前の走行の失敗が今の走行を無言で止める（PR#2077 レビュー P2）。
/// 送りに載せて運び、止めるときに一致を見る（`SlideshowController::stop_run`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlideshowRunId(pub u64);

/// 走行中のスライドショー。
pub struct SlideshowRun {
    /// この走行の識別子。
    pub id: SlideshowRunId,
    /// 開始したタブ。tick のたびにアクティブタブと照合し、違えば止める（別タブのカーソルが
    /// 勝手に動かないため）。
    pub view_id: ViewId,
    /// 送りの間隔（ms）。開始時に config から読んで固定する（実行中に config を書き換えても
    /// 反映しないのは、`AppConfig::preview_slideshow_interval_secs` の規約どおり）。
    pub interval_ms: u32,
}

/// スライドショーを止めた理由。文言をどれにするか（あるいは無言にするか）を決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// 利用者がトグルで止めた。
    User,
    /// 自然に終わった——フォルダーの端に達した、あるいは別のタブへ移っていた。トーストで
    /// 知らせる（利用者が止めたのではないので、止まった理由を出さないと「送りが壊れた」に見える）。
    Ended,
    /// 黙って止める。プレビューを閉じたときがこれ——閉じたのは利用者自身で、閉じた機能に
    /// ついてトーストを出すと「閉じたのに何か言ってくる」になる。
    Silent,
}

pub struct SlideshowController;

impl SlideshowController {
    /// 走行中なら止め、そうでなければ始める（`preview-slideshow` コマンドの本体）。
    pub fn toggle(state: &mut WindowState) {
        if Self::is_running(state) {
            Self::stop(state, StopReason::User);
        } else {
            Self::start(state);
        }
    }

    /// スライドショーを始める。プレビューが非表示なら始めず、トーストで返す。
    fn start(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if !PreviewController::is_active(state) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-advance-unavailable"
                )));
            }
            return;
        }

        // 詳細タブを映している間はプレビューが作られない（#1507）。送る先が見えないまま走らせない
        // ために、プレビューへ切り替えて出し直してから始める。
        if state.ui.layout_state.side_pane_tab == crate::domain::config::SidePaneTab::Details {
            PreviewController::apply_tab(state, crate::domain::config::SidePaneTab::Preview);
            PreviewController::update_for_selection(
                state,
                state.ui.pane_manager.active_pane_index(),
            );
        }

        let interval_secs = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load().preview_slideshow_interval_secs())
            .unwrap_or(crate::domain::config::DEFAULT_SLIDESHOW_INTERVAL_SECS as u32);
        let interval_ms = interval_secs.saturating_mul(1000);

        let pane_index = state.ui.pane_manager.active_pane_index();
        let view_id = state.ui.pane_manager.panes[pane_index].active_tab().view_id;

        state.ui.layout_state.slideshow_runs += 1;
        state.ui.layout_state.slideshow = Some(SlideshowRun {
            id: SlideshowRunId(state.ui.layout_state.slideshow_runs),
            view_id,
            interval_ms,
        });
        Self::arm_timer(state);

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-preview-slideshow-started",
                seconds = interval_secs
            )));
        }
    }

    /// **その走行が**まだ走っていれば止める（非同期の送りの完了から呼ぶ形）。
    ///
    /// 送りに載せて運んだ [`SlideshowRunId`] と今の走行を突き合わせ、違えば何もしない——
    /// 前の走行が投げた列挙の失敗で、利用者が始め直した今の走行を止めないため。
    pub fn stop_run(state: &mut WindowState, run: SlideshowRunId, reason: StopReason) -> bool {
        if state
            .ui
            .layout_state
            .slideshow
            .as_ref()
            .is_none_or(|current| current.id != run)
        {
            return false;
        }
        Self::stop(state, reason)
    }

    /// スライドショーを止める。走っていたら `true`。
    pub fn stop(state: &mut WindowState, reason: StopReason) -> bool {
        use crate::presentation::components::toast_notification::ToastOptions;

        if state.ui.layout_state.slideshow.take().is_none() {
            return false;
        }
        Self::kill_timer(state);
        // この走行の tick が起こした越境の待ち（親の列挙中）は、走行ごと捨てる。残すと、届いた
        // 結果が「停止しました」の後で隣のフォルダーへ連れて行く。利用者が手で起こした越境は
        // この停止と無関係なので残す（`PendingAdvance::origin`）。既にナビゲーションを投げた後
        // （着地待ち）は移動そのものが確定しているので触らない——着地点をここで消しても
        // 「隣へ移ったのにカーソルが `..`」になるだけで、移らなかったことにはならない。
        if state
            .ui
            .layout_state
            .preview_advance
            .as_ref()
            .is_some_and(|pending| matches!(pending.origin, AdvanceOrigin::Slideshow(_)))
        {
            state.ui.layout_state.preview_advance = None;
        }

        let message = match reason {
            StopReason::User => Some(crate::fl!("toast-preview-slideshow-stopped")),
            StopReason::Ended => Some(crate::fl!("toast-preview-slideshow-ended")),
            StopReason::Silent => None,
        };
        if let Some(message) = message
            && let Some(toast) = &mut state.ui.toast_manager
        {
            toast.show(ToastOptions::info(message));
        }
        true
    }

    /// 主窓の `WM_TIMER`（[`SLIDESHOW_TIMER_ID`]）から呼ぶ。
    pub fn on_tick(state: &mut WindowState) {
        let Some((run_id, run_view_id)) = state
            .ui
            .layout_state
            .slideshow
            .as_ref()
            .map(|run| (run.id, run.view_id))
        else {
            // 取り残された tick（止めた直後に届いた等）。タイマーだけ確実に止める。
            Self::kill_timer(state);
            return;
        };

        if !PreviewController::is_active(state) {
            Self::stop(state, StopReason::Silent);
            return;
        }

        let pane_index = state.ui.pane_manager.active_pane_index();
        let active_view_id = state.ui.pane_manager.panes[pane_index].active_tab().view_id;
        if active_view_id != run_view_id {
            Self::stop(state, StopReason::Ended);
            return;
        }

        // 前の送りがまだ進行中（生成中・越境の列挙中・着地待ち）なら重ねない（モジュール doc）。
        // タイマーは周期で鳴り続けるので、次の tick か、終わった側の張り直しで続く。
        if Self::advance_in_progress(state, pane_index) {
            return;
        }

        // 端なら `advance` 側が `PreviewAdvanceController::report_no_more` 経由で止める。
        PreviewAdvanceController::advance_from(
            state,
            crate::presentation::windows::window_state::AdvanceDirection::Next,
            AdvanceOrigin::Slideshow(run_id),
        );
    }

    /// 前の送りがまだ終わっていないか。
    ///
    /// 3 つのどれかが立っている間は「いま映しているもの」が確定していない: プレビューの生成待ち
    /// （`preview_in_flight`）／越境の親の列挙待ち（`preview_advance`）／越境先の一覧の着地待ち
    /// （`pending_advance_landing`。`on_siblings_ready` がナビゲーションを投げてから最初の一覧が
    /// 確定するまで、現在地も一覧も旧フォルダーの末尾のままなので、ここで送ると新しい越境を
    /// 投げ直して先行するナビゲーションを取り消す）。
    fn advance_in_progress(state: &WindowState, pane_index: usize) -> bool {
        state.ui.layout_state.preview_in_flight.is_some()
            || state.ui.layout_state.preview_advance.is_some()
            // 解決が済んでも、IPreviewHandler の生成はワーカーで続いている（#1363）。
            || super::PreviewController::awaiting_handler(state)
            || state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .pending_advance_landing
                .is_some()
    }

    /// [`PreviewController::update_for_selection`] の合流点と、内容が実際に映った
    /// `PreviewController::handle_preview_ready` から呼ぶ。走行中ならタイマーを打ち直し、
    /// その時点から間隔を数え直す。
    pub fn on_preview_changed(state: &mut WindowState) {
        if Self::is_running(state) {
            Self::arm_timer(state);
        }
    }

    pub fn is_running(state: &WindowState) -> bool {
        state.ui.layout_state.slideshow.is_some()
    }

    fn arm_timer(state: &WindowState) {
        use windows::Win32::UI::WindowsAndMessaging::SetTimer;

        let Some(hwnd) = state.ui.main_window else {
            return;
        };
        let Some(run) = state.ui.layout_state.slideshow.as_ref() else {
            return;
        };
        // SAFETY: 有効な主窓ハンドルへ、既知のタイマー ID を張るだけ。
        unsafe {
            let _ = SetTimer(Some(hwnd), SLIDESHOW_TIMER_ID, run.interval_ms, None);
        }
    }

    fn kill_timer(state: &WindowState) {
        use windows::Win32::UI::WindowsAndMessaging::KillTimer;

        let Some(hwnd) = state.ui.main_window else {
            return;
        };
        // SAFETY: `arm_timer` と同じ。
        unsafe {
            let _ = KillTimer(Some(hwnd), SLIDESHOW_TIMER_ID);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item,
    };

    fn state_with_items(
        items: Vec<crate::domain::file_system::FileItem>,
        target: &str,
    ) -> WindowState {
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

    /// `toggle` が走行を始め、`on_tick` が送りの動詞（`advance`）を叩いて次のファイルへ進むこと。
    ///
    /// **`SlideshowController` が独自に送り先を計算していると壊れる**（そもそも計算する分岐が
    /// 無いことを、この 1 本でしか確かめられない——「叩くだけ」を保証する唯一のテスト）。
    #[test]
    fn starting_arms_a_run_and_a_tick_advances_to_the_next_file() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );

        SlideshowController::toggle(&mut state);
        assert!(
            state.ui.layout_state.slideshow.is_some(),
            "開始でスライドショーが走り出すこと"
        );

        SlideshowController::on_tick(&mut state);

        assert_eq!(
            focused_index(&state),
            Some(1),
            "tick が次のファイルへカーソルを進めること"
        );
    }

    /// 2 回目の `toggle` で止まること。
    ///
    /// **`toggle` が「常に開始する」実装だと落ちる**（2 回目も `Some` のままになる）。
    #[test]
    fn toggling_again_stops_the_run() {
        let mut state = state_with_items(vec![mk_item("first.txt")], "first.txt");

        SlideshowController::toggle(&mut state);
        assert!(state.ui.layout_state.slideshow.is_some());

        SlideshowController::toggle(&mut state);

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "2 回目のトグルで止まること"
        );
    }

    /// プレビューが非表示なら開始しないこと。
    ///
    /// **`PreviewController::is_active` の関門を欠くと落ちる**（非表示のまま走り出す）。
    #[test]
    fn starting_with_the_preview_hidden_does_not_arm() {
        let mut state = state_with_items(vec![mk_item("first.txt")], "first.txt");
        state.ui.layout_state.preview_visible = false;

        SlideshowController::toggle(&mut state);

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "プレビュー非表示では走り出さないこと"
        );
    }

    /// 末尾のファイルで tick すると、端で走行を終えること。カーソルは動かない
    /// （`config_repository` が無い＝越境オフの `advance` と同じ挙動）。
    ///
    /// **`on_tick` が端の通知（`PreviewAdvanceController::report_no_more`）と連動していないと
    /// 落ちる**（走行が `Some` のまま残る）。
    #[test]
    fn a_tick_at_the_last_file_ends_the_run() {
        let mut state = state_with_items(vec![mk_item("only.txt")], "only.txt");
        SlideshowController::toggle(&mut state);
        assert!(state.ui.layout_state.slideshow.is_some());

        SlideshowController::on_tick(&mut state);

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "端に達したら走行を終えること"
        );
        assert_eq!(focused_index(&state), Some(0), "カーソルは動かないこと");
    }

    /// 開始後にプレビューを閉じてから tick すると、走行を終えること。
    ///
    /// **`on_tick` 冒頭の `is_active` チェックを欠くと落ちる**（閉じたまま `advance` を叩き続ける）。
    #[test]
    fn a_tick_after_the_preview_was_closed_ends_the_run() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        assert!(state.ui.layout_state.slideshow.is_some());
        state.ui.layout_state.preview_visible = false;

        SlideshowController::on_tick(&mut state);

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "閉じた後の tick で走行を終えること"
        );
        assert_eq!(focused_index(&state), Some(0), "カーソルは動かないこと");
    }

    /// 開始後に別のタブ（`view_id` が違う）がアクティブになってから tick すると、走行を終える
    /// こと。カーソルは動かない。
    ///
    /// **`view_id` の照合を欠くと落ちる**（別タブのカーソルが勝手に動く）。
    #[test]
    fn a_tick_on_a_different_tab_ends_the_run() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        assert!(state.ui.layout_state.slideshow.is_some());
        // 別タブへ切り替わったのと同じ状況を、控えの view_id をずらして作る（`pane_test_support`
        // にはモックの一覧を保ったままタブを追加する手段が無いため、契約どおり照合だけを測る）。
        state.ui.layout_state.slideshow.as_mut().unwrap().view_id = ViewId(u64::MAX);

        SlideshowController::on_tick(&mut state);

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "別タブへ移っていたら走行を終えること"
        );
        assert_eq!(focused_index(&state), Some(0), "カーソルは動かないこと");
    }

    /// プレビューを閉じたら**その場で**止まること（次の tick を待たない）。
    ///
    /// **`PreviewController::toggle` の OFF 分岐から `stop` を呼ばないと落ちる**——閉じても
    /// `slideshow` が `Some` のまま残り、間隔が長いときに開き直しただけで元のタイマーが生きた
    /// まま勝手に再開する（PR#2077 レビュー P2）。
    #[test]
    fn closing_the_preview_stops_the_run_immediately() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        assert!(state.ui.layout_state.slideshow.is_some());

        PreviewController::toggle(&mut state, windows::Win32::Foundation::HWND::default());

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "閉じた時点で走行が消えること（tick を待たない）"
        );
    }

    /// プレビューの生成がまだ終わっていない間の tick は送らないこと。
    ///
    /// **`advance_in_progress` の `preview_in_flight` を外すと落ちる**——遅い FS では内容が
    /// 一度も映らないまま次の tick が旧ジョブを捨て、「読み込み中」だけを見せてファイルを
    /// 飛ばし続ける（PR#2077 レビュー P2）。
    #[test]
    fn a_tick_while_the_preview_is_still_loading_does_not_advance() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        state.ui.layout_state.preview_in_flight =
            Some(crate::application::job_manager::JobId::from_raw(41));

        SlideshowController::on_tick(&mut state);

        assert_eq!(focused_index(&state), Some(0), "生成中は送らないこと");
        assert!(
            state.ui.layout_state.slideshow.is_some(),
            "走行は続いていること（止めるのではなく待つ）"
        );
    }

    /// 越境の親の列挙を待っている間の tick は送らないこと。
    ///
    /// **`advance_in_progress` の `preview_advance` を外すと落ちる**。
    #[test]
    fn a_tick_while_a_crossing_is_pending_does_not_advance() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        let origin = AdvanceOrigin::Slideshow(current_run(&state));
        state.ui.layout_state.preview_advance = Some(pending_crossing(&state, origin));

        SlideshowController::on_tick(&mut state);

        assert_eq!(focused_index(&state), Some(0), "列挙待ちの間は送らないこと");
        assert!(state.ui.layout_state.slideshow.is_some());
    }

    /// 越境先の一覧の着地を待っている間の tick は送らないこと。
    ///
    /// **`advance_in_progress` の `pending_advance_landing` を外すと落ちる**——ナビゲーションを
    /// 投げてから最初の一覧が確定するまで現在地も一覧も旧フォルダーの末尾のままなので、ここで
    /// 送ると同じ隣への越境を投げ直して先行するナビゲーションを取り消す（PR#2077 レビュー P2）。
    #[test]
    fn a_tick_while_landing_in_the_next_folder_does_not_advance() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_advance_landing = Some(super::super::tab::PendingAdvanceLanding {
            job: crate::application::job_manager::JobId::from_raw(42),
            landing: super::super::AdvanceLanding::FirstFile,
            origin: AdvanceOrigin::Slideshow(current_run(&state)),
        });

        SlideshowController::on_tick(&mut state);

        assert_eq!(focused_index(&state), Some(0), "着地待ちの間は送らないこと");
        assert!(state.ui.layout_state.slideshow.is_some());
    }

    /// 止めたとき、この走行の tick が起こした越境の待ちは捨て、利用者が手で起こした越境の待ちは
    /// 残すこと。
    ///
    /// **`stop` の `preview_advance` の掃除を外すと前半が落ちる**——親の列挙中に止めたのに、
    /// 届いた結果が「停止しました」の後で隣のフォルダーへ連れて行く。**出所を見ずに無条件で
    /// 捨てると後半が落ちる**（PR#2077 レビュー P2）。
    #[test]
    fn stopping_drops_the_crossing_the_run_started_but_keeps_a_manual_one() {
        let mut state = state_with_items(vec![mk_item("only.txt")], "only.txt");

        SlideshowController::toggle(&mut state);
        let origin = AdvanceOrigin::Slideshow(current_run(&state));
        state.ui.layout_state.preview_advance = Some(pending_crossing(&state, origin));
        SlideshowController::stop(&mut state, StopReason::User);
        assert!(
            state.ui.layout_state.preview_advance.is_none(),
            "走行が起こした越境の待ちは走行ごと捨てること"
        );

        SlideshowController::toggle(&mut state);
        state.ui.layout_state.preview_advance = Some(pending_crossing(&state, AdvanceOrigin::User));
        SlideshowController::stop(&mut state, StopReason::User);
        assert!(
            state.ui.layout_state.preview_advance.is_some(),
            "利用者が手で起こした越境の待ちは残すこと"
        );
    }

    fn current_run(state: &WindowState) -> SlideshowRunId {
        state
            .ui
            .layout_state
            .slideshow
            .as_ref()
            .expect("走行中である前提")
            .id
    }

    /// 開始のたびに走行の識別子が進むこと（前の走行の非同期完了を今の走行と取り違えない
    /// ための前提。`stop_run` の照合はこれに乗る）。
    #[test]
    fn each_start_gets_a_fresh_run_id() {
        let mut state = state_with_items(vec![mk_item("only.txt")], "only.txt");

        SlideshowController::toggle(&mut state);
        let first = current_run(&state);
        SlideshowController::toggle(&mut state);
        SlideshowController::toggle(&mut state);
        let second = current_run(&state);

        assert_ne!(first, second, "始め直した走行は別の識別子を持つこと");
        assert!(
            !SlideshowController::stop_run(&mut state, first, StopReason::Silent),
            "前の走行の識別子では今の走行を止められないこと"
        );
        assert!(state.ui.layout_state.slideshow.is_some());
        assert!(SlideshowController::stop_run(
            &mut state,
            second,
            StopReason::Silent
        ));
        assert!(state.ui.layout_state.slideshow.is_none());
    }

    /// 越境の待ちを組む（`on_siblings_ready` の照合が通る形。ここでは tick が送らないこと・
    /// `stop` が捨てることだけを見るので、親や起点の値は照合に使われない）。
    fn pending_crossing(
        state: &WindowState,
        origin: AdvanceOrigin,
    ) -> super::super::layout_state::PendingAdvance {
        super::super::layout_state::PendingAdvance {
            job_id: crate::application::job_manager::JobId::from_raw(43),
            view_id: state.ui.pane_manager.panes[0].active_tab().view_id,
            dir: super::super::AdvanceDirection::Next,
            origin,
            parent: crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\"),
            ),
            from_folder_name: "a".to_string(),
            generation: state.ui.layout_state.preview_generation,
        }
    }

    /// 走行が無いまま tick しても何も起きないこと（取り残された tick）。
    ///
    /// **`on_tick` が `slideshow` の有無を見ずに `advance` を叩くと落ちる**
    /// （カーソルが動いてしまう）。
    #[test]
    fn a_stale_tick_without_a_run_moves_nothing() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "前提: 走行していない"
        );

        SlideshowController::on_tick(&mut state);

        assert_eq!(focused_index(&state), Some(0), "カーソルは動かないこと");
    }
}
