use super::WindowState;
use super::pane_controller::PaneController;
use super::tab::{PendingDriveFallback, PendingSelection, SeedOrigin, SelectionRestore, TabSeed};
use super::{DirWatcherController, DirectoryListingController};
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::itemviews::item_list_view::ViewPlaceholder;
use crate::presentation::panels::PanelHost;
use windows::Win32::Foundation::HWND;

pub struct NavigationController;

/// `dispatch_prepared` が要求を投入する代わりに迂回すると決めたときの行き先（#1395）。
enum PreparedDispatch {
    /// そのまま投入する（ロック無し、または Replace/Settle）。
    Normal(crate::application::navigator::NavigationRequest),
    /// ロック中タブから逃がす。`seed` は履歴を持ち越す Back/Forward/Jump のときだけ `Some`。
    Diverted {
        path: VirtualPath,
        target_name: Option<String>,
        seed: Option<TabSeed>,
    },
}

impl NavigationController {
    pub fn go_up(
        state: &mut WindowState,
        pane_index: usize,
    ) -> Result<Vec<crate::domain::FileItem>, AppError> {
        PaneController::with_pane_mut(state, pane_index, |pane| {
            pane.active_tab_mut().navigator.go_up()
        })
    }

    pub fn set_path(
        state: &mut WindowState,
        pane_index: usize,
        path: VirtualPath,
    ) -> Result<Vec<crate::domain::FileItem>, AppError> {
        PaneController::with_pane_mut(state, pane_index, |pane| {
            pane.active_tab_mut().navigator.set_path(path)
        })
    }

    pub fn get_focused_item(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<crate::domain::FileItem> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let lv = pane.active_tab().list_view.as_ref()?;
        let index = lv.get_focused_item_index()?;
        lv.item_at(index as usize)
    }

    pub fn refresh_active_pane(
        state: &mut WindowState,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        NavigationController::refresh_pane(
            state,
            state.ui.pane_manager.active_pane_index(),
            target_name,
        )
    }

    pub fn refresh_all_panes(state: &mut WindowState) -> Result<(), windows::core::Error> {
        for i in 0..state.ui.pane_manager.panes.len() {
            NavigationController::refresh_pane(state, i, None)?;
        }
        Ok(())
    }

    /// アクティブペインでフォーカス中のディレクトリ項目を、ピン留め/登録フォルダー管理が
    /// 保存・照合に使う正規 URL として返す（#657 レビュー）。
    ///
    /// 導出そのものは
    /// [`item_canonical_url`](crate::application::navigator::item_canonical_url) に閉じている
    /// （合成一覧・フラット ID のクラウド・セクション見出しの扱いはそちらの doc を参照）。
    /// ここが足すのは「アクティブペインのフォーカス項目」という取り出しと、**ディレクトリに
    /// 限る**という絞り込みだけ。フォーカスが無い・項目がディレクトリでない場合は `None`。
    pub fn focused_dir_canonical_url(state: &WindowState, pane_index: usize) -> Option<String> {
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        let lv = tab.list_view.as_ref()?;
        let index = lv.get_focused_item_index()?;
        if index < 0 {
            return None;
        }
        let item = lv.item_at(index as usize)?;
        if item.file_type != crate::domain::FileType::Directory {
            return None;
        }
        let current = state.ui.pane_manager.panes[pane_index].get_current_path();
        crate::application::navigator::item_canonical_url(current, &item)
    }

    /// パス指定での非同期ナビゲーション（フォルダーを開く / アドレスバー Enter / メニュー Open 等）。
    /// `prepare_set_path` で FS 解決まで行い、列挙を Concurrent レーンに投入する。
    /// 失敗時はエラーダイアログを表示する。`target_name` は完了後にフォーカスする項目名で、
    /// `Some(String::new())` なら先頭を選択する。
    ///
    /// **ロック中タブ（#1395）の遷移はここで迂回する。** アクティブタブがロック中なら、その場を
    /// 動かさず [`open_diverted_tab`](Self::open_diverted_tab) で移動先を新規タブへ開く（TC 方式）。
    /// システム由来の退避（消えたフォルダーの祖先・FS 無効化でホーム・書庫エンコーディング掃き
    /// 出し・パスワード入力後の再遷移）は利用者がその場で起こした移動ではないので、代わりに
    /// [`navigate_to_path_as_fallback`](Self::navigate_to_path_as_fallback) を呼ぶこと。
    pub fn navigate_to_path(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
    ) {
        if !NavigationController::active_tab_locked(state, pane_index) {
            NavigationController::navigate_to_path_as_fallback(
                state,
                window,
                pane_index,
                path,
                target_name,
            );
            return;
        }
        // 迂回するかを決める前に、**ロック中のタブを基準に**要求を組む。入力はそのタブから見た
        // 表記（`\Windows` のようなルート相対はそのタブのドライブで補う）で、解決できない行き先
        // （開けないごみ箱の項目・解決できない FS）はここでエラーにして何も開かない——生の入力を
        // 新規タブへ渡すと、補う基準が新規タブ自身になり、失敗しても開けないタブが 1 枚残る。
        // `prepare_set_path` は navigator を変更しないので、迂回してもロック中のタブは動かない。
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_set_path(path)
        };
        let mut req = match result {
            Ok(req) => req,
            Err(e) => {
                NavigationController::show_navigation_error(window, &e);
                return;
            }
        };
        req.target_name = target_name;
        // 行き先が今いる場所そのもの（パンくずの現在セグメント・今のドライブのボタン等）なら
        // 迂回しない。現在地は動かないので守るものが無く、逃がすと同じ場所のタブが増えるだけ。
        let here = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .is_some_and(|pane| pane.active_tab().navigator.get_current_path() == &req.path);
        if here {
            NavigationController::request_navigation(state, pane_index, req);
            return;
        }
        unsafe {
            NavigationController::open_diverted_tab(
                state,
                window,
                pane_index,
                req.path,
                req.target_name,
                None,
            );
        }
    }

    /// [`navigate_to_path`](Self::navigate_to_path) の本体。**ロック（#1395）を見ずに必ずその場で
    /// 移動する。**
    ///
    /// 呼んでよいのは、消えたフォルダーの祖先へのフォールバック（#552）・無効化された FS からの
    /// ホームへの退避・書庫のファイル名エンコーディング掃き出し・暗号化書庫のパスワード入力後の
    /// 再遷移など、**利用者が起こしたのではないシステム由来の退避専用**。ロック中のタブでも
    /// 現在地を動かす——動かさないと、存在しない場所や無効化された FS に居座ることになる。
    pub fn navigate_to_path_as_fallback(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
    ) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_set_path(path)
        };
        match result {
            Ok(mut req) => {
                req.target_name = target_name;
                NavigationController::request_navigation(state, pane_index, req);
            }
            Err(e) => NavigationController::show_navigation_error(window, &e),
        }
    }

    /// `pane_index` のアクティブタブがロック中（#1395）か。
    fn active_tab_locked(state: &WindowState, pane_index: usize) -> bool {
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .is_some_and(|pane| pane.active_tab().attrs.locked)
    }

    /// ロック中タブから逃がした遷移（#1395）を新規タブで開く。開いた後、`pane_index` が元の
    /// アクティブペインでなければアクティブペインとフォーカスを元へ戻す。
    ///
    /// **戻す必要がある理由**: `open_path_in_new_tab` は開いたペインを無条件でアクティブにする。
    /// 反対ペイン同期（`sync_pane_path` / `open_path_in_other_pane` / `swap_pane_paths` /
    /// `cycle_drive`）が反対ペインのロック中タブへ当たったとき、それを素通りさせると操作対象
    /// でないペインへアクティブが入れ替わってしまう。
    ///
    /// # Safety
    /// `open_path_in_new_tab` を呼ぶため。
    unsafe fn open_diverted_tab(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
        seed: Option<TabSeed>,
    ) {
        let original_active_pane = state.ui.pane_manager.active_pane_index();
        unsafe {
            NavigationController::open_path_in_new_tab(
                state,
                window,
                pane_index,
                path,
                target_name,
                seed,
            );
        }
        if pane_index != original_active_pane {
            state
                .ui
                .pane_manager
                .set_active_pane_index(original_active_pane);
            super::LayoutController::focus_content_view(state, original_active_pane);
            PanelHost::url_changed(state, window);
        }
    }

    /// 2 ペインのパスを同期する（#869、あふw の `O` / `Shift+O` 相当）。
    ///
    /// `to_other` が `true` なら逆ペインをアクティブペインのパスへ、`false` ならアクティブペインを
    /// 逆ペインのパスへ合わせる。遷移は [`navigate_to_path`](Self::navigate_to_path) 経由の通常
    /// ナビゲーション（`NavKind::Push`）なので、同期先ペインの履歴に積まれ、監視の張り替えも
    /// 列挙完了時に自動で行われる。フォーカスとアクティブペインは動かさない（同期は表示位置を
    /// 合わせるだけで、操作対象のペインを変えない）。
    ///
    /// 単一ペイン表示では同期先が無いため、警告トーストを出して何もしない。既に同じパスを開いて
    /// いる場合も何もしない（同一パスの履歴を積まない）。
    pub fn sync_pane_path(state: &mut WindowState, window: HWND, to_other: bool) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_index = state.ui.pane_manager.active_pane_index();
        if state.ui.pane_manager.panes.len() < 2 {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-pane-sync-needs-dual"
                )));
            }
            return;
        }
        let other_index = if active_index == 0 { 1 } else { 0 };
        let (source_index, dest_index) = if to_other {
            (active_index, other_index)
        } else {
            (other_index, active_index)
        };

        let source_path = state.ui.pane_manager.panes[source_index]
            .get_current_path()
            .clone();
        if state.ui.pane_manager.panes[dest_index].get_current_path() == &source_path {
            // 継続的パス同期（#1432）のオン中なら、既に同じ場所でも基準を取り直す——相対の対応
            // から絶対同期へ戻したいときの操作になる。動かす場合の取り直しは完了時
            // （`NavSyncJobOrigin::PaneCommand`）。
            NavigationController::rebase_nav_sync_to_current(state);
            return;
        }

        NavigationController::navigate_pane_marked(state, window, dest_index, source_path);
    }

    /// 継続的パス同期（#1432）をトグルする。
    ///
    /// オンにすると、その時点の両ペインの場所を基準点（[`NavSyncBase`]）として控える。
    /// 追従そのもの（列挙完了時の反対側ペインへの遷移）はここでは行わない。
    /// 単一ペイン表示では相手が居ないため、オンにはせず警告トーストを出す。**オフにするのは
    /// ペインの枚数に関わらず通す**——単一ペインへ畳む経路のどれかが切り忘れたとき、利用者が
    /// 自分で切れなくなるのを防ぐ。
    ///
    /// `window` は他のコマンドの腕と形をそろえるために受けている（今は使わない）。
    ///
    /// [`NavSyncBase`]: crate::application::nav_sync::NavSyncBase
    pub fn toggle_nav_sync(state: &mut WindowState, _window: HWND) {
        use crate::application::nav_sync::NavSyncBase;
        use crate::presentation::components::toast_notification::ToastOptions;

        if state.ui.nav_sync.is_none() && state.ui.pane_manager.panes.len() < 2 {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-nav-sync-needs-dual"
                )));
            }
            return;
        }
        let turned_on = if state.ui.nav_sync.is_some() {
            state.ui.nav_sync = None;
            false
        } else {
            let panes = &state.ui.pane_manager.panes;
            state.ui.nav_sync = Some(NavSyncBase::new(
                panes[0].get_current_path().clone(),
                panes[1].get_current_path().clone(),
            ));
            true
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            let message = if turned_on {
                crate::fl!("toast-nav-sync-on")
            } else {
                crate::fl!("toast-nav-sync-off")
            };
            toast.show(ToastOptions::info(message));
        }
        super::StatusUiController::update_status_info(state);
    }

    /// 継続的パス同期（#1432）を切る。トーストは出さない。単一ペインへ切り替えるなど、
    /// 相手のペインが無くなる経路から呼ぶ。ステータスバーの更新は呼び出し側に任せる。
    pub fn disable_nav_sync(state: &mut WindowState) {
        state.ui.nav_sync = None;
    }

    /// 継続的パス同期（#1432）の追従。`pane_idx` / `tab_idx` のタブで列挙が成功して場所が
    /// 確定したときに、[`DirectoryListingController::handle_list_dir_complete`] から呼ぶ。
    ///
    /// ここは全ナビゲーション（Push / Back / Forward / Jump / Settle / Replace）の完了の合流点
    /// なので、起点にするかは [`decide_follow`] で絞る——アクティブタブの、利用者が起こした移動
    /// だけ。このモードが投入した列挙の完了（`Tab::nav_sync_job`）は起点にしない——追従させた
    /// 側の完了を起点にすると、素早く移動を重ねたときに遅れて届いた完了が元のペインを引き戻す。
    /// ペイン間コマンドの完了では、代わりに両ペインの実際の場所を新しい基準点にする。
    ///
    /// システム由来の退避（消えたフォルダーの祖先・FS 無効化でホームへ等）も Push として届き、
    /// 追従の起点になる。退避した側の場所に反対側を合わせ続けるのがこのモードの約束だから。
    ///
    /// 反対側で利用者が起こした移動が列挙中なら、追従がそれを取り消して上書きする（同じタブへの
    /// 新しい遷移は前の列挙を止める）。
    ///
    /// 反対側がロック中なら動かさない。`navigate_to_path` の迂回（新規タブ）に任せると、移動の
    /// たびに反対ペインのタブが増える。存在確認はここでしない（`Path::exists` は SMB で UI を
    /// 止める）——無ければ列挙が失敗し、`handle_list_dir_complete` の `Err` 腕が知らせる。
    ///
    /// [`decide_follow`]: crate::application::nav_sync::decide_follow
    pub fn follow_nav_sync(
        state: &mut WindowState,
        window: HWND,
        pane_idx: usize,
        tab_idx: usize,
        job_id: crate::application::job_manager::JobId,
        kind: crate::application::navigator::NavKind,
    ) {
        use crate::application::nav_sync::{FollowTarget, decide_follow, follow_target};
        use crate::presentation::components::toast_notification::ToastOptions;

        // 印はモードの有無に関わらずここで消費する（オフの間に届いた完了で残さない）。
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_idx) else {
            return;
        };
        let is_active_tab = tab_idx == pane.active_tab_index();
        let Some(tab) = pane.tabs.get_mut(tab_idx) else {
            return;
        };
        let mark = tab.nav_sync_job.take_if(|mark| mark.job == job_id);
        let is_follow_job = mark.is_some();
        if mark.is_some_and(|mark| mark.origin == super::tab::NavSyncJobOrigin::PaneCommand) {
            NavigationController::rebase_nav_sync_to_current(state);
        }
        if state.ui.nav_sync.is_none()
            || state.ui.pane_manager.panes.len() < 2
            || !decide_follow(is_active_tab, kind, is_follow_job)
        {
            return;
        }
        let dest_idx = if pane_idx == 0 { 1 } else { 0 };
        let target = {
            let panes = &state.ui.pane_manager.panes;
            let Some(base) = &state.ui.nav_sync else {
                return;
            };
            follow_target(
                base,
                pane_idx,
                panes[pane_idx].get_current_path(),
                panes[dest_idx].get_current_path(),
            )
        };
        let warn = |state: &mut WindowState, message: String| {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(message));
            }
        };
        // 「追従しなかった」の知らせは、追従できるまで 1 回だけ（立っていたら黙る）。
        let first_block = |state: &mut WindowState| {
            state
                .ui
                .nav_sync
                .as_mut()
                .is_some_and(|base| !std::mem::replace(&mut base.blocked_notified, true))
        };
        match target {
            FollowTarget::AlreadyThere => {
                // 現在地が行き先と同じでも、前の追従がまだ別の場所へ向かっていることがある
                // （入ってすぐ戻った）。残すと後から確定して対応がずれ、その完了は印のせいで
                // 追従し直しもしない。
                NavigationController::cancel_pending_follow(state, dest_idx);
                if let Some(base) = &mut state.ui.nav_sync {
                    base.blocked_notified = false;
                }
            }
            FollowTarget::Unreachable => {
                // 反対側は「元の場所に残る」——向かっている途中の追従もそこで止める。
                NavigationController::cancel_pending_follow(state, dest_idx);
                if first_block(state) {
                    warn(state, crate::fl!("toast-nav-sync-unreachable"));
                }
            }
            FollowTarget::Navigate(path) => {
                if NavigationController::active_tab_locked(state, dest_idx) {
                    NavigationController::cancel_pending_follow(state, dest_idx);
                    if first_block(state) {
                        warn(state, crate::fl!("toast-nav-sync-locked"));
                    }
                    return;
                }
                if let Some(base) = &mut state.ui.nav_sync {
                    base.blocked_notified = false;
                }
                let before = NavigationController::active_listing_job(state, dest_idx);
                NavigationController::navigate_to_path_as_fallback(
                    state,
                    window,
                    dest_idx,
                    path,
                    Some(String::new()),
                );
                NavigationController::mark_nav_sync_job(
                    state,
                    dest_idx,
                    before,
                    super::tab::NavSyncJobOrigin::Follow,
                );
            }
        }
    }

    /// 継続的パス同期（#1432）の基準点を、両ペインの**今の場所**で取り直す。オフなら何もしない。
    ///
    /// 同期・交換・「もう一方のペインで開く」は利用者が両ペインの対応を明示的に作り直す操作
    /// なので、その結果を以後の基準にする（例えば `O` の後は両ペインが同じ場所＝絶対同期）。
    /// 命じた場所でなく実際の場所で取るのは、遷移が失敗して辿り着かなかった場所を基準にしない
    /// ため——呼ぶのは遷移の完了時（成否を問わない）か、動かさずに済んだときだけ。
    pub(super) fn rebase_nav_sync_to_current(state: &mut WindowState) {
        let panes = &state.ui.pane_manager.panes;
        if panes.len() < 2 {
            return;
        }
        let (left, right) = (
            panes[0].get_current_path().clone(),
            panes[1].get_current_path().clone(),
        );
        if let Some(base) = &mut state.ui.nav_sync {
            *base = crate::application::nav_sync::NavSyncBase::new(left, right);
        }
    }

    /// `pane_index` のアクティブタブで、継続的パス同期（#1432）の追従がまだ確定していなければ
    /// 取り消す。新しい遷移を投げない分岐（反対側が既に行き先にいる・行き先を決められない・
    /// ロック中）から呼ぶ——遷移を投げる分岐では、投入そのものが前の列挙を止める。
    ///
    /// 取り消すのは**追従の印が付いた、まだ表示へ確定していない**列挙だけ。利用者が反対側で
    /// 起こした移動は止めない。初回バッチで確定済み（`streaming_listing`）なら現在地はもう
    /// 行き先側にあり、ここへは来ない（来ても途中まで描いた一覧を壊さないよう触らない）。
    /// 後始末は `request_navigation` が旧ジョブを止めるときと同じで、表示は確定済みの場所の
    /// ものへ戻す（「読み込み中」のまま残さない）。
    fn cancel_pending_follow(state: &mut WindowState, pane_index: usize) {
        use super::tab::NavSyncJobOrigin;

        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let tab = pane.active_tab_mut();
        let Some(job) = tab.in_flight_listing else {
            return;
        };
        let pending_follow = tab
            .nav_sync_job
            .is_some_and(|mark| mark.job == job && mark.origin == NavSyncJobOrigin::Follow);
        if !pending_follow || tab.streaming_listing == Some(job) {
            return;
        }
        tab.in_flight_listing = None;
        tab.nav_sync_job = None;
        if let Some(lv) = &tab.list_view {
            lv.set_placeholder(super::directory_listing_controller::placeholder_for_displayed(tab));
        }
        pane.sync_tab_loading();
        if let Some(jm) = state.services.job_manager.as_ref() {
            jm.request_cancel(job);
        }
    }

    /// `pane_index` のアクティブタブで走っている列挙ジョブ。
    fn active_listing_job(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<crate::application::job_manager::JobId> {
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.active_tab().in_flight_listing)
    }

    /// 直前に投入した列挙ジョブを、継続的パス同期（#1432）の起点にしない印として控える。
    /// 投入されなかった（FS の解決に失敗した等で `before` から変わらない）なら付けない——
    /// 付けると、たまたま走っていた別の列挙（利用者の移動）を伏せてしまう。オフなら付けない。
    fn mark_nav_sync_job(
        state: &mut WindowState,
        pane_index: usize,
        before: Option<crate::application::job_manager::JobId>,
        origin: super::tab::NavSyncJobOrigin,
    ) {
        if state.ui.nav_sync.is_none() {
            return;
        }
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let tab = pane.active_tab_mut();
        if let Some(job) = tab.in_flight_listing
            && tab.in_flight_listing != before
        {
            tab.nav_sync_job = Some(super::tab::NavSyncJob { job, origin });
        }
    }

    /// ペイン間コマンド（同期・交換・もう一方で開く）の遷移。継続的パス同期（#1432）の
    /// オン中なら、その完了を追従の起点にせず、完了時に基準点を取り直す印を付ける。
    fn navigate_pane_marked(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
    ) {
        let before = NavigationController::active_listing_job(state, pane_index);
        NavigationController::navigate_to_path(
            state,
            window,
            pane_index,
            path,
            Some(String::new()),
        );
        NavigationController::mark_nav_sync_job(
            state,
            pane_index,
            before,
            super::tab::NavSyncJobOrigin::PaneCommand,
        );
    }

    /// 指定したフォルダーを**もう一方のペイン**で開く（#1714 / #1496）。
    ///
    /// アクティブペインのパスを写す [`sync_pane_path`](Self::sync_pane_path) と違い、**対象を
    /// 呼び出し側が渡す**。現在地に依らない場所（パンくずの祖先セグメント・一覧やツリーの選択）を
    /// 逆ペインへ送る操作がこれまで無かったため、その 1 か所として置く。パンくずセグメントの
    /// 右クリック（#1714）・一覧 / ツリーの右クリックとコマンド `open-in-other-pane`（#1496）は
    /// すべてここへ合流する。
    ///
    /// **単一ペイン表示なら 2 ペインにしてから開く**（#1496）。#1714 の初版は同期（#869）・
    /// 交換（#1393）に倣って警告トーストで止めていたが、あれらは**逆ペインの中身を材料に取る**
    /// ので相手が要る。こちらは対象を呼び出し側が渡しており、足りないのは器だけなので作れる。
    /// 右クリックから辿り着いた利用者に「先に `2` を押せ」と言って終わるのは行き止まりで、
    /// Files の "Open in new pane" もペインを作る。つまり**「新しいペインで開く」と「反対ペインで
    /// 開く」は同じ 1 つの操作**——ペインは 2 枚が上限なので、行き先は常に「もう一方」しかない。
    ///
    /// 逆ペインが既に同じ場所を開いていれば何もしない——結果は求められたとおりなのに、履歴だけが
    /// 伸びるため。
    ///
    /// **フォーカスとアクティブペインは動かさない。** 同期・交換と同じ規約で、逆ペインの表示が
    /// 変わるだけ。手元が飛ばないので、そのまま続けて別のフォルダーを送れる。2 ペイン化を伴う
    /// 場合も同じで、[`LayoutController::set_pane_mode`] は `dual = true` ではフォーカスへ触らない。
    ///
    /// [`LayoutController::set_pane_mode`]:
    ///     crate::presentation::windows::window_state::LayoutController::set_pane_mode
    pub fn open_path_in_other_pane(state: &mut WindowState, window: HWND, path: VirtualPath) {
        use crate::presentation::windows::window_state::LayoutController;

        if state.ui.pane_manager.panes.len() < 2 {
            LayoutController::set_pane_mode(state, window, true);
            // 器を作れなかった（ビューの生成失敗など）ときは、開き先が無いので黙って諦める。
            // `set_dual_mode` は失敗をエラーでは返さず、ペインが増えないという形で表す。
            if state.ui.pane_manager.panes.len() < 2 {
                return;
            }
        }
        let other_index = if state.ui.pane_manager.active_pane_index() == 0 {
            1
        } else {
            0
        };
        if state.ui.pane_manager.panes[other_index].get_current_path() == &path {
            // 継続的パス同期（#1432）のオン中なら、送った結果の対応（手元の現在地 ⇔ 送った場所）
            // を新しい基準にする。動かす場合は完了時に取り直す（`NavSyncJobOrigin::PaneCommand`）。
            NavigationController::rebase_nav_sync_to_current(state);
            return;
        }
        NavigationController::navigate_pane_marked(state, window, other_index, path);
    }

    /// 2 ペインの表示内容を交換する（#1393、Total Commander の `cm_Exchange` 相当）。
    ///
    /// 片方向に合わせる [`sync_pane_path`](Self::sync_pane_path) と違い、両ペインが**互いのパス
    /// へ**移動する。遷移はどちらも通常のナビゲーション（`NavKind::Push`）なので、両ペインの
    /// 履歴に積まれ、監視の張り替えは列挙完了時に自動で行われる。同期と同じく**フォーカスと
    /// アクティブペインは動かさない**（左右の表示内容だけが入れ替わり、操作対象のペインは
    /// そのまま）。交換するのは各ペインの**アクティブタブのパスだけ**で、タブ構成は動かない。
    ///
    /// 単一ペイン表示では交換相手が無いため、警告トーストを出して何もしない。両ペインが同じ
    /// パスを開いている場合も何もしない（交換しても見た目が変わらず、履歴だけが伸びるため）。
    ///
    /// 2 本のナビゲーションは独立に解決されるので、片側の FS 解決が失敗するとその側だけが
    /// 元のパスに残る（エラーダイアログは失敗した側の分だけ出る）。転送のような巻き戻しは
    /// 行わない——表示位置の移動でしかなく、利用者がそのまま操作を続けられるため。
    pub fn swap_pane_paths(state: &mut WindowState, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_index = state.ui.pane_manager.active_pane_index();
        if state.ui.pane_manager.panes.len() < 2 {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-pane-swap-needs-dual"
                )));
            }
            return;
        }
        let other_index = if active_index == 0 { 1 } else { 0 };

        // **両方のパスを先に取り出してから**渡す。今の `prepare_set_path` はカレントを
        // 書き換えず、確定は列挙の初回バッチ到着時（#557）なので 1 本目の直後に読み直しても
        // 旧パスが返るが、それは非同期の確定タイミングに寄りかかった書き方になる。交換は
        // 2 つのパスを 1 組として決めるものなので、以後の状態変化から切り離しておく。
        let active_path = state.ui.pane_manager.panes[active_index]
            .get_current_path()
            .clone();
        let other_path = state.ui.pane_manager.panes[other_index]
            .get_current_path()
            .clone();
        if active_path == other_path {
            return;
        }

        // 継続的パス同期（#1432）の基準は、それぞれの完了時に両ペインの実際の場所で取り直す。
        NavigationController::navigate_pane_marked(state, window, active_index, other_path);
        NavigationController::navigate_pane_marked(state, window, other_index, active_path);
    }

    /// 前後の有効ドライブのルートへ移動する（#1491、あふw の `Ctrl+←` / `Ctrl+→` 相当）。
    ///
    /// 対象は [`FileSystem::list_drives`](crate::domain::file_system::FileSystem::list_drives) が
    /// 返す一覧で、**ドライブバーに並ぶのと同じ集合**（`GetLogicalDrives` の装着済みドライブ
    /// レター）。切断されたネットワークドライブもレターが残っていれば含まれるが、ここでは
    /// 到達性を問い合わせない——未準備ドライブの探査は実測で数十秒 UI を止めるため
    /// （#881 / #1192）。到達できないドライブへ移ると、ドライブバーからクリックしたときと
    /// 同じナビゲーションエラーになる。
    ///
    /// 基点は現在パスのドライブで、判定は**ドライブバーの選択表示と同じ**
    /// `drive_bar::drive_index_for_path`。ホーム / クラウド / セクション見出しなどディスク配下で
    /// ない場所では、**ドライブバーが実際に選択しているドライブ**を基点にする——
    /// `select_drive_from_path` は非ディスクのパスでは選択を変えない（`D:` を見た後にクラウドへ
    /// 移ればハイライトは `D:` のまま）ので、ここで `C:` へ落とすと画面と食い違う。それも引けない
    /// とき（起動直後・取り外し後の古い選択）だけ、ホットプラグ再構築（`refresh_drive_bar_items`）
    /// と同じ `C:` → 先頭の順に落とす。**画面に出ているハイライトと巡回の基点を一致させる**ためで、
    /// 別の規則にすると `D:` が選ばれて見えるのに `Ctrl+→` が `D:` へ行く、といった食い違いが起きる。
    ///
    /// 端は巡回する（末尾の次は先頭）。行き先が現在パスと同じときだけ何もしない（同一パスの
    /// 履歴を積まないため）。ドライブが 1 台しか無い状態で `C:\Windows` から押すと `C:\` へ
    /// 移る——これはドライブバーで現在のドライブを選び直したときと同じ意味論で、明示的な
    /// 指示である以上ドライブルートへ戻す（#972）。
    pub fn cycle_drive(state: &mut WindowState, window: HWND, forward: bool) {
        use crate::presentation::windows::window_state::search_controller::SearchController;

        let Ok(drives) = state.services.file_system.list_drives() else {
            return;
        };

        // ドライブバーが今ハイライトしているドライブ。現在地がディスク配下でないときの基点で、
        // バーが無い構成（ツールバー未生成のテスト等）では `None` になる。
        let selected = state
            .ui
            .ui_components
            .toolbar
            .as_ref()
            .and_then(|tb| tb.get_drive_bar())
            .and_then(|db| db.get_selected_drive());

        let active_index = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_index]
            .get_current_path()
            .clone();
        let Some(target_index) = Self::cycle_drive_target(
            &drives,
            &current.address_bar_path(),
            selected.as_deref(),
            forward,
        ) else {
            return;
        };
        let target = VirtualPath::from_string(&drives[target_index]);
        if target == current {
            return;
        }

        // 検索結果（#482）から押されたときは検索を畳んでから移る。ドライブバーの選択
        // （`control.rs` の `CBN_SELCHANGE`）と同じ順序。
        if state.ui.search_state.is_searching {
            SearchController::end_search(state, window);
        }
        // ドライブの巡回もドライブへの入場（#1350）。行き先は記憶の有無で
        // `navigate_to_drive` が決め直す。
        NavigationController::navigate_to_drive(state, window, active_index, target);
    }

    /// [`cycle_drive`](Self::cycle_drive) の行き先を `drives` 内のインデックスで返す（#1491）。
    ///
    /// `current` は現在パスの表示形（`address_bar_path()`）、`selected` はドライブバーが
    /// 選択中のドライブ文字列。一覧が空なら `None`。
    ///
    /// 巡回の規則そのものだけを持つ純粋関数にしてある——`WindowState` を組まないと動かない形に
    /// すると、ディスク配下でない現在地（ホーム / クラウド / セクション見出し）を起点にした
    /// 場合の基点をテストで押さえられない。そこは `MockFileSystem` が列挙できず、そもそも
    /// ペインをその場所へ寄せられないため。
    pub(crate) fn cycle_drive_target(
        drives: &[String],
        current: &str,
        selected: Option<&str>,
        forward: bool,
    ) -> Option<usize> {
        use crate::presentation::components::drive_bar::drive_index_for_path;

        if drives.is_empty() {
            return None;
        }
        // 基点は「画面に出ているドライブ」に一致させる: 現在パスのドライブ → ドライブバーの
        // 選択（非ディスクのパスでは `select_drive_from_path` が選択を変えないので、ここが
        // ハイライトの実態）→ `C:` → 先頭。最後の 2 段は `refresh_drive_bar_items` が
        // 選択を戻すときと同じ順序。
        let base = drive_index_for_path(drives, current)
            .or_else(|| selected.and_then(|s| drive_index_for_path(drives, s)))
            .or_else(|| drive_index_for_path(drives, "C:\\"))
            .unwrap_or(0);
        Some(if forward {
            (base + 1) % drives.len()
        } else {
            (base + drives.len() - 1) % drives.len()
        })
    }

    /// `path` がドライブ文字で始まる物理パスなら、記憶キーとして使う大文字1文字のドライブ文字を
    /// 返す（#1350）。UNC・`\\?\` 接頭辞・書庫内・クラウド・ホーム・セクション見出し等は
    /// `None`（記憶の対象外）。
    pub(crate) fn drive_memory_key(path: &VirtualPath) -> Option<char> {
        let VirtualPath::Physical(p) = path else {
            return None;
        };
        let mut components = p.components();
        let std::path::Component::Prefix(prefix) = components.next()? else {
            return None;
        };
        let std::path::Prefix::Disk(disk_byte) = prefix.kind() else {
            return None;
        };
        Some((disk_byte as char).to_ascii_uppercase())
    }

    /// `path` を表示しているとき「今いるドライブ」とみなすドライブ文字（#1350）。
    ///
    /// 記憶キー（[`drive_memory_key`](Self::drive_memory_key)）と違い、**書庫の中も基底の
    /// ドライブに数える**。導出はドライブバーのハイライトと `cycle_drive` の基点
    /// （`drive_index_for_path(address_bar_path)`）と同じ——ここだけ規則が違うと、
    /// `D:\x.zip\inner` でドライブバーは D: を選んで見えるのに、D: を選び直すと（#972 の
    /// ルートでなく）記憶先へ行く。
    fn displayed_drive_letter(path: &VirtualPath) -> Option<char> {
        let shown = path.address_bar_path();
        let std::path::Component::Prefix(prefix) =
            std::path::Path::new(&shown).components().next()?
        else {
            return None;
        };
        let std::path::Prefix::Disk(disk_byte) = prefix.kind() else {
            return None;
        };
        Some((disk_byte as char).to_ascii_uppercase())
    }

    /// [`cycle_drive`](Self::cycle_drive) やドライブバーのクリックがドライブへ入場するときの
    /// 行き先（#1350）。
    ///
    /// `enabled` が偽、記憶が無い（`remembered: None`）、記憶先のドライブが `root` と食い違う
    /// （壊れた記録）ときは `root` を返す。**同じドライブを選び直したとき
    /// （[`displayed_drive_letter`](Self::displayed_drive_letter)`(current)` が `root` のドライブ）も
    /// `root` を返す**——これは
    /// #972 と同じ意味論で、ドライブバーで現在のドライブを明示的に選び直した操作を「記憶した
    /// 場所へ戻す」より優先させるため（そうしないとルートへ戻す手段が無くなる）。それ以外は
    /// 記憶先 `remembered` を返す。
    pub(crate) fn drive_entry_target(
        root: &VirtualPath,
        current: &VirtualPath,
        remembered: Option<VirtualPath>,
        enabled: bool,
    ) -> VirtualPath {
        if !enabled {
            return root.clone();
        }
        let Some(remembered) = remembered else {
            return root.clone();
        };
        if Self::displayed_drive_letter(current) == Self::drive_memory_key(root) {
            return root.clone();
        }
        if Self::drive_memory_key(&remembered) != Self::drive_memory_key(root) {
            return root.clone();
        }
        remembered
    }

    /// ドライブへの入場（ドライブバー選択・`Ctrl+→/←` の巡回・ホームのドライブカードと
    /// ピン留め項目・ドライブ一覧の行の活性化）の単一経路（#1350）。`root` はそのドライブのルート（`C:\` 等）。
    ///
    /// 行き先は [`drive_entry_target`](Self::drive_entry_target) が決める——記憶が有効
    /// （`[navigation] remember_drive_dirs`）で、記憶先が壊れていなければそこへ、そうでなければ
    /// `root` へ。実際の遷移は常に [`navigate_to_path`](Self::navigate_to_path) を通す（ロック中
    /// タブの迂回もそのまま効く）。
    ///
    /// **記憶先へ投入したときだけ**、そのペインのアクティブタブに立った
    /// [`in_flight_listing`](super::tab::Tab::in_flight_listing) を照合して
    /// [`pending_drive_fallback`](super::tab::Tab::pending_drive_fallback) を付ける——記憶先の
    /// 列挙が失敗したら `root` へ退避するための印。ロック中タブから迂回した場合も、
    /// [`open_diverted_tab`](Self::open_diverted_tab) が開いた新規タブは（呼び出し元と同じペインを
    /// 動かす限り）そのままアクティブに残るため、`active_tab_mut()` で同じように拾える。
    /// `navigate_to_path` が投入前に弾いた場合（FS 解決失敗等）は新しいジョブが立たないので
    /// 印も付かない——退避されずエラー表示のまま終わる。
    pub fn navigate_to_drive(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        root: VirtualPath,
    ) {
        let Some(drive) = Self::drive_memory_key(&root) else {
            NavigationController::navigate_to_path(
                state,
                window,
                pane_index,
                root,
                Some(String::new()),
            );
            return;
        };
        // 記録の値は退避印へそのまま載せる（失敗時に「まだこの値か」で照合して消すため）。
        let remembered_raw = state.services.history_manager.drive_dir(drive);
        let remembered = remembered_raw.as_deref().map(VirtualPath::from_string);
        let enabled = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
            .remember_drive_dirs();
        let Some(current) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.active_tab().navigator.get_current_path().clone())
        else {
            return;
        };
        let target = Self::drive_entry_target(&root, &current, remembered, enabled);
        // 投入前のジョブを控え、**この呼び出しで立ったジョブにだけ**印を付ける。投入前に弾かれた
        // 場合（FS 解決失敗・迂回タブの生成失敗）はタブの前のジョブが生き残っており、それへ
        // 印を付けると無関係なフォルダーの失敗で記憶が消え、このドライブのルートへ飛ばされる。
        // ジョブ ID は一意なので、迂回で別タブがアクティブになっても値の比較で足りる。
        let before = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.active_tab().in_flight_listing);
        NavigationController::navigate_to_path(
            state,
            window,
            pane_index,
            target.clone(),
            Some(String::new()),
        );
        if target != root
            && let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index)
        {
            let tab = pane.active_tab_mut();
            if let Some(job) = tab.in_flight_listing
                && Some(job) != before
            {
                tab.pending_drive_fallback = Some(PendingDriveFallback {
                    job,
                    root,
                    drive,
                    remembered: remembered_raw.unwrap_or_default(),
                });
            }
        }
    }

    /// 指定パスを新規タブで開く。タブ生成 → ListView 生成 → アクティブ化 → 監視張り替え →
    /// 全 Panel 通知 → レイアウト再計算までを 1 本にまとめる。`target_name` は
    /// [`navigate_settle`](Self::navigate_settle)（`seed` が無いとき）または
    /// [`navigate_seeded`](Self::navigate_seeded)（`seed` があるとき）へそのまま渡され、
    /// `Some(name)` なら列挙完了後にその項目を選択する（IPC の `ShowItems` で親を開いて対象を
    /// 選択する用途）。
    ///
    /// キーボードの新規タブ（Ctrl+Insert）と IPC 起動（#487）の共通経路。
    ///
    /// **新しいタブがタブ列のどこへ入るかは設定（`window.new_tab_position`, #1994）に従う。**
    /// 既定は末尾＝従来どおり。開く**場所**の設定（`window.new_tab_location`, #1261）が
    /// `open_new_tab_in_pane` の経路だけを対象にしているのと違い、**挿入位置は入口を問わず
    /// 一律**——「増えたタブがどこに現れるか」が入口ごとに違うと結果が読めなくなる。
    /// 例外は閉じたタブの復元（#1343）——元居た位置へ戻すので設定を通さない。起動時の復元
    /// （`Pane::add_tab`）と同じ理由。
    ///
    /// `seed` は**タブの複製**（#1993）が引き継ぐ状態。`Some` のときは履歴を据えてから列挙を
    /// `NavKind::Replace` で投入し、完了後に複製元の表示状態（カーソル・マーク・スクロール）へ
    /// 戻す（[`navigate_seeded`](Self::navigate_seeded)）。`None`（複製ではない通常の新規タブ）
    /// のときは、`Tab::new` が仮置きした履歴 1 件を列挙で確定したパスへ置き換えるだけの
    /// `NavKind::Settle` で投入する（[`navigate_settle`](Self::navigate_settle)、#2013）。
    /// **新しい入口が増えたときの手当てもここ 1 か所で済む**——「開いて切り替える」経路は
    /// この関数へ集まっている（`NavigationController::open_path_in_new_tab(` の呼び出しは
    /// 本番 4 か所）。
    ///
    /// # Safety
    /// 新 ListView 生成時に Win32 のフォーカス設定を行うため unsafe。
    pub unsafe fn open_path_in_new_tab(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
        seed: Option<TabSeed>,
    ) {
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ItemListView;

        // 挿入位置（#1994）。**開くたびに読む**——`WindowState` 側に写しを持つと設定ダイアログの
        // 保存と二重管理になる（`tab_ops::open_new_tab_in_pane` と同じ規約）。借用の都合で
        // ペインを取り出す前に読む。
        let position = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
            .new_tab_position();

        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };

        // タブ生成 + 現アクティブ ListView を隠す。挿し先は `seed.origin` で決まる:
        // 複製元があればそのタブの隣（#1993 の右クリックメニューは非アクティブなタブを
        // 押せる）、復元（#1343）なら元居た位置そのもの（設定を通さない）、どちらも無ければ
        // アクティブタブの隣。`TabSeed` の 3 つは同じタブ 1 つから採るのが約束で、
        // `Duplicate { source_index }` もその 1 つ。ここで裏を取っておかないと、取り違えた
        // index は `add_tab_positioned` の丸め込みに吸われて**静かに別の場所へ複製が生える**
        // だけになる（セルフレビュー medium）。
        let new_tab_index = match &seed {
            Some(seed) => match seed.origin {
                SeedOrigin::Reopen { index } => pane.add_tab_at(path, index),
                SeedOrigin::Duplicate { source_index } => {
                    debug_assert!(
                        pane.tabs
                            .get(source_index)
                            .is_some_and(|tab| tab.navigator.get_current_path() == &path),
                        "TabSeed の source_index と場所は同じタブ 1 つから採ること"
                    );
                    pane.add_tab_positioned(path, position, source_index)
                }
                // ロック中タブから逃がした遷移（#1395）。挿入位置は複製と同じ規則（元タブの隣）
                // だが、逃がした先は元タブと違う場所なので `Duplicate` の debug_assert はかけない。
                SeedOrigin::Divert { source_index } => {
                    pane.add_tab_positioned(path, position, source_index)
                }
                // ペイン間のタブ移動／複製（#1417）。ドロップ先スロット指定（`Some`）は設定を
                // 通さずそこへそのまま挿す（`Reopen` と同じ形）。`None` は相手ペインの
                // アクティブタブを基準に設定へ従う——複製・逃がしと違い基準は「押したタブ」では
                // なく「相手ペインのいま表示中のタブ」（ペインをまたぐので元タブは基準になれない）。
                SeedOrigin::Transfer { index: Some(index) } => pane.add_tab_at(path, index),
                SeedOrigin::Transfer { index: None } => {
                    let anchor = pane.active_tab_index();
                    pane.add_tab_positioned(path, position, anchor)
                }
            },
            None => {
                let anchor = pane.active_tab_index();
                pane.add_tab_positioned(path, position, anchor)
            }
        };
        // 複製で持ち越す履歴は**列挙を投入する前**に据える（#1993）。`Tab::new` が作った 1 件
        // だけの履歴を置き換えるだけで、現在地も FS も動かさない（`adopt_history`）。
        if let Some(seed) = &seed {
            // 据わらないのは `seed` が別のタブから組まれているときだけ（`adopt_history` の解説）。
            // 複製そのものは履歴 1 件のまま成立するので落とさず、開発時に気づける形で残す。
            let adopted = pane.tabs[new_tab_index]
                .navigator
                .adopt_history(seed.history.clone(), seed.history_index);
            debug_assert!(adopted, "TabSeed の履歴と場所は同じタブ 1 つから採ること");
        }
        if let Some(lv) = &pane.active_tab().list_view {
            lv.set_visible(false);
        }
        pane.set_active_tab_index(new_tab_index);
        let listview_id = if pane_index == 0 {
            id::LIST_VIEW
        } else {
            id::LIST_VIEW_2
        };

        // 新タブ用の ListView を生成する。可視とフォーカスはここでは決めない（下記）。
        if let Ok(lv) = ItemListView::new(window, listview_id, &state.ui.theme_state.theme) {
            let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
            let pane = &mut state.ui.pane_manager.panes[pane_index];
            pane.active_tab_mut().list_view = Some(boxed_lv);
        }

        // IPC / 新規タブでは開いたペインをアクティブにする。
        state.ui.pane_manager.set_active_pane_index(pane_index);

        // 新タブの可視とフォーカスは `HomeController::sync` → `focus_content_view` の 2 段で
        // 決める（#681 でタブ切替・タブクローズを揃えたのと同じ 1 形）。生成した一覧を直接
        // `set_visible(true)` + `SetFocus` してはいけない: `home://` で開いたとき（#1261 の
        // 設定、または IPC が `home://` を渡したとき）、非同期の列挙完了時に走る `sync` は
        // その一覧を隠してホームを出すだけで**フォーカスは移さない**ため、フォーカスが隠れた
        // 一覧に残って矢印／Enter／Space がホームへ届かなくなる。
        super::HomeController::sync(state, window, pane_index);
        super::LayoutController::focus_content_view(state, pane_index);

        // 指定パスへナビゲート（target_name があれば完了後に選択）。
        match seed {
            Some(seed) => {
                NavigationController::navigate_seeded(state, pane_index, seed, target_name)
            }
            None => NavigationController::navigate_settle(state, window, pane_index, target_name),
        }

        // 新タブのフォルダーへ監視を張り替え、全 Panel へ URL 変更を通知し、レイアウトを更新する。
        DirWatcherController::reattach_watcher(state, window, pane_index);
        PanelHost::url_changed(state, window);
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
            crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                window,
                state,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }
    }

    /// 複製したタブ（#1993）の初回列挙を投入し、複製元の表示状態を復帰ヒントとして紐づける。
    ///
    /// **`NavKind::Replace`（[`Navigator::prepare_refresh`]）で投入するのが要点。** 複製は
    /// `adopt_history` で履歴を据えた**後**なので、`Tab::new` が仮置きした 1 件を置き換える
    /// 必要が無い（新規タブの通常経路 [`navigate_settle`](Self::navigate_settle) が `Settle`
    /// で置き換えを行うのとは事情が違う、#2013）。だからといって `Push` で投入すると、列挙
    /// 完了時の `history.push()` が**据えたばかりの履歴の前進側を truncate する**——複製元が
    /// 「戻る」で履歴の途中に居たときに、進む先が消えて同じ場所が 2 つ積まれた履歴になる。
    /// タブは [`Tab::new`](super::tab::Tab::new) の時点で既にその場所を指しているので、
    /// `Replace` は「同じ場所を読む」という意味でも合っている（背景タブを活性化したときの
    /// 再列挙と同じ形）。
    ///
    /// 復帰ヒントは**投入できたジョブにだけ**紐づける（#1049 と同じ規約）。投入できなければ
    /// ヒントは意味を持たず、残すと別のジョブの結果へ流用されて無関係な一覧に複製元の位置が
    /// 当たる。
    ///
    /// 「読み込み中」（#897）は [`request_navigation`](Self::request_navigation) が `Replace`
    /// では立てないので、投入できたときだけここで立てる。生成直後の一覧は空なので、立てないと
    /// 読み終わるまで説明の無い空白が出る（背景タブが生成時に立てているのと同じ理由）。
    ///
    /// [`Navigator::prepare_refresh`]: crate::application::navigator::Navigator::prepare_refresh
    ///
    /// [`seeded_listing_request`]: Self::seeded_listing_request
    fn navigate_seeded(
        state: &mut WindowState,
        pane_index: usize,
        seed: TabSeed,
        target_name: Option<String>,
    ) {
        let req = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            NavigationController::seeded_listing_request(pane.active_tab(), target_name)
        };
        NavigationController::request_navigation(state, pane_index, req);
        // #1405: `seed.selection` が複製元／迂回元から採れる表示状態を何も持たない
        // （`name` も `index` も無い）なら、代わりにこのタブがいま指しているフォルダーの記憶した
        // カーソル位置を使う。ロック中タブから逃がした Back/Forward/Jump（`divert_plan`）は常に
        // `SelectionRestore::default()` を積むため、これが無いと記憶が SeedOrigin::Divert の
        // `pending_selection`（常に Some の空ヒント）に必ず負ける。複製元に採れる表示状態が
        // あるとき（`SeedOrigin::Duplicate` 等）はそちらを優先する。
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let current_path = pane.active_tab().navigator.get_current_path().clone();
        let selection = if seed.selection.name.is_none() && seed.selection.index.is_none() {
            NavigationController::remembered_selection(state, &current_path)
                .unwrap_or(seed.selection)
        } else {
            seed.selection
        };
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let tab = pane.active_tab_mut();
        tab.pending_selection = tab.in_flight_listing.map(|job| PendingSelection {
            job,
            restore: selection,
        });
        if tab.in_flight_listing.is_some()
            && let Some(lv) = &tab.list_view
        {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }
    }

    /// 複製したタブ（#1993）の初回列挙要求を組み立てる。
    ///
    /// **`NavKind::Replace` であることが要**（理由は [`navigate_seeded`](Self::navigate_seeded)）。
    /// 判断をここへ純関数で切り出してあるのは、`Push` へ戻す変更をテストが**直接**捕まえられる
    /// ようにするため——`Push` の害は列挙**完了時**に履歴が truncate される形で出るので、投入
    /// 直後の状態をいくら見ても分からない。
    fn seeded_listing_request(
        tab: &super::tab::Tab,
        target_name: Option<String>,
    ) -> crate::application::navigator::NavigationRequest {
        let mut req = tab.navigator.prepare_refresh();
        req.target_name = target_name;
        req
    }

    /// 新規タブの初回列挙要求を組み立てる（#2013）。
    ///
    /// **`NavKind::Settle`（[`Navigator::prepare_settle`]）であることが要**（理由は
    /// [`navigate_settle`](Self::navigate_settle)）。判断をここへ純関数で切り出してあるのは
    /// [`seeded_listing_request`](Self::seeded_listing_request) と同じ理由——`Push` へ戻す退行は
    /// 列挙**完了時**にしか害が出ないので、投入直後の状態を見ても分からない。種別をここで固定して
    /// テストが**直接**見る。
    ///
    /// [`Navigator::prepare_settle`]: crate::application::navigator::Navigator::prepare_settle
    fn settle_listing_request(
        tab: &mut super::tab::Tab,
        target_name: Option<String>,
    ) -> Result<crate::application::navigator::NavigationRequest, AppError> {
        let mut req = tab.navigator.prepare_settle()?;
        req.target_name = target_name;
        Ok(req)
    }

    /// 新規タブの初回列挙（#2013）を投入する。
    ///
    /// `Tab::new` が既にその場所を指しているので、通常の
    /// [`navigate_to_path`](Self::navigate_to_path)（`Push`）だと仮置きの 1 件に同じ場所が
    /// 重なって、開いた直後から「戻る」が立つ。`Replace` だと `Push` だけが行う正規化
    /// （`canonicalize_path` / `resolve_virtual_path` / 共有リンク解決 #772）を通らず、
    /// IPC が渡した綴りがそのまま残る。だから `Settle`——`Tab::new` が仮置きした履歴 1 件を、
    /// 列挙で確定したパスへ置き換えるだけで積まない。
    fn navigate_settle(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        target_name: Option<String>,
    ) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            NavigationController::settle_listing_request(pane.active_tab_mut(), target_name)
        };
        match result {
            Ok(req) => NavigationController::request_navigation(state, pane_index, req),
            Err(e) => NavigationController::show_navigation_error(window, &e),
        }
    }

    /// 再列挙要求を組み立てる（`refresh_pane` / `navigate_refresh` の合流点）。
    ///
    /// 通常は `Navigator::prepare_refresh`（`NavKind::Replace`）。背景タブ（#1418）の初回列挙
    /// ——[`Tab::deferred_settle`] が立っているとき——だけは `NavKind::Settle`
    /// （[`Navigator::prepare_settle`]）で投入して、仮置きの履歴 1 件を正規化済みパスで置き換え、
    /// アドレス履歴・ジャンプリストへ載せる（#2054）。切替の 4 経路（`activate_tab` /
    /// `close_tabs` / `on_tab_selected` / `PaneLifecycleController::close_tab`）はすべて
    /// `refresh_pane` へ合流するので、印の取り出しはここ 1 か所で済む。
    ///
    /// **印はここでは落とさない。** 落とすのは列挙が成功して確定したとき
    /// （`DirectoryListingController::handle_list_dir_complete` の `Ok` 側）。要求を組めた時点で
    /// 落とすと、`list_directory` 自体の失敗（NAS 障害・権限エラー）の後の再列挙が `Replace` に
    /// なり、履歴登録を永久に通らない（PR#2058 レビュー P2）。Settle 要求を組めない（FS を
    /// 解決できない）ときも同じく Replace へ倒して印を残す——列挙の失敗は従来どおり
    /// `handle_list_dir_complete` の `Err` 腕が見せる（ここは HWND を持たずモーダルを出せない）。
    /// どちらも、原因が片付いた後の再列挙であらためて Settle になる。
    ///
    /// [`Tab::deferred_settle`]: super::tab::Tab::deferred_settle
    /// [`Navigator::prepare_settle`]: crate::application::navigator::Navigator::prepare_settle
    fn refresh_listing_request(
        tab: &mut super::tab::Tab,
        target_name: Option<String>,
    ) -> crate::application::navigator::NavigationRequest {
        if tab.deferred_settle
            && let Ok(mut req) = tab.navigator.prepare_settle()
        {
            req.target_name = target_name;
            return req;
        }
        let mut req = tab.navigator.prepare_refresh();
        req.target_name = target_name;
        req
    }

    /// 「上へ」（親フォルダーへの移動）。元フォルダー名を `target_name` として完了時に
    /// フォーカスする。
    ///
    /// `[filter] clear_on_go_up`（#1442）が on で即時フィルターが掛かっているあいだは、**移動せず
    /// フィルターだけを解除する**（もう一度呼べば親へ移動する）。ガードをこの収束点に置くのは、
    /// 「上へ」の入口（`BackSpace` / コマンドバー / パレット）ごとに手当てすると入口を足すたびに
    /// 漏れるため（#1274 と同じ形）。
    ///
    /// **コマンドパレット（`:`）から実行した場合は 1 回で移動する。**
    /// [`OmnibarController::activate_command`] がパレットを開く時点でフィルターを解除する
    /// （#42 の後始末。一覧はその場で全件へ戻る）ので、コマンドを選ぶ時点では隠れている行が
    /// 無い——ここで 1 段目を挟むと画面が変わらないまま操作が空振りする。判定を
    /// 「フィルターモードか」ではなく `filter_active()` に置いてあるので、この経路は**規則の例外
    /// ではなく規則どおりの結果**になる。
    ///
    /// フィルターを見ずに必ず移動したい経路——`..` 行の活性化と
    /// ドラッグ滞留のスプリング遷移——は
    /// [`navigate_go_up_ignoring_filter`](Self::navigate_go_up_ignoring_filter) を明示的に呼ぶ。
    pub fn navigate_go_up(state: &mut WindowState, window: HWND, pane_index: usize) {
        if Self::clear_filter_instead_of_going_up(state, window, pane_index) {
            return;
        }
        Self::navigate_go_up_ignoring_filter(state, window, pane_index);
    }

    /// 「上へ」の 1 段目（#1442）を試みる。フィルターを解除したら `true`（移動しない）。
    ///
    /// アクティブペイン以外の「上へ」では解除しない。即時フィルターの解除は Omnibar の状態
    /// （モード・cue banner・パス表示）を伴い、その状態は**アクティブペイン**のものだけを
    /// 表しているため——別ペインの移動でアクティブペインのフィルターを解いてしまわない。
    fn clear_filter_instead_of_going_up(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
    ) -> bool {
        state.ui.ui_components.filter_clear_on_go_up
            && pane_index == state.ui.pane_manager.active_pane_index()
            && super::OmnibarController::clear_filter_if_filtering(state, window)
    }

    /// 一覧の Backspace（`ILVN_BACKSPACE`）での「上へ」（#1482）。
    ///
    /// 通常は [`navigate_go_up`](Self::navigate_go_up) と同じ。設定
    /// （`[navigation] root_backspace_drives`）が on で、現在地が親の無い場所なら `drives://` へ
    /// 移動する。即時フィルターの 1 段目（#1442）は先に判定する（解除で終わるなら移動しない）。
    /// ツールバーの「上へ」・`go-up` コマンド・ツリーの Backspace はここを通らない。
    pub fn navigate_go_up_from_backspace(state: &mut WindowState, window: HWND, pane_index: usize) {
        if Self::clear_filter_instead_of_going_up(state, window, pane_index) {
            return;
        }
        if state.ui.ui_components.root_backspace_drives {
            let opens_drives = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .is_some_and(|pane| backspace_opens_drive_list(pane.get_current_path()));
            if opens_drives {
                let drives = VirtualPath::from_string(
                    crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
                );
                Self::navigate_to_path(state, window, pane_index, drives, None);
                return;
            }
        }
        Self::navigate_go_up_ignoring_filter(state, window, pane_index);
    }

    /// 即時フィルター（#1442）を見ずに必ず親フォルダーへ移動する。
    ///
    /// 呼ぶのは「行を選んで開く」経路（`..` 行の Enter / ダブルクリック）とドラッグ滞留の
    /// スプリング遷移だけ。前者は対象の行を目で見て選んでいるので 2 段階にする意味が無く、
    /// 後者はフィルター中に `..` へスプリングできないと**ドラッグを中止せずに戻る手段が消える**
    /// （`docs/dev/specs/ui/listview.md` のスプリングローディング）。
    pub fn navigate_go_up_ignoring_filter(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
    ) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_up()
        };
        NavigationController::dispatch_prepared(state, window, pane_index, result);
    }

    /// 履歴を一つ戻る非同期ナビゲーション。列挙成功時のみ history index を確定する。
    pub fn navigate_go_back(state: &mut WindowState, window: HWND, pane_index: usize) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_back()
        };
        NavigationController::dispatch_prepared(state, window, pane_index, result);
    }

    /// 履歴の任意位置へ移動する非同期ナビゲーション（#1389）。列挙成功時のみ history index を
    /// 確定する。
    pub fn navigate_go_history(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        index: usize,
    ) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_history(index)
        };
        NavigationController::dispatch_prepared(state, window, pane_index, result);
    }

    /// 履歴を一つ進む非同期ナビゲーション。列挙成功時のみ history index を確定する。
    pub fn navigate_go_forward(state: &mut WindowState, window: HWND, pane_index: usize) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_forward()
        };
        NavigationController::dispatch_prepared(state, window, pane_index, result);
    }

    /// 現在パスを再列挙する非同期ナビゲーション (refresh)。失敗は起こらず history も不変。
    /// `target_name` は列挙完了後にフォーカスする項目名 (空文字列なら先頭を選択)。
    ///
    /// 進行中の listing ジョブがある場合は投入をスキップする。Push/Back/Forward 進行中に
    /// ファイル操作完了の自動 refresh が割り込むと、`request_navigation` が旧ジョブを
    /// キャンセルしてユーザーの移動要求を失わせてしまうため。Push/Back/Forward 完了時に
    /// 最新内容が表示されるので追加の refresh は不要。Replace 同士も既に走っている方の
    /// 完了で十分。
    ///
    /// 背景タブ（#1418）の初回列挙だけは `NavKind::Settle` になる
    /// ([`refresh_listing_request`](Self::refresh_listing_request)、#2054)。
    pub fn navigate_refresh(
        state: &mut WindowState,
        pane_index: usize,
        target_name: Option<String>,
    ) {
        let req = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            if pane.active_tab().in_flight_listing.is_some() {
                return;
            }
            NavigationController::refresh_listing_request(
                pane.active_tab_mut(),
                target_name.clone(),
            )
        };
        // 初回列挙（#2054）。戻す表示状態が無いので選択復帰ヒント（#1049）は採らない。
        if req.kind == crate::application::navigator::NavKind::Settle {
            NavigationController::request_navigation(state, pane_index, req);
            return;
        }
        // #1049: 復帰ヒントは**投入前の表示**から採る。ストリーミング列挙（#533）の初回バッチが
        // `set_model` で選択を先頭行へ潰すため、完了時に一覧を読み直すと必ず 0（`..`）になっており、
        // 「元の位置へ戻す」はずが毎回先頭へ飛んでいた。
        let restore =
            NavigationController::capture_selection_restore(state, pane_index, target_name);
        NavigationController::request_navigation(state, pane_index, req);
        // 投入できたジョブに紐づける。投入できなければヒントは意味を持たないので None を入れて
        // 前回の残りごと捨てる（別ジョブの結果に流用されないようにする）。
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            let tab = pane.active_tab_mut();
            tab.pending_selection = tab
                .in_flight_listing
                .map(|job| PendingSelection { job, restore });
        }
    }

    /// 再列挙後にカーソルを戻す先を、いま表示している一覧から採る（#1049）。
    ///
    /// **実体パスが第一候補**で、現在のフォーカス行のパスを常に載せる。名前だけで同定すると、
    /// 検索結果（`search://`）に別フォルダー由来の同名ファイルが並んでいるとき最初の一致へ
    /// 飛んでしまう（PR #1053 レビュー P2）。
    ///
    /// 名前は第二候補で、優先順は次のとおり。**改名でパスが消える経路の追従に要る**。
    ///
    /// 1. `target_name`（呼び出し側の明示指定。監視差分のリネーム追従 #546 等）
    /// 2. [`Tab::select_after_op`](super::tab::Tab::select_after_op)（直前に投入したリネームの
    ///    **改名後の名前**）
    /// 3. 現在のフォーカス行の名前（通常の refresh）
    ///
    /// 位置は最後の砦で、常に現在のフォーカス行（＝カーソル）。パスも名前も見つからないとき
    /// （＝その行が消えたとき）に使う。
    ///
    /// 空文字列の `target_name` は「先頭を選択」という既存規約なので、何も復帰させない空のヒントを
    /// 返す（`apply_items_to_pane` は `SelectionStrategy::Index(0)` を選ぶためヒント自体を見ないが、
    /// 意図をここで閉じておく）。
    ///
    /// カーソルのほかに**マークとスクロール位置**も採る（#1407）。どちらも `set_model` で落ちる
    /// ものなので、維持したいものを 1 か所へ集めておけば、再列挙の入口が増えても手当てが要らない
    /// （#1274 の型）。
    fn capture_selection_restore(
        state: &mut WindowState,
        pane_index: usize,
        target_name: Option<String>,
    ) -> SelectionRestore {
        // 積まれた改名後の名前は、使わない場合でも 1 回で使い切る（後続の無関係な再列挙が
        // 拾って別のファイルへカーソルを飛ばさないように）。
        let after_op = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|pane| pane.active_tab_mut().select_after_op.take());
        if matches!(target_name.as_deref(), Some("")) {
            return SelectionRestore::default();
        }
        let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.active_tab_index())
        else {
            return SelectionRestore::default();
        };
        let mut restore = NavigationController::capture_tab_selection(state, pane_index, tab_index);
        // 名前だけは再列挙固有の優先順（明示指定 → 改名後の名前 → いま居る行）を被せる。
        restore.name = target_name.or(after_op).or(restore.name);
        restore
    }

    /// `pane_index` の `tab_index` のタブが**いま見せている表示状態**を採る
    /// （カーソル行・マーク・スクロール位置、#1049 / #1407）。
    ///
    /// **タブを明示で受け取るのが要点**（#1993）。再列挙
    /// （[`capture_selection_restore`](Self::capture_selection_restore)）はアクティブタブしか
    /// 対象にしないが、タブの複製は**押したタブ**が基準で、右クリックメニュー（#1734）から来た
    /// ときはアクティブタブとは限らない。ここを active tab 決め打ちにすると、見えている別の
    /// タブの選択が複製先へ移る。
    ///
    /// 一度も列挙していないタブ（中クリックの背景タブ #1418）はビューが空なので、何も入って
    /// いないヒントが返る——複製先は従来どおり先頭行から始まる。
    pub(crate) fn capture_tab_selection(
        state: &WindowState,
        pane_index: usize,
        tab_index: usize,
    ) -> SelectionRestore {
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.tabs.get(tab_index))
        else {
            return SelectionRestore::default();
        };
        SelectionRestore::capture(tab)
    }

    /// フォルダーごとの最後のカーソル位置（#1405）を記憶するキー。
    ///
    /// **合成ビュー**（`search://` / `tag://`、[`VirtualPath::is_synthetic_view`]）と**ホーム**
    /// （`home://`、[`HomeController::is_home`](super::HomeController::is_home)）は対象外——
    /// どちらも「戻ってきて同じ行を選ぶ」場所ではない: 合成ビューは集約結果が毎回変わり得る
    /// 一覧で、ホームはカードの並びであってフォルダー内の項目ではない。
    ///
    /// **書庫の中は対象に含める**（アーカイブ内フォルダーの再訪問にも同じ価値があるため）。
    /// 終了時の永続化（`LayoutController::save_config`）で書庫のタブだけ別に除くのは、保存先の
    /// パス（`Pane::tab_path_string`）が親の書庫ファイルへ変換されてこのキーと食い違うからで、
    /// ここでの判定とは無関係。
    pub(crate) fn cursor_memory_key(path: &VirtualPath) -> Option<String> {
        if path.is_synthetic_view() || super::HomeController::is_home(path) {
            return None;
        }
        Some(path.to_canonical_url())
    }

    /// タブが離れる前の表示から、そのフォルダーの最後のカーソル位置を記憶する（#1405）。
    ///
    /// **ストリーミング列挙（#533）の途中（`streaming_listing.is_some()`）では記録しない。**
    /// 初回バッチの `set_model` が選択を先頭行（`..`）へ潰すため、そこで採ると必ず `..` を
    /// 記憶してしまう——[`capture_selection_restore`](Self::capture_selection_restore) が
    /// refresh の復帰ヒントで踏んだのと同じ落とし穴。
    ///
    /// **一度も列挙していないタブ**（[`SelectionRestore::capture`] の `name` が `None`）も
    /// 何もしない——空の記憶で以前の値を上書きする理由が無い。
    ///
    /// 設定（`remember_cursor_positions`）は見ずに常に記録する: 記録そのものは安価で、後で
    /// 設定をオンへ戻したときすぐ使える（[`navigate_to_drive`](Self::navigate_to_drive) の
    /// ドライブ記憶と同じ規約）。設定を見るのは読み出し側の
    /// [`remembered_selection`](Self::remembered_selection)。
    pub(crate) fn remember_tab_cursor(state: &WindowState, pane_index: usize, tab_index: usize) {
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.tabs.get(tab_index))
        else {
            return;
        };
        if tab.streaming_listing.is_some() {
            return;
        }
        let restore = SelectionRestore::capture(tab);
        let Some(name) = restore.name else {
            return;
        };
        let Some(key) = Self::cursor_memory_key(tab.navigator.get_current_path()) else {
            return;
        };
        state.services.history_manager.record_cursor(
            key,
            crate::domain::config::SavedCursorPosition {
                name,
                index: restore.index,
                scroll_offset: restore.scroll_offset,
            },
        );
    }

    /// フォルダー `path` に記憶した最後のカーソル位置（#1405）を、直後の列挙が使う復帰ヒントへ
    /// 変換する。設定（`remember_cursor_positions`）がオフなら `None`。`config_repository` が
    /// 無い（テスト環境）ときは未設定と同じ既定＝有効として扱う。
    ///
    /// 返す [`SelectionRestore`] は `path: None`（記憶しているのは名前だけ）・`name: Some` ・
    /// `index` / `scroll_offset` は記憶値そのまま・`checked_paths` は空（マークは記憶の対象外）。
    pub(crate) fn remembered_selection(
        state: &WindowState,
        path: &VirtualPath,
    ) -> Option<SelectionRestore> {
        // 対象外の場所（合成ビュー・ホーム）なら、設定ファイルを読む前に抜ける。
        let key = Self::cursor_memory_key(path)?;
        let enabled = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
            .remember_cursor_positions();
        if !enabled {
            return None;
        }
        let pos = state.services.history_manager.remembered_cursor(&key)?;
        Some(SelectionRestore {
            path: None,
            name: Some(pos.name),
            index: pos.index,
            checked_paths: Default::default(),
            scroll_offset: pos.scroll_offset,
        })
    }

    /// 「上へ」/「戻る」/「進む」/履歴ジャンプの要求を、ロック中タブなら迂回する行き先へ翻訳する
    /// 純関数（#1395）。**`req` を消費するだけで navigator を見ない**——迂回するかどうかの決定に
    /// 必要な履歴と現在位置は呼び出し側が渡す。
    ///
    /// - `Push`（`prepare_go_up` の要求）はその場所を新規タブへそのまま開く。
    /// - `Back`/`Forward`/`Jump(_)` は履歴ごと持ち越す。行き先の履歴上の位置は `req.kind` か、
    ///   `current_index` の前後（`checked_sub`/`+1`）から求める。求まらなければ（境界外）迂回せず
    ///   そのまま投入する——`prepare_go_back`/`prepare_go_forward` は境界で `prepare_refresh`
    ///   （`Replace`）へ落ちるため実際には起こらない防御的な分岐。
    /// - `Replace`/`Settle` は迂回しない。
    fn divert_plan(
        req: crate::application::navigator::NavigationRequest,
        history: &[VirtualPath],
        current_index: usize,
        source_index: usize,
    ) -> PreparedDispatch {
        use crate::application::navigator::NavKind;

        let target_index = match req.kind {
            NavKind::Push => {
                return PreparedDispatch::Diverted {
                    path: req.path,
                    target_name: req.target_name,
                    seed: None,
                };
            }
            NavKind::Back => match current_index.checked_sub(1) {
                Some(i) => i,
                None => return PreparedDispatch::Normal(req),
            },
            NavKind::Forward => {
                let i = current_index + 1;
                if i >= history.len() {
                    return PreparedDispatch::Normal(req);
                }
                i
            }
            NavKind::Jump(i) => i,
            NavKind::Replace | NavKind::Settle => return PreparedDispatch::Normal(req),
        };
        PreparedDispatch::Diverted {
            path: req.path,
            target_name: req.target_name,
            seed: Some(TabSeed {
                origin: SeedOrigin::Divert { source_index },
                history: history.to_vec(),
                history_index: target_index,
                selection: SelectionRestore::default(),
            }),
        }
    }

    fn dispatch_prepared(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        result: Result<crate::application::navigator::NavigationRequest, AppError>,
    ) {
        match result {
            Ok(req) => {
                let dispatch = if NavigationController::active_tab_locked(state, pane_index) {
                    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                        return;
                    };
                    let (history, current_index) = pane.active_tab().navigator.get_history();
                    let history = history.to_vec();
                    let source_index = pane.active_tab_index();
                    NavigationController::divert_plan(req, &history, current_index, source_index)
                } else {
                    PreparedDispatch::Normal(req)
                };
                match dispatch {
                    PreparedDispatch::Normal(req) => {
                        NavigationController::request_navigation(state, pane_index, req)
                    }
                    PreparedDispatch::Diverted {
                        path,
                        target_name,
                        seed,
                    } => unsafe {
                        NavigationController::open_diverted_tab(
                            state,
                            window,
                            pane_index,
                            path,
                            target_name,
                            seed,
                        );
                    },
                }
            }
            Err(e) => NavigationController::show_navigation_error(window, &e),
        }
    }

    pub(crate) fn show_navigation_error(window: HWND, error: &AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, error);
    }

    /// ナビゲーション要求を Concurrent レーンに投入する（非同期）。
    ///
    /// active tab の `in_flight_listing` を取得して旧ジョブをキャンセルし、新ジョブの JobId を
    /// 保存する。完了は `AppMessage::ListDirComplete` → `handle_list_dir_complete` で受信する。
    pub fn request_navigation(
        state: &mut WindowState,
        pane_index: usize,
        mut req: crate::application::navigator::NavigationRequest,
    ) {
        // #835 / #1457: 遷移先フォルダーの列挙フィルタ（隠しファイル表示 + 常時非表示パターン）の
        // 材料を要求へ載せる。全ナビ（Push/Back/Forward/Replace/refresh）はここへ集約される。
        // タブの transient オーバーライド（検索結果の隠しファイル表示トグル値）はキーの URL ごと
        // 渡し、一致するときだけ `show_hidden` に効く。一致しなければ config 解決（フォルダー個別
        // →グローバル既定→false）。
        //
        // **ここでは引かない**（#2265）。Push / Settle の確定パスはワーカー側が列挙の直前に
        // 実表記へ直すまで分からず、`req.path` は入力どおりの表記のまま。`folder_views` の
        // 照合は大小の違いを畳む（#2302）が 8.3 短縮名などの別表記は畳まないので、ここで
        // 引くとそうした入力でその 1 回の一覧だけフォルダー別の設定が外れる。補正は SMB で
        // 止まりうるので UI スレッドでは行えない。
        req.visibility = DirectoryListingController::tab_visibility_source(state, pane_index);
        // 「別の場所へ移る列挙か」。`Replace`（＝手動更新・ファイル操作後の refresh・監視由来）は
        // 同一パスの再列挙なので false。以降の 3 つの分岐がこの区別を共有する。要求は下で move
        // されるため先に控える。
        //
        // - #897: 「読み込み中」を出すのは別の場所へ移る列挙だけ。同一パスでも出すと、空フォルダーの
        //   表示が「空です → 読み込み中 → 空です」と点滅する。
        // - #1054: 進行中のリンク項目参照先解決を捨てる。応答しない参照先を開いた後にユーザーが別の
        //   場所へ移動した場合、後から届いた解決結果でそこへ引き戻してしまうため。同一パスの再列挙で
        //   捨てると、解決待ちの最中にフォルダーが更新されただけで「開く」が無反応に終わる。解決結果
        //   による遷移自体は投入前に in-flight を空にしているので、ここで自分をキャンセルすることはない。
        // - #884: 新規作成物のその場編集待ちを捨てる。移動先に同名のファイルがあると、無関係な項目の
        //   編集が勝手に始まってしまう。同一パスの再列挙では作成物がこれから現れるので保持する。
        let moves_elsewhere = req.kind != crate::application::navigator::NavKind::Replace;
        // #1405: 離れる前の表示からカーソル位置を記憶する。**旧ジョブのキャンセル・新ジョブの
        // 投入より前**に置く——直接には状態を変えないが、以後の処理（新ジョブの完了）が
        // `apply_items_to_pane` でこのタブのモデルを差し替えると、採る材料（フォーカス行）が
        // 消える。行き先が確定する前の「今の表示」がここでしか採れない。
        if moves_elsewhere
            && let Some(active_tab_index) = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .map(|pane| pane.active_tab_index())
        {
            NavigationController::remember_tab_cursor(state, pane_index, active_tab_index);
        }
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        // 捨てるのは**投入元ペインが移動したときだけ**（#1106）。待ちは UI 全体で 1 個なので、
        // ペインを見ずに捨てると別ペインの移動が無関係な解決を巻き込み、投入元ペインの「開く」が
        // 無反応で終わる（解決を背景化した #1054 以降、その操作は現実に可能）。下の #1087 と同型。
        if moves_elsewhere
            && let Some((owner, pending)) = state.ui.in_flight_shortcut
            && owner == pane_index
        {
            state.ui.in_flight_shortcut = None;
            jm.request_cancel(pending);
        }
        // #1087: 進行中の複製一意名解決を捨てる。解決先は移動前のフォルダーなので、後から届いた
        // 結果でダイアログを開くと、今いる場所と無関係な項目の複製が始まってしまう。同一パスの
        // 再列挙（`Replace`）では複製先が変わらないので保持する。
        //
        // 捨てるのは**投入元ペインが移動したときだけ**。待ちは UI 全体で 1 個なので、ペインを
        // 見ずに捨てると別ペインの移動が無関係な解決を巻き込み、投入元ペインの入力ダイアログが
        // 無言で開かなくなる（解決中も UI が応答する #1087 以降、その操作は現実に可能）。
        if moves_elsewhere
            && let Some((owner, pending)) = state.ui.in_flight_duplicate_name
            && owner == pane_index
        {
            state.ui.in_flight_duplicate_name = None;
            jm.request_cancel(pending);
        }
        // #39: 進行中／直前のフォルダーサイズ計算を捨てる。合計はステータスバーに残るので、
        // 移動しても消さないと**今いる場所の数字に見える**。走査中なら列挙も止める（移動先とは
        // 無関係な場所を読み続ける理由が無い）。同一パスの再列挙（`Replace`）では対象が
        // 変わらないので保持する。捨てるのは投入元ペインが移動したときだけ（上の 2 件と同型）。
        if moves_elsewhere {
            let leaving = state
                .ui
                .folder_size
                .as_ref()
                .filter(|f| f.pane_index == pane_index)
                .map(|f| (f.job_id, f.running));
            if let Some((job_id, running)) = leaving {
                if running {
                    jm.request_cancel(job_id);
                }
                state.ui.folder_size = None;
            }
        }
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let tab = pane.active_tab_mut();
        if moves_elsewhere {
            tab.pending_inline_rename = None;
        }
        if let Some(old) = tab.in_flight_listing.take() {
            jm.request_cancel(old);
        }
        // 旧ジョブの逐次表示追跡を破棄する。新ジョブの partial は別 job_id で初回バッチ扱い
        // となり、モデルを差し替えてから逐次 append される (#533)。
        tab.streaming_listing = None;
        // 要求パスを控える（ジョブが panic したときの失敗版に要る, #2646）。
        let requested_path = req.path.clone();
        if let Some(job_id) = jm.request_list_directory(req, pane_index) {
            tab.in_flight_listing = Some(job_id);
            tab.in_flight_listing_path = Some((job_id, requested_path));
            // 投入できたときだけ通知する。ジョブが作られなければ列挙は始まらず、
            // 「読み込み中」が消えないまま残ってしまう。
            if moves_elsewhere && let Some(lv) = &tab.list_view {
                lv.set_placeholder(ViewPlaceholder::Loading);
            }
        }
        // タブのスピナー（#679）を今の in-flight に合わせる。投入できなかった場合は上で
        // `take` した旧ジョブぶんが落ちているので、ここで消える側にも効く。
        pane.sync_tab_loading();
    }

    pub fn refresh_pane(
        state: &mut WindowState,
        pane_index: usize,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        // refresh は Concurrent レーンで非同期に列挙する。完了は `AppMessage::ListDirComplete`
        // 経由で `apply_items_to_pane` に流れる。戻り値 `Ok(())` は投入の成否のみで、
        // 描画完了は意味しない（呼び出し側はすべて結果を破棄している）。
        NavigationController::navigate_refresh(state, pane_index, target_name.map(String::from));
        Ok(())
    }

    /// 起動時の初回同期列挙に失敗したペインを、通常の再列挙で開き直す（#1956）。
    ///
    /// 呼ぶのは `notifier.set_hwnd` の**後**（`main_window.rs` の `CreateWindowExW` 復帰後）
    /// だけ。それより前に投げても完了通知が `HWND=0` で破棄され、そもそも
    /// [`DirectoryListingController::apply_initial_listing`] がここへ持ち越した理由が消える。
    ///
    /// `NavKind::Replace` なので履歴は動かない。[`Navigator::prepare_refresh`] が「掴んでいるのが
    /// 埋め草（`UnresolvedFileSystem`）なら FS を解決し直す」を持っているため、鍵の要る書庫の
    /// ように**現在地の FS すら解決できていない**状態からでも列挙を投入できる。結果は通常どおり
    /// `AppMessage::ListDirComplete` →
    /// [`handle_list_dir_complete`](DirectoryListingController::handle_list_dir_complete) へ届き、
    /// そこでパスワードプロンプト（#1397）・エラー通知・祖先フォールバック（#552）が効く。
    ///
    /// 印は取り出した時点で落とす（起動時 1 回きり。開き直しがまた失敗しても、そちらは通常経路
    /// なので自分でエラーを見せる）。
    ///
    /// [`Navigator::prepare_refresh`]: crate::application::navigator::Navigator::prepare_refresh
    /// [`DirectoryListingController::apply_initial_listing`]:
    ///     super::DirectoryListingController::apply_initial_listing
    pub fn retry_failed_initial_listings(state: &mut WindowState) {
        let failed: Vec<usize> = state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .enumerate()
            .filter_map(|(i, pane)| {
                let tab = pane.active_tab_mut();
                std::mem::take(&mut tab.initial_listing_failed).then_some(i)
            })
            .collect();
        for pane_index in failed {
            NavigationController::navigate_refresh(state, pane_index, None);
            // #1405: 開き直し前の表示は失敗した初回列挙で空のままなので、`navigate_refresh` が
            // 積む復帰ヒントも空（`restore.name` が `None`）。そのフォルダーに記憶したカーソル
            // 位置があれば、空のヒントの代わりにそちらを使う。
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                continue;
            };
            let tab = pane.active_tab();
            let needs_memory = tab
                .pending_selection
                .as_ref()
                .is_some_and(|p| p.restore.name.is_none());
            if !needs_memory {
                continue;
            }
            let job = tab.pending_selection.as_ref().map(|p| p.job);
            let current_path = tab.navigator.get_current_path().clone();
            let Some(job) = job else { continue };
            if let Some(remembered) =
                NavigationController::remembered_selection(state, &current_path)
                && let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index)
            {
                pane.active_tab_mut().pending_selection = Some(PendingSelection {
                    job,
                    restore: remembered,
                });
            }
        }
    }
}

/// Backspace が「上へ」でなく `drives://`（ドライブ一覧）を開く場所か（#1482）。
///
/// 親が無い場所（`\\server\share`・`cloud://` 等のクラウドのルート）で真。ドライブ一覧
/// 自身は既に着いているので偽。検索結果などの合成ビュー（`is_synthetic_view`）は親が無くても
/// 偽にする——押した利用者は「検索を出る」つもりで、別の場所へは飛ばさない。
fn backspace_opens_drive_list(path: &VirtualPath) -> bool {
    path.parent().is_none()
        && !path.is_synthetic_view()
        && path
            != &VirtualPath::from_string(
                crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::{JobId, JobManager, ListDirCompletion};
    use crate::application::navigator::NavKind;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, create_test_state_with_fs,
    };
    use crate::tests::mocks::{CapturingFileOperationNotifier, MockFileSystem};
    use std::path::PathBuf;
    use std::sync::Arc;

    /// Backspace がドライブ一覧を開く場所の規則（#1482）。
    #[test]
    fn backspace_opens_drive_list_only_at_a_parentless_real_location() {
        use crate::domain::virtual_path::SearchQuery;

        // 親の無い場所は真。
        assert!(backspace_opens_drive_list(&VirtualPath::from_string(
            "cloud://"
        )));
        // #1489: UNC 共有ルートの親はサーバーになったので、通常の「上へ」（偽）。
        assert!(!backspace_opens_drive_list(&VirtualPath::from_string(
            r"\\server\share"
        )));
        // ドライブ一覧自身は偽（既に着いている）。
        assert!(!backspace_opens_drive_list(&VirtualPath::from_string(
            "drives://"
        )));
        // 親のある場所・ドライブのルートは偽（通常の「上へ」/ 既存挙動）。
        assert!(!backspace_opens_drive_list(&VirtualPath::from_string(
            r"C:\Work"
        )));
        assert!(!backspace_opens_drive_list(&VirtualPath::from_string(
            r"C:\"
        )));
        // 検索結果などの合成ビューは偽。
        assert!(!backspace_opens_drive_list(&VirtualPath::Search {
            base: Box::new(VirtualPath::from_string("cloud://")),
            query: Box::new(SearchQuery::new("x")),
        }));
    }

    /// ドライブ巡回の行き先の規則（#1491）。
    ///
    /// 一覧の形は供給元 `FileSystem::list_drives()` と同じ**末尾 `\` 付き**にしてある
    /// （#972 でここが食い違って照合が永久に外れた）。
    mod cycle_drive_target {
        use super::*;

        fn drives(letters: &[&str]) -> Vec<String> {
            letters.iter().map(|d| format!("{d}:\\")).collect()
        }

        /// ドライブバーの選択が無い（＝取れない）状態。
        fn target(letters: &[&str], current: &str, forward: bool) -> Option<String> {
            target_with(letters, current, None, forward)
        }

        fn target_with(
            letters: &[&str],
            current: &str,
            selected: Option<&str>,
            forward: bool,
        ) -> Option<String> {
            let drives = drives(letters);
            NavigationController::cycle_drive_target(&drives, current, selected, forward)
                .map(|i| drives[i].clone())
        }

        /// 隣のドライブへ 1 つ進む / 戻る。
        #[test]
        fn steps_to_the_neighbouring_drive() {
            assert_eq!(
                target(&["C", "D", "E"], r"D:\work", true),
                Some(r"E:\".to_string())
            );
            assert_eq!(
                target(&["C", "D", "E"], r"D:\work", false),
                Some(r"C:\".to_string())
            );
        }

        /// 端は巡回する（末尾の次は先頭、先頭の前は末尾）。
        #[test]
        fn wraps_around_at_both_ends() {
            assert_eq!(
                target(&["C", "D", "E"], r"E:\", true),
                Some(r"C:\".to_string())
            );
            assert_eq!(
                target(&["C", "D", "E"], r"C:\", false),
                Some(r"E:\".to_string())
            );
        }

        /// ディスク配下でない現在地では、**ドライブバーが実際に選択しているドライブ**を基点に
        /// する（PR#1639 のレビュー指摘）。
        ///
        /// `select_drive_from_path` は非ディスクのパスで選択を変えないので、`D:` を見た後に
        /// クラウドへ移るとハイライトは `D:` のまま。ここで `C:` へ落とすと、`D:` が選ばれて
        /// 見えるのに `Ctrl+→` が `D:` へ行く（＝画面と食い違う）。
        #[test]
        fn uses_the_drive_bar_selection_when_the_current_location_is_not_on_a_disk() {
            for current in ["home://", "gdrive://root", r"\\server\share"] {
                assert_eq!(
                    target_with(&["C", "D", "E"], current, Some(r"D:\"), true),
                    Some(r"E:\".to_string()),
                    "{current} でハイライト中の D: の次は E: であるべき"
                );
                assert_eq!(
                    target_with(&["C", "D", "E"], current, Some(r"D:\"), false),
                    Some(r"C:\".to_string()),
                    "{current} でハイライト中の D: の前は C: であるべき"
                );
            }
        }

        /// 現在地がディスク配下なら、そちらが選択より優先する（選択は追随済みのはずだが、
        /// 追随前の一瞬でも現在地を裏切らない）。
        #[test]
        fn the_current_drive_wins_over_the_drive_bar_selection() {
            assert_eq!(
                target_with(&["C", "D", "E"], r"C:\Windows", Some(r"E:\"), true),
                Some(r"D:\".to_string())
            );
        }

        /// 選択が一覧に無い（取り外し直後の古い選択）ときは `C:` へ落ちる。
        #[test]
        fn a_stale_selection_falls_through_to_c() {
            assert_eq!(
                target_with(&["C", "D", "E"], "home://", Some(r"Z:\"), true),
                Some(r"D:\".to_string())
            );
        }

        /// 選択が取れない（ドライブバーが無い / 起動直後で未選択）ときは、ドライブバーが
        /// 選択を戻すのと同じ `C:` を基点にする。
        #[test]
        fn falls_back_to_c_when_the_current_location_is_not_on_a_disk() {
            for current in ["home://", "gdrive://root", r"\\server\share"] {
                assert_eq!(
                    target(&["A", "C", "D"], current, true),
                    Some(r"D:\".to_string()),
                    "{current} からの次は C: の隣であるべき"
                );
                assert_eq!(
                    target(&["A", "C", "D"], current, false),
                    Some(r"A:\".to_string()),
                    "{current} からの前は C: の隣であるべき"
                );
            }
        }

        /// `C:` が無い環境では先頭を基点にする（`refresh_drive_bar_items` の最終フォールバックと同じ）。
        #[test]
        fn falls_back_to_the_first_drive_without_c() {
            assert_eq!(
                target(&["D", "E"], "home://", true),
                Some(r"E:\".to_string())
            );
            assert_eq!(
                target(&["D", "E"], "home://", false),
                Some(r"E:\".to_string())
            );
        }

        /// 一覧に無いドライブに居るとき（取り外し直後など）も `C:` へ落ちる。
        #[test]
        fn falls_back_to_c_when_the_current_drive_is_gone() {
            assert_eq!(
                target(&["C", "D"], r"Z:\removed", true),
                Some(r"D:\".to_string())
            );
        }

        /// 1 台しか無ければ行き先は自分自身。ドライブルートへ戻す意味になり、実際に移動するか
        /// どうかは呼び出し側の「現在パスと同じなら何もしない」で決まる。
        #[test]
        fn a_single_drive_targets_itself() {
            assert_eq!(
                target(&["C"], r"C:\Windows", true),
                Some(r"C:\".to_string())
            );
            assert_eq!(
                target(&["C"], r"C:\Windows", false),
                Some(r"C:\".to_string())
            );
        }

        /// 一覧が空なら行き先は無い（`%` のゼロ除算も踏まない）。
        #[test]
        fn an_empty_drive_list_has_no_target() {
            assert_eq!(
                NavigationController::cycle_drive_target(&[], r"C:\", None, true),
                None
            );
        }
    }

    /// ドライブ記憶（#1350）の記憶キーの抽出規則。
    mod drive_memory_key {
        use super::*;

        fn physical(path: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(path))
        }

        #[test]
        fn drive_memory_key_extracts_uppercase_letter() {
            assert_eq!(
                NavigationController::drive_memory_key(&physical(r"C:\Windows")),
                Some('C')
            );
        }

        /// 小文字のドライブ文字も大文字化して返す。
        #[test]
        fn drive_memory_key_normalizes_lowercase() {
            assert_eq!(
                NavigationController::drive_memory_key(&physical(r"d:\x")),
                Some('D')
            );
        }

        #[test]
        fn drive_memory_key_accepts_drive_root() {
            assert_eq!(
                NavigationController::drive_memory_key(&physical(r"C:\")),
                Some('C')
            );
        }

        /// UNC パスはドライブ文字を持たないので記憶の対象外。
        #[test]
        fn drive_memory_key_rejects_unc_path() {
            assert_eq!(
                NavigationController::drive_memory_key(&physical(r"\\server\share")),
                None
            );
        }

        /// 書庫内・ホーム等の非物理パスも対象外。
        #[test]
        fn drive_memory_key_rejects_non_physical_paths() {
            assert_eq!(
                NavigationController::drive_memory_key(&VirtualPath::Shell("home://".to_string())),
                None
            );
        }
    }

    /// カーソル記憶（#1405）の記録条件。
    mod cursor_memory {
        use super::*;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_mock_list_view_observed, mk_item,
        };

        fn physical(path: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(path))
        }

        /// 別の場所へ移る（Push）とき、離れる前にフォーカスしていた行を記憶する。
        #[test]
        fn leaving_a_folder_records_the_cursor() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                0,
                vec![mk_item("a.txt"), mk_item("b.txt")],
                Some("b.txt"),
                true,
            )
            .expect("apply should succeed");

            let req = nav_request(&state, "C:\\other", NavKind::Push);
            NavigationController::request_navigation(&mut state, 0, req);

            let key = physical("C:\\").to_canonical_url();
            let pos = state
                .services
                .history_manager
                .remembered_cursor(&key)
                .expect("離れる前のフォーカス行が記憶されるべき");
            assert_eq!(pos.name, "b.txt");
        }

        /// 同じ場所への再列挙（Replace）では記録しない。
        #[test]
        fn refresh_does_not_record() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                0,
                vec![mk_item("a.txt")],
                Some("a.txt"),
                true,
            )
            .expect("apply should succeed");

            let req = nav_request(&state, "C:\\", NavKind::Replace);
            NavigationController::request_navigation(&mut state, 0, req);

            let key = physical("C:\\").to_canonical_url();
            assert_eq!(
                state.services.history_manager.remembered_cursor(&key),
                None,
                "同一パスの再列挙は「離れる」ではないので記録しない"
            );
        }

        /// ストリーミング列挙の途中は記録しない——初回バッチの `set_model` が選択を先頭行へ
        /// 潰しているため、ここで採ると必ず `..` を記憶してしまう。
        #[test]
        fn streaming_listing_does_not_record() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                0,
                vec![mk_item("a.txt"), mk_item("b.txt")],
                Some("b.txt"),
                true,
            )
            .expect("apply should succeed");
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .streaming_listing = Some(JobId::from_raw(1));

            let req = nav_request(&state, "C:\\other", NavKind::Push);
            NavigationController::request_navigation(&mut state, 0, req);

            let key = physical("C:\\").to_canonical_url();
            assert_eq!(
                state.services.history_manager.remembered_cursor(&key),
                None,
                "ストリーミング中は先頭へ潰れた選択を記憶してはいけない"
            );
        }

        /// 合成ビュー（`search://`）とホーム（`home://`）は記憶の対象外。
        #[test]
        fn synthetic_views_are_not_remembered() {
            use crate::domain::virtual_path::SearchQuery;

            let search = VirtualPath::Search {
                base: Box::new(physical("C:\\work")),
                query: Box::new(SearchQuery::new("report")),
            };
            assert_eq!(NavigationController::cursor_memory_key(&search), None);
            assert_eq!(
                NavigationController::cursor_memory_key(
                    &crate::presentation::windows::window_state::HomeController::home_path()
                ),
                None
            );
        }
    }

    /// ドライブ記憶（#1350）の入場先を決める規則。
    mod drive_entry_target {
        use super::*;

        fn physical(path: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(path))
        }

        /// 設定でオフのときは記憶を無視して常にルート。
        #[test]
        fn disabled_returns_root() {
            let root = physical(r"D:\");
            let current = physical(r"C:\Windows");
            let remembered = Some(physical(r"D:\Projects"));
            assert_eq!(
                NavigationController::drive_entry_target(&root, &current, remembered, false),
                root
            );
        }

        /// 記憶が無いときはルート。
        #[test]
        fn no_memory_returns_root() {
            let root = physical(r"D:\");
            let current = physical(r"C:\Windows");
            assert_eq!(
                NavigationController::drive_entry_target(&root, &current, None, true),
                root
            );
        }

        /// 同じドライブを選び直したとき（#972）は記憶より優先してルートへ戻す。
        #[test]
        fn reselecting_the_same_drive_returns_root() {
            let root = physical(r"D:\");
            let current = physical(r"D:\Videos"); // 既に D: に居る状態で D: を選び直す
            let remembered = Some(physical(r"D:\Projects"));
            assert_eq!(
                NavigationController::drive_entry_target(&root, &current, remembered, true),
                root
            );
        }

        /// 別ドライブへ入場するときは記憶先へ行く。
        #[test]
        fn different_drive_returns_remembered() {
            let root = physical(r"D:\");
            let current = physical(r"C:\Windows");
            let remembered = physical(r"D:\Projects");
            assert_eq!(
                NavigationController::drive_entry_target(
                    &root,
                    &current,
                    Some(remembered.clone()),
                    true
                ),
                remembered
            );
        }

        /// 書庫の中（`D:\x.zip\inner`）も「今いるドライブ」は D:。ドライブバーのハイライトと
        /// 同じ導出なので、D: を選び直すとルートへ行く（#972）。記憶キーは書庫を対象外にして
        /// いるので、それで同一ドライブを判定すると記憶先へ行ってしまう。
        #[test]
        fn reselecting_the_drive_from_inside_an_archive_returns_root() {
            let root = physical(r"D:\");
            let current =
                VirtualPath::from_archive(PathBuf::from(r"D:\x.zip"), PathBuf::from("inner"));
            assert_eq!(
                NavigationController::drive_entry_target(
                    &root,
                    &current,
                    Some(physical(r"D:\Projects")),
                    true
                ),
                root
            );
        }

        /// 記憶先のドライブが `root` と食い違う（壊れた記録）ときはルートへ落とす。
        #[test]
        fn mismatched_remembered_drive_returns_root() {
            let root = physical(r"D:\");
            let current = physical(r"C:\Windows");
            let remembered = Some(physical(r"E:\Somewhere"));
            assert_eq!(
                NavigationController::drive_entry_target(&root, &current, remembered, true),
                root
            );
        }
    }

    /// [`NavigationController::navigate_to_drive`] の配線テスト（#1350）。行き先の決め方自体は
    /// [`drive_entry_target`] のテストが押さえているので、ここで見るのは「実際に要求される
    /// パス」と「退避印が付くかどうか」——`drive_entry_target` を単体で呼んでも配線の
    /// 取りこぼし（印を付け忘れる／記憶を照会し忘れる）は分からない。
    mod navigate_to_drive {
        use super::*;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        fn physical(path: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(path))
        }

        /// 記憶先が有効なら、そこへ列挙を要求し、退避印を付ける。
        #[test]
        fn remembered_dir_is_requested_and_marks_fallback() {
            let fs = Arc::new(
                MockFileSystem::new(vec!["C:\\", "C:\\Windows", "D:\\", "D:\\Projects"])
                    .with_drives(vec!["C:\\", "D:\\"]),
            );
            let mut state = create_test_state_with_fs(fs);
            let window = HWND(std::ptr::null_mut());
            NavigationController::set_path(&mut state, 0, physical(r"C:\Windows"))
                .expect("前提のパスへ寄せられるべき");
            state
                .services
                .history_manager
                .record_drive_dir('D', "D:\\Projects".to_string())
                .unwrap();
            let requested = attach_listing_job_manager(&mut state);

            NavigationController::navigate_to_drive(&mut state, window, 0, physical(r"D:\"));

            let path = requested
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("記憶先への列挙が投入されるべき");
            assert_eq!(path, physical(r"D:\Projects"));
            let job = state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .expect("投入されたジョブが立っているはず");
            let fallback = state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_drive_fallback
                .clone()
                .expect("記憶先へ入場したので退避印が付く");
            assert_eq!(fallback.job, job);
            assert_eq!(fallback.root, physical(r"D:\"));
            assert_eq!(fallback.drive, 'D');
            assert_eq!(
                fallback.remembered, "D:\\Projects",
                "失敗時に照合するため、使った記録の値を載せる"
            );
        }

        /// 同じドライブを選び直したとき（#972）はルートへ行き、退避印は付かない
        /// （行き先が `root` そのものなので、失敗しても退避先が無い）。
        #[test]
        fn reselecting_the_same_drive_goes_to_root_without_a_marker() {
            let fs = Arc::new(
                MockFileSystem::new(vec!["D:\\", "D:\\Videos", "D:\\Projects"])
                    .with_drives(vec!["D:\\"]),
            );
            let mut state = create_test_state_with_fs(fs);
            let window = HWND(std::ptr::null_mut());
            NavigationController::set_path(&mut state, 0, physical(r"D:\Videos"))
                .expect("前提のパスへ寄せられるべき");
            state
                .services
                .history_manager
                .record_drive_dir('D', "D:\\Projects".to_string())
                .unwrap();
            let requested = attach_listing_job_manager(&mut state);

            NavigationController::navigate_to_drive(&mut state, window, 0, physical(r"D:\"));

            let path = requested
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("ルートへの列挙が投入されるべき");
            assert_eq!(path, physical(r"D:\"));
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .pending_drive_fallback
                    .is_none(),
                "行き先が root と同じなので退避印は付かない"
            );
        }

        /// 設定でオフのときはルートへ行き、退避印も付かない。
        #[test]
        fn disabled_setting_goes_to_root_without_a_marker() {
            use crate::domain::config::{AppConfig, NavigationConfig};
            use crate::presentation::windows::window_state::pane_test_support::FixedConfigStore;

            let fs = Arc::new(
                MockFileSystem::new(vec!["C:\\", "C:\\Windows", "D:\\", "D:\\Projects"])
                    .with_drives(vec!["C:\\", "D:\\"]),
            );
            let mut state = create_test_state_with_fs(fs);
            let window = HWND(std::ptr::null_mut());
            NavigationController::set_path(&mut state, 0, physical(r"C:\Windows"))
                .expect("前提のパスへ寄せられるべき");
            state
                .services
                .history_manager
                .record_drive_dir('D', "D:\\Projects".to_string())
                .unwrap();
            state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
                navigation: Some(NavigationConfig {
                    blank_double_click_go_up: None,
                    remember_drive_dirs: Some(false),
                    double_click: None,
                    remember_cursor_positions: None,
                    ..Default::default()
                }),
                ..Default::default()
            })));
            let requested = attach_listing_job_manager(&mut state);

            NavigationController::navigate_to_drive(&mut state, window, 0, physical(r"D:\"));

            let path = requested
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("ルートへの列挙が投入されるべき");
            assert_eq!(path, physical(r"D:\"));
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .pending_drive_fallback
                    .is_none(),
                "設定オフでは記憶を使わないので退避印も付かない"
            );
        }

        /// 投入されなかったとき、**タブに残っていた前のジョブ**へ退避印を付けない。付けると
        /// 無関係なフォルダーの失敗で記憶が消え、このドライブのルートへ飛ばされる。
        /// ジョブマネージャーを据えないと `request_navigation` は投入せずに戻るので、それで
        /// 「投入されなかった」を作る。
        #[test]
        fn no_marker_is_attached_to_a_job_this_call_did_not_start() {
            let fs = Arc::new(
                MockFileSystem::new(vec!["C:\\", "C:\\Windows", "D:\\", "D:\\Projects"])
                    .with_drives(vec!["C:\\", "D:\\"]),
            );
            let mut state = create_test_state_with_fs(fs);
            let window = HWND(std::ptr::null_mut());
            NavigationController::set_path(&mut state, 0, physical(r"C:\Windows"))
                .expect("前提のパスへ寄せられるべき");
            state
                .services
                .history_manager
                .record_drive_dir('D', "D:\\Projects".to_string())
                .unwrap();
            state.services.job_manager = None;
            let old = crate::application::job_manager::JobId::from_raw(77);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(old);

            NavigationController::navigate_to_drive(&mut state, window, 0, physical(r"D:\"));

            let tab = state.ui.pane_manager.panes[0].active_tab();
            assert_eq!(tab.in_flight_listing, Some(old), "前提: 投入されていない");
            assert!(
                tab.pending_drive_fallback.is_none(),
                "前のジョブへ退避印を付けない"
            );
        }
    }

    /// 行き先が現在パスと同じときだけ巡回は空振りする（#1491）。
    ///
    /// ドライブが 1 台の環境を作り、**同じ一覧・同じキー**で現在地だけを変えて対照を取る。
    /// これが無いと「1 台なら何もしない」という別の実装でも緑になり、`C:\test` から押した
    /// ときにドライブルートへ戻る（ドライブバーで現在のドライブを選び直したのと同じ意味論、
    /// #972）ことを固定できない。
    #[test]
    fn cycle_drive_only_skips_when_the_target_is_the_current_path() {
        let window = HWND(std::ptr::null_mut());

        for (current, expect_listing) in [("C:\\", false), ("C:\\test", true)] {
            let fs =
                Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\test"]).with_drives(vec!["C:\\"]));
            let mut state = create_test_state_with_fs(fs);
            install_noop_job_manager(&mut state);
            NavigationController::set_path(
                &mut state,
                0,
                VirtualPath::from_physical(PathBuf::from(current)),
            )
            .expect("前提のパスへ寄せられるべき");

            NavigationController::cycle_drive(&mut state, window, true);

            assert_eq!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                expect_listing,
                "{current} からの巡回で列挙ジョブの投入有無が期待と違う"
            );
        }
    }

    #[test]
    fn test_go_up() {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\",
            "C:\\test",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ]));
        let mut state = create_test_state_with_fs(fs);

        let path = VirtualPath::from_physical(PathBuf::from("C:\\test"));
        NavigationController::set_path(&mut state, 0, path).expect("set_path should succeed");

        let result = NavigationController::go_up(&mut state, 0);
        assert!(result.is_ok(), "go_up should return Ok");
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .get_current_path()
                .address_bar_path(),
            "C:\\"
        );

        // One more go_up leads to the Drives section (drives://, #656)
        let result = NavigationController::go_up(&mut state, 0);
        assert!(result.is_ok(), "Second go_up should return Ok");
        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &VirtualPath::Physical(PathBuf::from("drives://"))
        );
    }

    /// 新ナビゲーション開始（`request_navigation`）は、進行中だった旧ジョブを**実際に
    /// キャンセルする**こと。実在するブロッキング列挙ジョブを登録し、`request_navigation`
    /// 後にその完了通知が `OperationCancelled` で届くことを観測する。
    #[test]
    fn request_navigation_cancels_old_inflight_job() {
        use crate::application::job_manager::ListDirectoryNotifier;
        use crate::application::navigator::NavigationRequest;
        use crate::domain::FileItem;
        use crate::domain::FileSystem;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        // 列挙に入ったことを通知してから、キャンセルトークンが立つまで実行中を維持する FS。
        struct BlockingUntilCancelFs {
            entered: Mutex<Option<mpsc::Sender<()>>>,
        }
        impl FileSystem for BlockingUntilCancelFs {
            fn list_directory(
                &self,
                _path: &std::path::Path,
                _sink: &mut dyn crate::domain::file_system::ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                if let Some(tx) = self.entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                // キャンセルされるまで実行中を維持する（＝トークンが登録済みのまま残る）。
                loop {
                    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            fn exists(&self, _: &std::path::Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(vec![])
            }
            fn get_item(&self, _: &std::path::Path) -> Result<FileItem, AppError> {
                unimplemented!()
            }
        }

        // 列挙完了通知を記録するテストダブル（job_id と OperationCancelled 判定を送る）。
        struct CapturingListNotifier {
            tx: Mutex<mpsc::Sender<(JobId, bool)>>,
        }
        impl ListDirectoryNotifier for CapturingListNotifier {
            fn notify_list_complete(&self, completion: ListDirCompletion) {
                let cancelled = matches!(completion.result, Err(AppError::OperationCancelled));
                let _ = self.tx.lock().unwrap().send((completion.job_id, cancelled));
            }
        }

        let mut state = create_test_state();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let list_notifier = Arc::new(CapturingListNotifier {
            tx: Mutex::new(done_tx),
        });
        let jm = JobManager::new_with_ui_delegate(
            notifier,
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            list_notifier,
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        );
        state.services.job_manager = Some(jm);

        // 旧ジョブをブロッキング FS で投入し、実行中（トークン登録済み）にする。
        let blocking_fs: Arc<dyn FileSystem> = Arc::new(BlockingUntilCancelFs {
            entered: Mutex::new(Some(entered_tx)),
        });
        let old_req = NavigationRequest {
            path: VirtualPath::from_physical(PathBuf::from("C:\\big")),
            fs: blocking_fs,
            kind: NavKind::Replace,
            target_name: None,
            visibility: Default::default(),
        };
        let old_id = state
            .services
            .job_manager
            .as_ref()
            .unwrap()
            .request_list_directory(old_req, 0)
            .expect("old list job should be submitted");
        // ワーカーが列挙に入り、キャンセルトークンをポーリングし始めるまで待つ。
        entered_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("old job should enter list_directory");

        // アクティブタブが旧ジョブを待っている状態にする。
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(old_id);
            tab.streaming_listing = Some(old_id);
        }

        // 新ナビゲーション開始。ここで旧ジョブが request_cancel される。
        let new_req = NavigationRequest {
            path: VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs: state.services.file_system.clone(),
            kind: NavKind::Replace,
            target_name: None,
            visibility: Default::default(),
        };
        NavigationController::request_navigation(&mut state, 0, new_req);

        // 旧ジョブの完了通知が OperationCancelled で届くことを観測する（キャンセルの実観測）。
        let mut saw_old_cancelled = false;
        while let Ok((jid, cancelled)) =
            done_rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        {
            if jid == old_id {
                saw_old_cancelled = cancelled;
                break;
            }
        }
        assert!(
            saw_old_cancelled,
            "新ナビゲーション開始で旧ジョブが OperationCancelled になるべき"
        );

        // 併せて in_flight の差し替えと streaming リセットも確認する。
        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(tab.in_flight_listing.is_some());
        assert_ne!(tab.in_flight_listing, Some(old_id));
        assert_eq!(tab.streaming_listing, None);
    }

    /// 実ジョブを投入できる `JobManager` を据える（完了通知は捨てる）。列挙は別スレッドで走り、
    /// Noop 通知のため UI へは戻らないので、`request_navigation` が立てた状態がそのまま観測できる。
    fn install_noop_job_manager(state: &mut WindowState) {
        let jm = JobManager::new_with_ui_delegate(
            Arc::new(CapturingFileOperationNotifier::new()),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(crate::application::job_manager::NoopListDirectoryNotifier),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        );
        state.services.job_manager = Some(jm);
    }

    fn nav_request(
        state: &WindowState,
        path: &str,
        kind: crate::application::navigator::NavKind,
    ) -> crate::application::navigator::NavigationRequest {
        crate::application::navigator::NavigationRequest {
            path: VirtualPath::from_physical(PathBuf::from(path)),
            fs: state.services.file_system.clone(),
            kind,
            target_name: None,
            visibility: Default::default(),
        }
    }

    /// 初回同期列挙に失敗した印の付いたペインだけを、HWND 確定後に開き直す（#1956）。
    ///
    /// 観測点は**要求されたパス**（`attach_listing_job_manager`）。印の無いペインまで巻き込むと
    /// 起動のたびに全ペインで列挙が二重になる。
    #[test]
    fn retry_failed_initial_listings_reopens_only_the_marked_panes() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state);
        let requested = attach_listing_job_manager(&mut state);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .initial_listing_failed = true;

        NavigationController::retry_failed_initial_listings(&mut state);

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "印の付いたペインは開き直される"
        );
        assert!(
            state.ui.pane_manager.panes[1]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "印の無いペインは触らない（起動のたびに列挙が二重になる）"
        );
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("開き直しの列挙が投入されるべき");
        assert_eq!(path, *state.ui.pane_manager.panes[0].get_current_path());
        assert!(
            requested
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "投入されるのは 1 件だけ"
        );
    }

    /// 開き直し（#1956）の前に、そのフォルダーに記憶したカーソル位置（#1405）があれば
    /// `pending_selection` へ載る。開き直し前の表示は失敗した初回列挙で空のままなので、
    /// `navigate_refresh` 自身が採る復帰ヒントは常に空（`restore.name` が `None`）——ここで
    /// 記憶へ差し替えないと、開き直した一覧は先頭行から始まってしまう。
    #[test]
    fn retry_failed_initial_listings_uses_the_remembered_cursor() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = create_test_state();
        let key = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .to_canonical_url();
        state.services.history_manager.record_cursor(
            key,
            crate::domain::config::SavedCursorPosition {
                name: "remembered.txt".to_string(),
                index: None,
                scroll_offset: None,
            },
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .initial_listing_failed = true;
        let _requested = attach_listing_job_manager(&mut state);

        NavigationController::retry_failed_initial_listings(&mut state);

        let pending = state.ui.pane_manager.panes[0]
            .active_tab()
            .pending_selection
            .as_ref()
            .expect("開き直しの復帰ヒントが紐づいているべき");
        assert_eq!(
            pending.restore.name,
            Some("remembered.txt".to_string()),
            "開き直し前の表示は空なので記憶したカーソル位置を使うべき"
        );
    }

    /// 開き直しは `NavKind::Replace`＝履歴を積まない。印は 1 回きりで落とす（#1956）。
    ///
    /// **`can_go_back()` では確かめられない**——履歴が積まれるのは完了通知の確定時であって
    /// 投入時ではないので、`NavKind::Push` へ変えても投入直後の履歴は動かない（実際その変異が
    /// 素通りした）。要求の `kind` はワーカーが `PreparedListing` へそのまま載せるので、
    /// **完了通知から実物を読む**。
    #[test]
    fn retry_failed_initial_listings_reopens_with_a_refresh_not_a_push() {
        use crate::application::job_manager::ListDirectoryNotifier;
        use std::sync::Mutex;
        use std::sync::mpsc;

        struct KindNotifier {
            tx: Mutex<mpsc::Sender<NavKind>>,
        }
        impl ListDirectoryNotifier for KindNotifier {
            fn notify_list_complete(&self, completion: ListDirCompletion) {
                if let Ok(prepared) = completion.result {
                    let _ = self.tx.lock().unwrap().send(prepared.kind);
                }
            }
        }

        // 列挙が成功する FS でないと `PreparedListing`（＝kind の運び手）が来ない。
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec!["C:\\"])));
        let (tx, rx) = mpsc::channel();
        state.services.job_manager = Some(JobManager::new_with_ui_delegate(
            Arc::new(CapturingFileOperationNotifier::new()),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(KindNotifier { tx: Mutex::new(tx) }),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        ));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .initial_listing_failed = true;

        NavigationController::retry_failed_initial_listings(&mut state);

        assert!(
            !state.ui.pane_manager.panes[0]
                .active_tab()
                .initial_listing_failed,
            "印は起動時 1 回きり"
        );
        let kind = rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("開き直しの列挙が完了するべき");
        assert_eq!(
            kind,
            NavKind::Replace,
            "開き直しは再列挙。Push にすると起動しただけで「戻る」が効く履歴が生える"
        );
    }

    /// 別の場所へ移る列挙（Push）では「読み込み中」を出す（#897）。
    #[test]
    fn request_navigation_announces_loading_for_new_location() {
        use crate::presentation::windows::window_state::pane_test_support::attach_mock_list_view_observed;

        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        install_noop_job_manager(&mut state);

        let req = nav_request(&state, "C:\\target", NavKind::Push);
        NavigationController::request_navigation(&mut state, 0, req);

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::Loading);
    }

    /// 同一パスの再列挙（Replace＝手動更新・ファイル操作後の refresh・監視由来）では
    /// 「読み込み中」を出さない。出すと空フォルダーの表示が
    /// 「空です → 読み込み中 → 空です」と点滅する（#897 のちらつき条件）。
    #[test]
    fn request_navigation_keeps_placeholder_on_same_path_refresh() {
        use crate::presentation::windows::window_state::pane_test_support::attach_mock_list_view_observed;

        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        install_noop_job_manager(&mut state);
        // 空フォルダーを表示中という状態から始める。
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::EmptyFolder);
        }

        let req = nav_request(&state, "C:\\", NavKind::Replace);
        NavigationController::request_navigation(&mut state, 0, req);

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::EmptyFolder);
    }

    /// カーソル行 `index` に置いた一覧をアクティブタブへ差し込む（#1049 の復帰ヒント検証用）。
    fn attach_list_with_cursor(state: &mut WindowState, names: &[&str], index: i32) {
        use crate::domain::FileItem;
        use crate::domain::file_system::FileType;
        use crate::tests::mocks::MockListView;

        let lv = MockListView::new();
        {
            let mut items = lv.model_items.lock().unwrap();
            for name in names {
                items.push(FileItem::new(
                    name.to_string(),
                    PathBuf::from(format!("C:\\{name}")),
                    FileType::File,
                    0,
                    None,
                    0,
                ));
            }
        }
        *lv.item_count.lock().unwrap() = names.len() as i32;
        *lv.selected_index.lock().unwrap() = Some(index);
        // 可視範囲の窓を持たせる。モックはスクロール位置をこの窓の先頭行で模すので、窓が無いと
        // `scroll_offset()` が常に 0 を返し、採取（#1407）を消しても差が出ない。
        lv.set_viewport(0, 3);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
    }

    /// `navigate_refresh` は復帰ヒントを**投入前の表示**から採り、採番されたジョブへ紐づける
    /// （#1049）。名前は「明示指定 → リネームの改名後の名前 → 現在のカーソル行」の優先順で、
    /// 位置は常に現在のカーソル行（名前が見つからないときのフォールバック）。
    #[test]
    fn navigate_refresh_captures_selection_restore_before_dispatch() {
        struct Case {
            /// 呼び出し側の明示指定。
            target: Option<&'static str>,
            /// リネーム確定で積まれた改名後の名前。
            after_op: Option<&'static str>,
            expected_name: Option<&'static str>,
            expected_index: Option<i32>,
            why: &'static str,
        }
        let cases = &[
            Case {
                target: None,
                after_op: None,
                expected_name: Some("b.txt"),
                expected_index: Some(2),
                why: "通常の refresh はカーソル行の名前で追従する",
            },
            Case {
                target: None,
                after_op: Some("z.txt"),
                expected_name: Some("z.txt"),
                expected_index: Some(2),
                why: "リネーム直後は改名後の名前が優先される（並び順が変わるため）",
            },
            Case {
                target: Some("w.txt"),
                after_op: Some("z.txt"),
                expected_name: Some("w.txt"),
                expected_index: Some(2),
                why: "呼び出し側の明示指定が最優先（監視差分のリネーム追従 #546）",
            },
            Case {
                target: Some(""),
                after_op: None,
                expected_name: None,
                expected_index: None,
                why: "空文字列は「先頭を選択」の既存規約。何も復帰させない",
            },
        ];

        for Case {
            target,
            after_op,
            expected_name,
            expected_index,
            why,
        } in cases
        {
            let mut state = create_test_state();
            install_noop_job_manager(&mut state);
            attach_list_with_cursor(&mut state, &["..", "a.txt", "b.txt"], 2);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .select_after_op = after_op.map(str::to_string);

            NavigationController::navigate_refresh(&mut state, 0, target.map(str::to_string));

            let tab = state.ui.pane_manager.panes[0].active_tab();
            let pending = tab
                .pending_selection
                .as_ref()
                .expect("ジョブを投入できたらヒントが紐づくこと");
            assert_eq!(
                pending.job,
                tab.in_flight_listing.expect("in_flight が立つこと"),
                "ヒントは投入したジョブに紐づくこと（他ジョブの結果へ流用させない）"
            );
            assert_eq!(pending.restore.name.as_deref(), *expected_name, "{why}");
            assert_eq!(
                pending.restore.index, *expected_index,
                "位置は投入前のカーソル行（完了時に読み直すと 0 に潰れている）: {why}"
            );
            assert!(
                tab.select_after_op.is_none(),
                "改名後の名前は 1 回で使い切ること"
            );
        }
    }

    /// 進行中の列挙があって refresh を投入できなかったときは、`select_after_op` を消費しない。
    /// 消費すると、ユーザーの移動が終わったあとの再列挙でリネーム追従の手掛かりが失われる。
    #[test]
    fn navigate_refresh_keeps_pending_name_when_skipped() {
        let mut state = create_test_state();
        install_noop_job_manager(&mut state);
        attach_list_with_cursor(&mut state, &["..", "a.txt"], 1);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(crate::application::job_manager::JobId::from_raw(1));
            tab.select_after_op = Some("z.txt".to_string());
        }

        NavigationController::navigate_refresh(&mut state, 0, None);

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert_eq!(tab.select_after_op.as_deref(), Some("z.txt"));
        assert!(tab.pending_selection.is_none());
    }

    /// マークとスクロール位置も**投入前の表示**から採る（#1407）。どちらも完了時の `set_model` で
    /// 落ちるので、ここで採らなければ二度と分からない。
    #[test]
    fn navigate_refresh_captures_marks_and_scroll() {
        let mut state = create_test_state();
        install_noop_job_manager(&mut state);
        attach_list_with_cursor(&mut state, &["..", "a.txt", "b.txt", "c.txt"], 2);
        {
            let lv = state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("差し込んだビュー");
            lv.toggle_selection(1); // a.txt
            lv.toggle_selection(3); // c.txt
            // スクロールを先頭以外へ動かしておく。0 のままだと「採れている」と
            // 「既定値を返している」が同じ値になり、採取を消しても緑のままになる。
            lv.set_scroll_offset(2);
        }

        NavigationController::navigate_refresh(&mut state, 0, None);

        let tab = state.ui.pane_manager.panes[0].active_tab();
        let restore = &tab
            .pending_selection
            .as_ref()
            .expect("ヒントが紐づくこと")
            .restore;
        assert_eq!(
            restore.checked_paths,
            [PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")]
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            "マークは実体パスで採ること（安定 ID は振り直され、名前は検索結果で一意でない）"
        );
        assert_eq!(
            restore.scroll_offset,
            Some(2),
            "スクロール位置も採ること（`set_model` が 0 へ戻す）"
        );
    }

    /// マークが 1 つも無いのが通常なので、そのときは空のまま（走査ごと省く）。
    #[test]
    fn navigate_refresh_captures_no_marks_when_nothing_is_checked() {
        let mut state = create_test_state();
        install_noop_job_manager(&mut state);
        attach_list_with_cursor(&mut state, &["..", "a.txt"], 1);

        NavigationController::navigate_refresh(&mut state, 0, None);

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(
            tab.pending_selection
                .as_ref()
                .expect("ヒントが紐づくこと")
                .restore
                .checked_paths
                .is_empty()
        );
    }

    /// 複製したタブの初回列挙は `NavKind::Replace` で投入する（#1993）。
    ///
    /// `Push` へ戻す変更は列挙**完了時**の `history.push()` が据えたばかりの履歴の前進側を
    /// truncate する形で害が出るため、投入直後の状態しか見ない `tab_ops` 側のテスト
    /// （複製直後に前進先が残っているか）ではこの退行を捕まえられない。ここで要求の種別
    /// そのものを固定しておく。
    #[test]
    fn the_seeded_listing_is_a_replace_so_the_copied_history_survives() {
        let state = create_test_state();
        let tab = state.ui.pane_manager.panes[0].active_tab();

        let req = NavigationController::seeded_listing_request(tab, None);

        assert_eq!(
            req.kind,
            NavKind::Replace,
            "Push だと完了時に前進側が消える"
        );
    }

    /// 新規タブの初回列挙は `NavKind::Settle` で投入する（#2013）。
    ///
    /// `Push` で投入すると `Tab::new` が仮置きした履歴 1 件に同じ場所がもう 1 件重なり、
    /// 新規タブを開いた直後から「戻る」が有効になって押しても同じ場所へ戻るだけになる。
    #[test]
    fn the_new_tab_listing_settles_so_back_stays_disabled() {
        let mut state = create_test_state();
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();

        let req = NavigationController::settle_listing_request(tab, None).unwrap();

        assert_eq!(
            req.kind,
            NavKind::Settle,
            "Push だと仮置きの 1 件に同じ場所が重なって「戻る」が立つ"
        );
    }

    /// 印つきのタブの再列挙は Settle で、**要求を組んだだけでは印を落とさない**（#2054、
    /// PR#2058 レビュー P2）。落とすのは列挙が成功したとき（`handle_list_dir_complete`）で、
    /// ここで落とすと列挙自体の失敗（NAS 障害等）の後の再列挙が Replace になり履歴に載らない。
    #[test]
    fn a_deferred_settle_tab_refreshes_as_settle_until_a_listing_lands() {
        let mut state = create_test_state();
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();
        tab.deferred_settle = true;

        let req = NavigationController::refresh_listing_request(tab, None);

        assert_eq!(
            req.kind,
            NavKind::Settle,
            "背景タブの初回列挙は Settle で投入されるべき"
        );
        assert!(
            tab.deferred_settle,
            "要求を組んだだけで印を落とすと、列挙が失敗した後の再試行が Replace になる"
        );

        let req = NavigationController::refresh_listing_request(tab, None);
        assert_eq!(
            req.kind,
            NavKind::Settle,
            "列挙が確定するまでは何度でも Settle（失敗後の F5 が履歴登録の再試行になる）"
        );
    }

    /// Settle 要求を組めない場所（ここではごみ箱の内部表現 #1672。`prepare_set_path` が `Err`）では
    /// Replace へ倒し、**印は残す**（#2054）。落としてしまうと、原因が片付いた後の再列挙でも
    /// 二度と Settle にならず、その場所がアドレス履歴に載らないまま終わる。
    #[test]
    fn a_deferred_settle_tab_keeps_the_mark_when_settle_cannot_be_prepared() {
        let mut state = create_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        let index = pane.add_tab(VirtualPath::from_physical(PathBuf::from(
            "C:\\$Recycle.Bin\\S-1-5-21-1",
        )));
        let tab = &mut pane.tabs[index];
        tab.deferred_settle = true;

        let req = NavigationController::refresh_listing_request(tab, None);

        assert_eq!(
            req.kind,
            NavKind::Replace,
            "Settle を組めないときは従来どおりの再列挙へ倒す"
        );
        assert!(
            tab.deferred_settle,
            "印を落とすと、原因が片付いた後の再列挙でも Settle にならない"
        );
    }

    #[test]
    fn an_ordinary_tab_refreshes_as_replace() {
        let mut state = create_test_state();
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();

        let req = NavigationController::refresh_listing_request(tab, None);

        assert_eq!(
            req.kind,
            NavKind::Replace,
            "既存タブの切替・F5 を Settle にするとアドレス履歴に載って履歴が置き換わる"
        );
    }

    /// 継続的パス同期（#1432）の追従。完了の合流点（`handle_list_dir_complete`）が呼ぶ
    /// `follow_nav_sync` と、ペイン間コマンドによる基準点の取り直し。
    mod nav_sync_follow {
        use super::*;
        use crate::application::nav_sync::NavSyncBase;
        use crate::application::navigator::PreparedListing;
        use crate::presentation::windows::window_state::DirectoryListingController;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, push_second_pane,
        };
        use crate::presentation::windows::window_state::tab::{NavSyncJob, NavSyncJobOrigin};

        fn p(s: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(s))
        }

        fn hwnd() -> HWND {
            HWND(std::ptr::null_mut())
        }

        /// 左 `left` / 右 `right` の 2 ペインで、その 2 か所を基準に同期をオンにした状態。
        /// 列挙ジョブの受信口は**下ごしらえの後に**据える（下ごしらえの列挙を混ぜない）。
        fn synced_state(
            left: &str,
            right: &str,
        ) -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
            let fs = Arc::new(MockFileSystem::new(vec![
                "C:\\", "C:\\a", "C:\\a\\x", "C:\\b", "C:\\b\\x",
            ]));
            let mut state = create_test_state_with_fs(fs);
            push_second_pane(&mut state);
            NavigationController::set_path(&mut state, 0, p(left)).expect("左を寄せられるべき");
            NavigationController::set_path(&mut state, 1, p(right)).expect("右を寄せられるべき");
            state.ui.nav_sync = Some(NavSyncBase::new(p(left), p(right)));
            let rx = attach_listing_job_manager(&mut state);
            (state, rx)
        }

        fn job(raw: u64) -> JobId {
            JobId::from_raw(raw)
        }

        fn mark_of(state: &WindowState, pane: usize) -> Option<NavSyncJob> {
            state.ui.pane_manager.panes[pane].active_tab().nav_sync_job
        }

        /// `pane` のアクティブタブの列挙ジョブに `origin` の印が付いていること。
        fn assert_marked(state: &WindowState, pane: usize, origin: NavSyncJobOrigin) -> JobId {
            let tab = state.ui.pane_manager.panes[pane].active_tab();
            let job = tab.in_flight_listing.expect("列挙ジョブが載るべき");
            assert_eq!(
                tab.nav_sync_job,
                Some(NavSyncJob { job, origin }),
                "投入したジョブに起点にしない印が付くべき"
            );
            job
        }

        fn base_pair(state: &WindowState) -> (VirtualPath, VirtualPath) {
            let base = state.ui.nav_sync.as_ref().expect("同期はオンのまま");
            (base.left.clone(), base.right.clone())
        }

        /// 左が基準から入った分だけ、右も自分の基準から同じ名前で入る（相対再生）。追従させた
        /// ジョブには印が付く——付かないと、その完了が左を追って往復する。
        #[test]
        fn the_other_pane_follows_the_relative_move_and_the_job_is_marked() {
            let (mut state, rx) = synced_state("C:\\a", "C:\\b");
            NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();

            NavigationController::follow_nav_sync(
                &mut state,
                hwnd(),
                0,
                0,
                job(9001),
                NavKind::Push,
            );

            let requested = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("右ペインへの列挙要求が投入されるべき");
            assert_eq!(requested, p("C:\\b\\x"), "基準からの相対移動を写すべき");
            assert_marked(&state, 1, NavSyncJobOrigin::Follow);
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "動いた側は追従で動かないべき"
            );
        }

        /// 列挙完了の合流点（`handle_list_dir_complete` の成功側）から追従が起きる。上の
        /// テストは `follow_nav_sync` を直接呼ぶので、合流点からの配線はここで見る。
        #[test]
        fn a_successful_listing_completion_makes_the_other_pane_follow() {
            let (mut state, rx) = synced_state("C:\\a", "C:\\b");
            let fs = state.services.file_system.clone();
            let mine = job(42);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(mine);

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                hwnd(),
                ListDirCompletion {
                    job_id: mine,
                    pane_index: 0,
                    path: p("C:\\a\\x"),
                    result: Ok(PreparedListing {
                        path: p("C:\\a\\x"),
                        fs,
                        items: vec![],
                        kind: NavKind::Push,
                        target_name: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            let requested = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("右ペインへの列挙要求が投入されるべき");
            assert_eq!(requested, p("C:\\b\\x"));
            assert_marked(&state, 1, NavSyncJobOrigin::Follow);
        }

        /// 入ってすぐ戻ると、反対側の追従がまだ確定していない（現在地は元のまま）ので行き先と
        /// 同じに見える。そのとき向かっている途中の追従を取り消す——残すと後から確定して
        /// 対応がずれ、その完了は印のせいで追従し直しもしない（PR#2619 レビュー P2）。
        #[test]
        fn returning_before_the_follow_lands_cancels_the_pending_follow() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();
            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(1), NavKind::Push);
            assert_marked(&state, 1, NavSyncJobOrigin::Follow);

            NavigationController::set_path(&mut state, 0, p("C:\\a")).unwrap();
            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(2), NavKind::Back);

            let tab = state.ui.pane_manager.panes[1].active_tab();
            assert_eq!(
                tab.in_flight_listing, None,
                "向かっている途中の追従を取り消すべき"
            );
            assert_eq!(tab.nav_sync_job, None);
            assert_eq!(
                state.ui.pane_manager.panes[1].get_current_path(),
                &p("C:\\b")
            );
        }

        /// 取り消すのは追従の印が付いた列挙だけ。反対側で利用者が起こした移動は止めない。
        #[test]
        fn an_already_there_follow_leaves_the_users_own_listing_alone() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            state.ui.pane_manager.panes[1]
                .active_tab_mut()
                .in_flight_listing = Some(job(55));

            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(2), NavKind::Push);

            assert_eq!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing,
                Some(job(55)),
                "印の無い列挙を取り消してはならない"
            );
        }

        /// 追従させた側の完了は起点にしない（印は消費される）。起点にすると、素早く移動を
        /// 重ねたときに遅れて届いた完了が元のペインを引き戻す。
        #[test]
        fn the_completion_of_a_follow_job_does_not_bounce_back() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            NavigationController::set_path(&mut state, 1, p("C:\\b\\x")).unwrap();
            state.ui.pane_manager.panes[1].active_tab_mut().nav_sync_job = Some(NavSyncJob {
                job: job(7),
                origin: NavSyncJobOrigin::Follow,
            });

            NavigationController::follow_nav_sync(&mut state, hwnd(), 1, 0, job(7), NavKind::Push);

            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "追従ジョブの完了で左を動かしてはならない"
            );
            assert_eq!(mark_of(&state, 1), None, "印は完了で消費されるべき");
        }

        /// 追従が「反対側に対応するフォルダーが無い」で失敗しても同期は保ち、印は消費される
        /// （`handle_list_dir_complete` の失敗側。知らせはエラーでなくトースト）。
        #[test]
        fn a_follow_that_finds_no_folder_keeps_sync_on() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            let follow = job(11);
            {
                let tab = state.ui.pane_manager.panes[1].active_tab_mut();
                tab.in_flight_listing = Some(follow);
                tab.nav_sync_job = Some(NavSyncJob {
                    job: follow,
                    origin: NavSyncJobOrigin::Follow,
                });
            }

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                hwnd(),
                ListDirCompletion {
                    job_id: follow,
                    pane_index: 1,
                    path: p("C:\\b\\missing"),
                    result: Err(AppError::PathNotFound("C:\\b\\missing".to_string())),
                },
            );

            assert_eq!(mark_of(&state, 1), None, "印は失敗でも消費されるべき");
            assert_eq!(
                base_pair(&state),
                (p("C:\\a"), p("C:\\b")),
                "追従できなくても同期と基準点は保つべき"
            );
            assert_eq!(
                state.ui.pane_manager.panes[1].get_current_path(),
                &p("C:\\b"),
                "反対側は元の場所に残るべき"
            );
        }

        /// タブ切替・再列挙（Replace）と新規タブの初回列挙（Settle）は起点にしない。
        #[test]
        fn replace_and_settle_do_not_follow() {
            for kind in [NavKind::Replace, NavKind::Settle] {
                let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
                NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();

                NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(1), kind);

                assert!(
                    state.ui.pane_manager.panes[1]
                        .active_tab()
                        .in_flight_listing
                        .is_none(),
                    "{kind:?} で右を動かしてはならない"
                );
            }
        }

        /// オフなら追従しない。
        #[test]
        fn nothing_follows_while_off() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            state.ui.nav_sync = None;
            NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();

            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(1), NavKind::Push);

            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_none()
            );
        }

        /// 反対側がロック中（#1395）なら動かさず、迂回の新規タブも開かない——開くと移動の
        /// たびに反対ペインのタブが増える。知らせは 1 回だけ。
        #[test]
        fn a_locked_other_tab_is_left_alone_without_opening_a_tab() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            state.ui.pane_manager.panes[1].active_tab_mut().attrs.locked = true;
            NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();

            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(1), NavKind::Push);

            let pane = &state.ui.pane_manager.panes[1];
            assert_eq!(pane.tabs.len(), 1, "迂回のタブを開いてはならない");
            assert!(pane.active_tab().in_flight_listing.is_none());
            assert_eq!(pane.get_current_path(), &p("C:\\b"));
            assert!(
                state.ui.nav_sync.as_ref().unwrap().blocked_notified,
                "知らせた印が立つべき（次の移動で重ねて知らせない）"
            );
        }

        /// 対応する場所を決められないときは動かさず、知らせるのは追従できる場所へ戻るまで
        /// 1 回だけ（ここでは右の基準 `C:\` から上がれない）。
        #[test]
        fn an_unreachable_target_is_reported_once_until_it_recovers() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\");
            NavigationController::set_path(&mut state, 0, p("C:\\")).unwrap();

            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(1), NavKind::Push);

            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_none()
            );
            let base = state
                .ui
                .nav_sync
                .as_ref()
                .expect("追従できなくても同期は保つべき");
            assert!(
                base.blocked_notified,
                "知らせた印が立つべき（次の移動で重ねて知らせない）"
            );

            // 対応のある場所へ戻れば印は落ちる（次に崩れたときまた知らせる）。
            NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();
            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(2), NavKind::Push);
            assert!(!state.ui.nav_sync.as_ref().unwrap().blocked_notified);
        }

        /// `O`（逆ペインをこのペインに合わせる）は、命じた時点では基準を変えず、印を付ける。
        /// 完了したら両ペインの実際の場所（ここでは同じ場所＝絶対同期）が新しい基準になる。
        #[test]
        fn sync_pane_path_rebases_to_the_same_location_on_completion() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");

            NavigationController::sync_pane_path(&mut state, hwnd(), true);

            assert_eq!(
                base_pair(&state),
                (p("C:\\a"), p("C:\\b")),
                "命じた時点では取り直さない（失敗すれば辿り着かない）"
            );
            let sent = assert_marked(&state, 1, NavSyncJobOrigin::PaneCommand);

            // 完了した（右が C:\a へ着いた）。
            NavigationController::set_path(&mut state, 1, p("C:\\a")).unwrap();
            state.ui.pane_manager.panes[1]
                .active_tab_mut()
                .in_flight_listing = None;
            NavigationController::follow_nav_sync(&mut state, hwnd(), 1, 0, sent, NavKind::Push);

            assert!(state.ui.nav_sync.as_ref().unwrap().is_absolute());
            assert_eq!(base_pair(&state), (p("C:\\a"), p("C:\\a")));
            assert_eq!(mark_of(&state, 1), None);
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "ペイン間コマンドの完了を追従の起点にしてはならない"
            );
        }

        /// 既に同じ場所なら動かないので、その場で基準を取り直す（相対から絶対へ戻す操作）。
        #[test]
        fn sync_pane_path_at_the_same_location_rebases_immediately() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            NavigationController::set_path(&mut state, 1, p("C:\\a")).unwrap();

            NavigationController::sync_pane_path(&mut state, hwnd(), true);

            assert_eq!(base_pair(&state), (p("C:\\a"), p("C:\\a")));
        }

        /// ペイン間コマンドの遷移が失敗したら、辿り着かなかった場所を基準にせず、両ペインの
        /// 実際の場所で取り直す。
        #[test]
        fn a_failed_pane_command_rebases_to_where_the_panes_actually_are() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");

            NavigationController::open_path_in_other_pane(&mut state, hwnd(), p("C:\\nowhere"));
            let sent = assert_marked(&state, 1, NavSyncJobOrigin::PaneCommand);
            // 下ごしらえの後で基準を動かしておき、取り直しが起きたことを区別できるようにする。
            state.ui.nav_sync = Some(NavSyncBase::new(p("C:\\b"), p("C:\\b\\x")));

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                hwnd(),
                ListDirCompletion {
                    job_id: sent,
                    pane_index: 1,
                    path: p("C:\\nowhere"),
                    result: Err(AppError::PathNotFound("C:\\nowhere".to_string())),
                },
            );

            assert_eq!(
                base_pair(&state),
                (p("C:\\a"), p("C:\\b")),
                "失敗したら両ペインの実際の場所を基準にすべき"
            );
            assert_eq!(mark_of(&state, 1), None);
        }

        /// 交換は両方の遷移に印を付け、それぞれの完了で実際の場所を基準にする。
        #[test]
        fn swap_marks_both_jobs_and_rebases_to_the_swapped_pair() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");

            NavigationController::swap_pane_paths(&mut state, hwnd());

            let left_job = assert_marked(&state, 0, NavSyncJobOrigin::PaneCommand);
            let right_job = assert_marked(&state, 1, NavSyncJobOrigin::PaneCommand);
            NavigationController::set_path(&mut state, 0, p("C:\\b")).unwrap();
            NavigationController::set_path(&mut state, 1, p("C:\\a")).unwrap();
            NavigationController::follow_nav_sync(
                &mut state,
                hwnd(),
                0,
                0,
                left_job,
                NavKind::Push,
            );
            NavigationController::follow_nav_sync(
                &mut state,
                hwnd(),
                1,
                0,
                right_job,
                NavKind::Push,
            );

            assert_eq!(base_pair(&state), (p("C:\\b"), p("C:\\a")));
        }

        /// トグル: 2 ペインならその時点の両ペインを基準に控える。単一ペインではオンにしないが、
        /// オフにはできる（畳む経路が切り忘れても利用者が自分で切れる）。
        #[test]
        fn toggling_captures_the_base_and_can_always_turn_off() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            state.ui.nav_sync = None;

            NavigationController::toggle_nav_sync(&mut state, hwnd());
            assert_eq!(base_pair(&state), (p("C:\\a"), p("C:\\b")));

            state.ui.pane_manager.panes.truncate(1);
            NavigationController::toggle_nav_sync(&mut state, hwnd());
            assert!(
                state.ui.nav_sync.is_none(),
                "単一ペインでもオフにはできるべき"
            );

            NavigationController::toggle_nav_sync(&mut state, hwnd());
            assert!(state.ui.nav_sync.is_none(), "単一ペインではオンにしない");
        }
    }

    /// 「もう一方のペインで開く」（#1714。#1496 と共有する合流点）。
    mod open_path_in_other_pane {
        use super::*;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, push_second_pane,
        };

        /// アクティブペイン `C:\test` / 逆ペイン `C:\` の 2 ペイン状態を作る。
        ///
        /// 列挙ジョブの受信口を返す。**ペインを整えたあとに**据えるのは、下ごしらえの
        /// `set_path` が投げた列挙が検証対象に混ざらないようにするため。
        fn dual_pane_state() -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
            let fs = Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\test", "C:\\target"]));
            let mut state = create_test_state_with_fs(fs);
            push_second_pane(&mut state);
            NavigationController::set_path(
                &mut state,
                0,
                VirtualPath::from_physical(PathBuf::from("C:\\test")),
            )
            .expect("アクティブペインを別パスへ寄せられるべき");
            let rx = attach_listing_job_manager(&mut state);
            (state, rx)
        }

        /// 渡したパスへ**逆ペインだけ**が動く。アクティブペインは動かない（#869 / #1393 と
        /// 同じ規約）。ここが逆になると、パンくずを右クリックした側の表示が飛ぶ。
        #[test]
        fn the_other_pane_navigates_to_the_given_path() {
            let (mut state, rx) = dual_pane_state();
            let target = VirtualPath::from_physical(PathBuf::from("C:\\target"));

            NavigationController::open_path_in_other_pane(
                &mut state,
                HWND(std::ptr::null_mut()),
                target.clone(),
            );

            let requested = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("逆ペインへの列挙要求が投入されるべき");
            assert_eq!(requested, target, "渡したパスへ遷移すべき");
            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "逆ペインのアクティブタブに列挙ジョブが載るべき"
            );
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "アクティブペインは動かないべき"
            );
            assert_eq!(
                state.ui.pane_manager.active_pane_index(),
                0,
                "アクティブペインは切り替わらないべき"
            );
        }

        /// **単一ペイン表示ならペインを作ってから開く**（#1496）。#1714 の初版はここで警告
        /// トーストを出して止めていたが、右クリックから辿り着いた利用者は「先に `2` を押す」
        /// 以外に進めず行き止まりになる。足りないのは器だけで、対象は呼び出し側が渡している。
        ///
        /// **アクティブペインは動かない**——ここが崩れると、「もう一方」のつもりで押した項目が
        /// 手元の表示を飛ばす。
        #[test]
        fn a_single_pane_gets_a_second_pane_and_opens_there() {
            let fs = Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\target"]));
            let mut state = create_test_state_with_fs(fs);
            assert_eq!(state.ui.pane_manager.panes.len(), 1, "前提は単一ペイン");
            let rx = attach_listing_job_manager(&mut state);
            let target = VirtualPath::from_physical(PathBuf::from("C:\\target"));

            NavigationController::open_path_in_other_pane(
                &mut state,
                HWND(std::ptr::null_mut()),
                target.clone(),
            );

            assert_eq!(
                state.ui.pane_manager.panes.len(),
                2,
                "開き先が無ければ作るべき"
            );
            assert_eq!(
                state.ui.pane_manager.active_pane_index(),
                0,
                "アクティブペインは切り替わらないべき"
            );
            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "作ったペインが列挙を始めるべき"
            );
            // **アクティブペインの場所は変わらない。** 見るのは `in_flight_listing` ではなく
            // パス——2 ペイン化そのもの（`set_dual_mode`）が全ペインを再列挙する（`1` / `2` を
            // 押したときと同じ）ので、ジョブの有無では「場所が飛んだ」と区別できない。
            assert_eq!(
                state.ui.pane_manager.panes[0].get_current_path(),
                &VirtualPath::from_physical(PathBuf::from("C:\\")),
                "アクティブペインの場所は動かないべき"
            );

            // 器を作る側（`set_dual_mode`）も初回列挙を投げるので、受信口には 2 本以上
            // 流れる。順序は完了通知の非同期性に依るため、**渡したパスが含まれること**で見る。
            let mut requested = Vec::new();
            while let Ok(path) = rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT) {
                let done = path == target;
                requested.push(path);
                if done {
                    break;
                }
            }
            assert!(
                requested.contains(&target),
                "作ったペインが渡したパスを開くべき（要求されたのは {requested:?}）"
            );
        }

        /// 逆ペインが既にその場所を開いていれば何もしない（履歴だけ伸ばさない）。
        #[test]
        fn nothing_happens_when_the_other_pane_is_already_there() {
            let (mut state, rx) = dual_pane_state();
            let already = state.ui.pane_manager.panes[1].get_current_path().clone();

            NavigationController::open_path_in_other_pane(
                &mut state,
                HWND(std::ptr::null_mut()),
                already,
            );

            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "同じ場所への再遷移は投入しないべき"
            );
            assert!(rx.try_recv().is_err(), "列挙要求が出ないべき");
        }

        /// 「もう一方」はアクティブペインの反対側。アクティブが右（index 1）のときは左
        /// （index 0）へ開く。index を決め打ちにすると、右ペインから押したときに自分自身が動く。
        #[test]
        fn the_other_pane_is_relative_to_the_active_pane() {
            let (mut state, rx) = dual_pane_state();
            state.ui.pane_manager.set_active_pane_index(1);
            let target = VirtualPath::from_physical(PathBuf::from("C:\\target"));

            NavigationController::open_path_in_other_pane(
                &mut state,
                HWND(std::ptr::null_mut()),
                target.clone(),
            );

            let requested = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("左ペインへの列挙要求が投入されるべき");
            assert_eq!(requested, target);
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "アクティブが右なら左ペインが動くべき"
            );
            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "アクティブペイン自身は動かないべき"
            );
        }
    }

    /// ロック中タブの遷移の迂回（#1395 M3）。
    mod locked_tab_diversion {
        use super::*;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, push_second_pane,
        };

        fn target() -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from("D:\\target"))
        }

        /// `divert_plan` の全分岐（#1395）。Forward / Jump の履歴位置、境界外と
        /// Replace / Settle の素通しを表で見る。Push と Back は下の結合テストでも通る。
        #[test]
        fn divert_plan_covers_every_nav_kind() {
            use crate::application::navigator::NavigationRequest;

            let p = |s: &str| VirtualPath::from_physical(PathBuf::from(s));
            let history = vec![p("C:\\a"), p("C:\\b"), p("C:\\c")];
            let req = |kind: NavKind, path: &str| NavigationRequest {
                path: p(path),
                fs: Arc::new(MockFileSystem::new(vec![])),
                kind,
                target_name: None,
                visibility: Default::default(),
            };
            // (種別, 行き先, 現在位置, 期待: None=素通し / Some(None)=履歴なし迂回 / Some(Some(i))=履歴位置 i で迂回)
            let cases: [(NavKind, &str, usize, Option<Option<usize>>); 8] = [
                (NavKind::Push, "C:\\x", 1, Some(None)),
                (NavKind::Back, "C:\\a", 1, Some(Some(0))),
                (NavKind::Back, "C:\\a", 0, None),
                (NavKind::Forward, "C:\\c", 1, Some(Some(2))),
                (NavKind::Forward, "C:\\c", 2, None),
                (NavKind::Jump(2), "C:\\c", 0, Some(Some(2))),
                (NavKind::Replace, "C:\\b", 1, None),
                (NavKind::Settle, "C:\\b", 1, None),
            ];
            for (kind, path, current, expected) in cases {
                let label = format!("{kind:?} @ {current}");
                let got = match NavigationController::divert_plan(
                    req(kind, path),
                    &history,
                    current,
                    7,
                ) {
                    PreparedDispatch::Normal(_) => None,
                    PreparedDispatch::Diverted { path: to, seed, .. } => {
                        assert_eq!(to, p(path), "{label}: 行き先");
                        Some(seed.map(|s| {
                            assert!(
                                matches!(s.origin, SeedOrigin::Divert { source_index: 7 }),
                                "{label}: 元タブの隣へ挿す"
                            );
                            assert_eq!(s.history, history, "{label}: 履歴をそのまま持ち越す");
                            s.history_index
                        }))
                    }
                };
                assert_eq!(got, expected, "{label}");
            }
        }

        /// 迂回する行き先は**ロック中のタブを基準に**組む。ルート相対の入力（`\Windows`）は
        /// そのタブのドライブで補われ、新規タブへ生の入力が渡らない。
        #[test]
        fn diverted_root_relative_input_resolves_against_the_locked_tab() {
            let mut state = create_test_state();
            {
                let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                tab.navigator
                    .relocate_without_listing(VirtualPath::from_physical(PathBuf::from(
                        "D:\\data",
                    )));
                tab.attrs.locked = true;
            }

            NavigationController::navigate_to_path(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                VirtualPath::from_physical(PathBuf::from("\\Windows")),
                None,
            );

            assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 2);
            assert_eq!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .navigator
                    .get_current_path(),
                &VirtualPath::from_physical(PathBuf::from("D:\\Windows")),
                "ルート相対はロック中タブのドライブで補う"
            );
        }

        /// ロック中タブへの Push（フォルダーを開く等）は、そのタブを動かさず新規タブへ開く。
        #[test]
        fn push_on_locked_tab_diverts_to_new_tab() {
            let mut state = create_test_state();
            state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;
            let locked_path = state.ui.pane_manager.panes[0].get_current_path().clone();
            let (locked_history_before, locked_index_before) = {
                let nav = &state.ui.pane_manager.panes[0].active_tab().navigator;
                let (h, i) = nav.get_history();
                (h.to_vec(), i)
            };

            NavigationController::navigate_to_path(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                target(),
                None,
            );

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                2,
                "移動先は新規タブとして増えるべき"
            );
            assert_eq!(
                state.ui.pane_manager.panes[0].active_tab_index(),
                1,
                "増えた新規タブがアクティブになるべき"
            );
            assert_eq!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .navigator
                    .get_current_path(),
                &target(),
                "新規タブは行き先を指すべき"
            );
            assert!(
                !state.ui.pane_manager.panes[0].active_tab().attrs.locked,
                "新規タブはロックされないべき"
            );

            let locked_tab = &state.ui.pane_manager.panes[0].tabs[0];
            assert!(locked_tab.attrs.locked, "元のロック中タブはロックのまま");
            assert_eq!(
                locked_tab.navigator.get_current_path(),
                &locked_path,
                "ロック中タブの現在地は動かさない"
            );
            let (locked_history_after, locked_index_after) = locked_tab.navigator.get_history();
            assert_eq!(locked_history_after, locked_history_before.as_slice());
            assert_eq!(
                locked_index_after, locked_index_before,
                "ロック中タブの履歴も動かさない"
            );
        }

        /// ロック中タブでの「戻る」は、履歴ごと新規タブへ持ち越して開き、元のタブの履歴位置は
        /// 動かさない。
        #[test]
        fn back_on_locked_tab_diverts_with_history() {
            let mut state = create_test_state();
            {
                let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                tab.navigator
                    .relocate_without_listing(VirtualPath::from_physical(PathBuf::from("C:\\a")));
                tab.navigator
                    .relocate_without_listing(VirtualPath::from_physical(PathBuf::from("C:\\b")));
                tab.attrs.locked = true;
            }
            let (history_before, index_before) = {
                let nav = &state.ui.pane_manager.panes[0].active_tab().navigator;
                let (h, i) = nav.get_history();
                (h.to_vec(), i)
            };
            assert!(index_before >= 1, "戻れる履歴が要る");

            NavigationController::navigate_go_back(&mut state, HWND(std::ptr::null_mut()), 0);

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                2,
                "戻る先は新規タブとして増えるべき"
            );
            let new_tab = &state.ui.pane_manager.panes[0].tabs[1];
            let (new_history, new_index) = new_tab.navigator.get_history();
            assert_eq!(
                new_history,
                history_before.as_slice(),
                "新規タブは元の履歴をそのまま持つ"
            );
            assert_eq!(new_index, index_before - 1, "新規タブの現在位置は戻り先");
            assert_eq!(
                new_tab.navigator.get_current_path(),
                &history_before[index_before - 1]
            );

            let locked_tab = &state.ui.pane_manager.panes[0].tabs[0];
            let (locked_history_after, locked_index_after) = locked_tab.navigator.get_history();
            assert_eq!(locked_history_after, history_before.as_slice());
            assert_eq!(
                locked_index_after, index_before,
                "ロック中タブの history index は不変"
            );
        }

        /// 逃がした「戻る」（`divert_plan` が積む `SelectionRestore::default()`）でも、行き先の
        /// フォルダーに記憶したカーソル位置（#1405）があれば代わりに使う。セルフレビューで
        /// 見つかった穴——記憶が無い空のヒントが常に `Some` で積まれるため、無条件に記憶へ
        /// 差し替えないと記憶は絶対に効かない。
        #[test]
        fn back_on_locked_tab_uses_remembered_cursor_when_no_selection_to_carry() {
            let mut state = create_test_state();
            {
                let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                tab.navigator
                    .relocate_without_listing(VirtualPath::from_physical(PathBuf::from("C:\\a")));
                tab.navigator
                    .relocate_without_listing(VirtualPath::from_physical(PathBuf::from("C:\\b")));
                tab.attrs.locked = true;
            }
            let key = VirtualPath::from_physical(PathBuf::from("C:\\a")).to_canonical_url();
            state.services.history_manager.record_cursor(
                key,
                crate::domain::config::SavedCursorPosition {
                    name: "remembered.txt".to_string(),
                    index: None,
                    scroll_offset: None,
                },
            );
            let _rx = attach_listing_job_manager(&mut state);

            NavigationController::navigate_go_back(&mut state, HWND(std::ptr::null_mut()), 0);

            let new_tab = &state.ui.pane_manager.panes[0].tabs[1];
            let restore = new_tab
                .pending_selection
                .as_ref()
                .expect("投入できたジョブに紐づく復帰ヒントがあるべき")
                .restore
                .clone();
            assert_eq!(
                restore.name.as_deref(),
                Some("remembered.txt"),
                "複製元/迂回元に採れる選択が無いので記憶したカーソル位置を使うべき"
            );
        }

        /// 同一パスの再列挙（refresh）はロックを見ずに従来どおりそのタブで行う——迂回しない。
        #[test]
        fn refresh_on_locked_tab_is_not_diverted() {
            let mut state = create_test_state();
            state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;

            NavigationController::navigate_refresh(&mut state, 0, None);

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "refresh はタブを増やさない"
            );
        }

        /// システム由来の退避専用 `navigate_to_path_as_fallback` は、ロック中タブでもそのタブ
        /// 自身へ要求を投入する（迂回しない）。
        #[test]
        fn fallback_navigation_bypasses_lock() {
            let mut state = create_test_state();
            state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;
            let _rx = attach_listing_job_manager(&mut state);

            NavigationController::navigate_to_path_as_fallback(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                target(),
                None,
            );

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "システム由来の退避は新規タブを作らない"
            );
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "そのタブ自身へ列挙を投入するべき"
            );
        }

        /// 非アクティブペインのロック中タブへの遷移を迂回しても、アクティブペインは動かさない。
        #[test]
        fn divert_into_inactive_pane_keeps_active_pane() {
            let mut state = create_test_state();
            push_second_pane(&mut state);
            state.ui.pane_manager.set_active_pane_index(0);
            state.ui.pane_manager.panes[1].active_tab_mut().attrs.locked = true;

            NavigationController::navigate_to_path(
                &mut state,
                HWND(std::ptr::null_mut()),
                1,
                target(),
                None,
            );

            assert_eq!(
                state.ui.pane_manager.panes[1].tabs.len(),
                2,
                "対象ペインにタブが増える"
            );
            assert_eq!(
                state.ui.pane_manager.active_pane_index(),
                0,
                "アクティブペインは動かさない"
            );
        }

        /// ロック中タブでも、行き先が今いる場所そのものなら新規タブを作らない（同じ場所のタブが
        /// 増えるだけになるため）。
        #[test]
        fn navigating_to_current_path_on_locked_tab_is_not_diverted() {
            let mut state = create_test_state();
            state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;
            let here = state.ui.pane_manager.panes[0].get_current_path().clone();

            NavigationController::navigate_to_path(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                here,
                None,
            );

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "現在地への移動では新規タブを作らない"
            );
        }

        /// 対照: ロック無しのタブは通常どおりその場で移動する（迂回しない）。
        #[test]
        fn unlocked_tab_navigates_in_place() {
            let mut state = create_test_state();

            NavigationController::navigate_to_path(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                target(),
                None,
            );

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "ロック無しでは新規タブを作らない"
            );
        }
    }
}
