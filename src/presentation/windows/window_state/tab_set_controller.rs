//! タブセット（#1396）——両ペインのタブ構成に名前を付けて保存し、後から開き直す。
//!
//! 永続化は [`TabSetRepository`](crate::infrastructure::tab_set_repository::TabSetRepository)
//! （`tab_sets.toml`）。ここは「今の窓 → [`TabSet`]」（[`capture`]）と
//! 「[`TabSet`] → 今の窓」（[`TabSetController::apply`]）の 2 方向を持つ。
//!
//! # 保存する範囲と基準
//!
//! 両ペインのタブ（パス・ロック #1395）・各ペインのアクティブタブ・1 / 2 ペイン・アクティブ
//! ペイン。**どのタブを残すかは終了時のセッション保存と同じ**（`compute_pane_save_fields`
//! ＝`filter_local_tabs` の基準）で、ログインや接続が要る場所（クラウド・SFTP 等）と
//! `search://` は落とす——開き直すときに複数タブぶんのログインを保留する口が無い
//! （`pending_cloud_nav` は 1 件）。右ペインだけが残ったときに左へ繰り上げる規則も同じ。
//!
//! # 適用の合流点
//!
//! 置き換え（[`TabSetMode::Replace`]）と追記（[`TabSetMode::Append`]）は
//! [`TabSetController::apply`] 1 本を通る。タブは
//! [`append_tab_with_attrs`](crate::presentation::keyboard::tab_ops::append_tab_with_attrs)
//! で末尾へ足し、旧タブは
//! [`close_tabs`](crate::presentation::keyboard::tab_ops::close_tabs) で閉じる。

use super::layout_controller::{SavedTab, compute_pane_save_fields};
use super::startup_tabs::{StartupTabs, saved_tabs};
use super::{LayoutController, WindowState};
use crate::infrastructure::tab_set_repository::{TabSet, TabSetPane};
use crate::presentation::keyboard::tab_ops::{
    TabFocus, activate_tab, append_tab_with_attrs, close_tabs, close_tabs_unrecorded,
};
use windows::Win32::Foundation::HWND;

/// タブセットの開き方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabSetMode {
    /// 今のタブをセットのタブで置き換える。ペイン数もセットに合わせる。**ロック中の旧タブは
    /// 残る**（`close_tabs` がロック中を除外する）。
    Replace,
    /// 今のタブの後ろへセットのタブを足す。アクティブタブは動かさない。
    Append,
}

/// [`capture`] の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    pub set: TabSet,
    /// 保存できない場所だったため落としたタブの枚数（利用者へ知らせる）。
    pub excluded: usize,
}

/// 今の窓のタブ構成を `name` のタブセットとして取り出す。残せるタブが 1 枚も無ければ `None`。
pub fn capture(state: &WindowState, name: &str) -> Option<Captured> {
    let panes = &state.ui.pane_manager.panes;
    let left = panes.first()?;
    let left_all = left.get_tab_paths_with_attrs();
    let right_all: Option<(Vec<SavedTab>, usize)> = panes
        .get(1)
        .map(|p| (p.get_tab_paths_with_attrs(), p.active_tab_index()));
    capture_from(
        name,
        &left_all,
        left.active_tab_index(),
        right_all
            .as_ref()
            .map(|(tabs, idx)| (tabs.as_slice(), *idx)),
        state.ui.pane_manager.active_pane_index(),
    )
}

/// [`capture`] の本体（ペインから読み出した値だけで決まる部分）。
fn capture_from(
    name: &str,
    left_all: &[SavedTab],
    left_active: usize,
    right: Option<(&[SavedTab], usize)>,
    active_pane: usize,
) -> Option<Captured> {
    let total = left_all.len() + right.map_or(0, |(tabs, _)| tabs.len());
    let fields = compute_pane_save_fields(left_all, left_active, right);

    let left = pane_of(
        fields.left_tabs?,
        fields.left_active_tab_index,
        fields.left_locked_tabs,
    );
    let right = fields.right_tabs.map(|tabs| {
        pane_of(
            tabs,
            fields.right_active_tab_index,
            fields.right_locked_tabs,
        )
    });
    let saved = left.tabs.len() + right.as_ref().map_or(0, |p| p.tabs.len());
    let dual = right.is_some();
    // 片側へ縮退したら残るのは左だけなので、アクティブペインも 0 へ倒す。
    let active_pane = if dual { active_pane.min(1) } else { 0 };
    let panes = std::iter::once(left).chain(right).collect();
    Some(Captured {
        set: TabSet {
            name: name.to_string(),
            dual,
            active_pane,
            panes,
        },
        excluded: total.saturating_sub(saved),
    })
}

fn pane_of(tabs: Vec<String>, active: Option<usize>, locked: Option<Vec<usize>>) -> TabSetPane {
    TabSetPane {
        tabs,
        active: active.unwrap_or(0),
        locked: locked.unwrap_or_default(),
    }
}

/// タブセットを開くペインごとのタブ列へ組む。規則は起動時の復元と同じ
/// （[`saved_tabs`]——ロックの範囲外は無視・アクティブの範囲外は 0）。
///
/// 返すのは 0〜2 ペインぶん。`dual = false` なら右は読まない。タブが 1 枚も無いペインは
/// 落とす（手で編集されたファイルで左が空なら、右が左へ繰り上がる）。
pub fn to_startup_tabs(set: &TabSet) -> Vec<StartupTabs> {
    let take = if set.dual { 2 } else { 1 };
    set.panes
        .iter()
        .take(take)
        .filter_map(|pane| saved_tabs(&pane.tabs, &pane.locked, Some(pane.active)))
        .collect()
}

pub struct TabSetController;

impl TabSetController {
    /// タブセットを今の窓へ適用する。開けるタブが 1 枚も無ければ何もせず `false`。
    ///
    /// 各ペインでは**セットのタブを末尾へ足してから旧タブを閉じる**。この順にするのは:
    ///
    /// - `close_tabs` は「ペインの全タブ」を閉じる要求を拒否する（最後の 1 枚は残す）ので、
    ///   先に閉じると旧タブが 1 枚残る。
    /// - ロック中の旧タブ（#1395）は `close_tabs` が除外するので自然に残り、セットのタブより
    ///   前に並ぶ。
    ///
    /// 閉じる前にセットのアクティブタブへ切り替える——アクティブが閉じる対象に入らないので、
    /// `close_tabs` の「閉じた後にどれを選ぶか」の設定（#1992）に左右されない。
    ///
    /// ペイン数:
    ///
    /// - 置き換えはセットに合わせる。2 → 1 ペインは右ペインを丸ごと畳む（ロックは効かない。
    ///   単一ペイン化はロックの対象外という #1395 の仕様どおり）。
    /// - 追記は 2 ペインのセットを 1 ペインの窓へ開くときだけ 2 ペインにする。1 ペインの
    ///   セットはアクティブペインへ足す。
    ///
    /// 2 ペイン化で右ペインに自動でできる 1 枚目（アクティブペインの現在地）は、追記でも
    /// 旧タブとして閉じる——利用者が開いたタブではない。
    pub fn apply(state: &mut WindowState, window: HWND, set: &TabSet, mode: TabSetMode) -> bool {
        let groups = to_startup_tabs(set);
        if groups.is_empty() {
            return false;
        }
        let want_dual = groups.len() >= 2;
        let was_dual = state.ui.pane_manager.panes.len() >= 2;

        let change_mode = match mode {
            TabSetMode::Replace => want_dual != was_dual,
            TabSetMode::Append => want_dual && !was_dual,
        };
        if change_mode {
            LayoutController::set_pane_mode(state, window, want_dual);
        }

        // (ペイン, 足すタブ列, 閉じる旧タブの枚数)。
        let plan: Vec<(usize, StartupTabs, usize)> = match mode {
            TabSetMode::Replace => groups
                .into_iter()
                .enumerate()
                .map(|(pane_index, tabs)| {
                    let old = tab_count(state, pane_index);
                    (pane_index, tabs, old)
                })
                .collect(),
            TabSetMode::Append if want_dual => groups
                .into_iter()
                .enumerate()
                .map(|(pane_index, tabs)| {
                    // いま作った右ペインの 1 枚目だけは閉じる（上の doc）。
                    let old = if change_mode && pane_index == 1 {
                        tab_count(state, pane_index)
                    } else {
                        0
                    };
                    (pane_index, tabs, old)
                })
                .collect(),
            TabSetMode::Append => {
                let active = state.ui.pane_manager.active_pane_index();
                groups
                    .into_iter()
                    .take(1)
                    .map(|tabs| (active, tabs, 0))
                    .collect()
            }
        };

        for (pane_index, tabs, old) in plan {
            let first = tab_count(state, pane_index);
            let active = tabs.active_index;
            for tab in tabs.tabs {
                unsafe { append_tab_with_attrs(state, window, pane_index, tab) };
            }
            // 追記は既存のペインのアクティブタブを動かさない。切り替えるのは旧タブを閉じる
            // （＝表示中のタブが消える）ときだけ。
            if old > 0 {
                unsafe {
                    activate_tab(
                        state,
                        window,
                        pane_index,
                        first + active,
                        TabFocus::KeepUnlessHidden,
                    );
                    // いま作った右ペインの 1 枚目は利用者が開いたタブではないので、閉じたタブの
                    // 記録（#1343）には残さない——残すと「閉じたタブを開き直す」がそれを返す。
                    // 一度 `close_tabs` で積んでから `pop_closed_tab` で取り除くと、履歴が上限
                    // （`CLOSED_TAB_HISTORY_LIMIT`）に達しているとき最古の本物の記録を押し出して
                    // しまうため、`close_tabs_unrecorded` で最初から記録しない（#1417 のタブ移動と
                    // 同じ理由）。
                    if change_mode && want_dual && pane_index == 1 {
                        close_tabs_unrecorded(
                            state,
                            window,
                            pane_index,
                            &(0..old).collect::<Vec<_>>(),
                        );
                    } else {
                        close_tabs(state, window, pane_index, &(0..old).collect::<Vec<_>>());
                    }
                }
            }
        }

        if mode == TabSetMode::Replace {
            let last = state.ui.pane_manager.panes.len().saturating_sub(1);
            LayoutController::focus_pane(state, window, set.active_pane.min(last));
        }
        true
    }
}

impl TabSetController {
    /// タブセットの保存を要求する（[`ModalDialogKind::TabSetSave`] の配送先, #1396）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    ///
    /// 1. **開く前**——保存できるタブが無い、またはリポジトリが未配線なら開かず終わる
    ///    （警告トーストは即時トースト経路のみなので、モーダルの外で出す）。開けるなら
    ///    既存名一覧とダイアログに要る `Arc` 類を値で取る。
    /// 2. **モーダル中**——借用ゼロ。名前を入力させ、既存名と完全一致すれば上書き確認を挟む。
    /// 3. **閉じた後**——`capture` を**取り直して**もう一度呼ぶ（モーダル中にタブ構成が
    ///    変わりうるため）。書き込みは [`commit_save`]（読み直し・壊れた原本の扱い・件数の上限）。
    ///
    /// [`ModalDialogKind::TabSetSave`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TabSetSave
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn handle_save(window: HWND) {
        use super::popup_host;
        use crate::presentation::components::toast_notification::ToastOptions;

        // --- 1. 開く前 ---
        struct SavePrep {
            existing_names: Vec<String>,
            font: windows::Win32::Graphics::Gdi::HFONT,
            dialog_service:
                std::sync::Arc<dyn crate::presentation::dialogs::service::DialogService>,
            history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        }

        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(repo) = state.services.tab_set_repository.clone() else {
            return;
        };
        if capture(state, "").is_none() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-tab-set-nothing-to-save"
                )));
            }
            return;
        }
        let prep = SavePrep {
            existing_names: repo.load().0.into_iter().map(|s| s.name).collect(),
            font: state.ui.theme_state.ui_font.unwrap_or_default(),
            dialog_service: state.services.dialog_service.clone(),
            history_manager: state.services.history_manager.clone(),
            registered_folder_manager: state.services.registered_folder_manager.clone(),
        };

        // --- 2. モーダル中: 借用ゼロ ---
        let name = prep
            .dialog_service
            .show_input_dialog(
                window,
                crate::fl!("tab-set-save-title").as_str(),
                "",
                prep.existing_names.clone(),
                prep.font,
                prep.history_manager,
                prep.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {e}");
                None
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(name) = name else {
            return;
        };
        if prep.existing_names.iter().any(|existing| existing == &name) {
            let confirmed = prep.dialog_service.show_confirm_dialog(
                Some(window),
                &crate::fl!("confirmation-title"),
                &crate::fl!("tab-set-overwrite-confirm", name = name.clone()),
            );
            if !confirmed {
                return;
            }
        }

        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let toast = match commit_save(&repo, capture(state, &name)) {
            SaveOutcome::Saved { excluded: 0 } => {
                ToastOptions::success(crate::fl!("toast-tab-set-saved", name = name.clone()))
            }
            SaveOutcome::Saved { excluded } => ToastOptions::success(crate::fl!(
                "toast-tab-set-saved-excluded",
                name = name.clone(),
                count = excluded
            )),
            SaveOutcome::NothingToSave => {
                ToastOptions::warning(crate::fl!("toast-tab-set-nothing-to-save"))
            }
            SaveOutcome::LimitReached => {
                ToastOptions::warning(crate::fl!("toast-tab-set-limit", count = TAB_SET_LIMIT))
            }
            SaveOutcome::Failed => ToastOptions::error(crate::fl!("toast-tab-set-save-failed")),
        };
        if let Some(manager) = &mut state.ui.toast_manager {
            manager.show(toast);
        }
    }

    /// タブセットの削除を確認して実行する（[`ModalDialogKind::TabSetDelete`] の配送先, #1396）。
    ///
    /// 借用は 2 区間——確認だけなので「閉じた後」に取り直して読み書きする 1 回で済む。
    ///
    /// [`ModalDialogKind::TabSetDelete`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TabSetDelete
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn handle_delete(window: HWND, name: String) {
        use super::popup_host;
        use crate::presentation::components::toast_notification::ToastOptions;

        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(repo) = state.services.tab_set_repository.clone() else {
            return;
        };
        let dialog_service = state.services.dialog_service.clone();

        // --- モーダル中: 借用ゼロ ---
        let confirmed = dialog_service.show_confirm_dialog(
            Some(window),
            &crate::fl!("confirmation-title"),
            &crate::fl!("tab-set-delete-confirm", name = name.clone()),
        );
        if !confirmed {
            return;
        }

        // --- 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let toast = if commit_delete(&repo, &name) {
            ToastOptions::success(crate::fl!("toast-tab-set-deleted", name = name.clone()))
        } else {
            ToastOptions::error(crate::fl!("toast-tab-set-save-failed"))
        };
        if let Some(manager) = &mut state.ui.toast_manager {
            manager.show(toast);
        }
    }
}

/// 保存できるタブセットの最大件数。一覧のポップアップの帯（`TAB_SET_CMD_CAPACITY`）に
/// 載る数に合わせる——超えて保存できると、溢れた分は開くことも削除することもできない
/// （`upsert` は新しい名前を末尾へ足すので、溢れるのは常に新しく保存したもの）。
pub const TAB_SET_LIMIT: usize = crate::presentation::components::menu::TAB_SET_CMD_CAPACITY;

/// [`commit_save`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveOutcome {
    Saved {
        excluded: usize,
    },
    /// 保存できるタブが 1 枚も無い（ダイアログ中にタブが変わった場合も含む）。
    NothingToSave,
    /// 新しい名前で、既に [`TAB_SET_LIMIT`] 件ある。同名の上書きは件数が増えないので通す。
    LimitReached,
    /// 読めない・壊れた原本を退避できない・書き込みに失敗した。ファイルは書き換えていない。
    Failed,
}

/// 保存の後半（ダイアログを閉じた後）。読み直し → 件数の上限 → 上書き or 追加 → 書き込み。
fn commit_save(
    repo: &crate::infrastructure::tab_set_repository::TabSetRepository,
    captured: Option<Captured>,
) -> SaveOutcome {
    use crate::infrastructure::tab_set_repository::{find, upsert};

    let Some(captured) = captured else {
        return SaveOutcome::NothingToSave;
    };
    let Ok(mut sets) = repo.load_for_update() else {
        return SaveOutcome::Failed;
    };
    if find(&sets, &captured.set.name).is_none() && sets.len() >= TAB_SET_LIMIT {
        return SaveOutcome::LimitReached;
    }
    upsert(&mut sets, captured.set);
    match repo.save(&sets) {
        Ok(()) => SaveOutcome::Saved {
            excluded: captured.excluded,
        },
        Err(e) => {
            log::error!("Failed to save tab set: {e:?}");
            SaveOutcome::Failed
        }
    }
}

/// 削除の後半（確認を閉じた後）。書き換えられたら `true`（名前が既に無くても一覧は正しい
/// 状態なので `true`）。
fn commit_delete(
    repo: &crate::infrastructure::tab_set_repository::TabSetRepository,
    name: &str,
) -> bool {
    let Ok(mut sets) = repo.load_for_update() else {
        return false;
    };
    crate::infrastructure::tab_set_repository::remove(&mut sets, name);
    match repo.save(&sets) {
        Ok(()) => true,
        Err(e) => {
            log::error!("Failed to delete tab set: {e:?}");
            false
        }
    }
}

fn tab_count(state: &WindowState, pane_index: usize) -> usize {
    state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .map_or(0, |pane| pane.tabs.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::components::specs::TabControlOperation;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, push_second_pane,
    };
    use crate::presentation::windows::window_state::tab::TabAttributes;
    use crate::tests::mocks::MockTabControl;
    use std::sync::{Arc, Mutex};

    fn null_hwnd() -> HWND {
        HWND(std::ptr::null_mut())
    }

    fn saved(paths: &[&str], locked_at: &[usize]) -> Vec<SavedTab> {
        paths
            .iter()
            .enumerate()
            .map(|(i, p)| {
                (
                    p.to_string(),
                    TabAttributes {
                        locked: locked_at.contains(&i),
                    },
                )
            })
            .collect()
    }

    fn pane(tabs: &[&str], active: usize, locked: &[usize]) -> TabSetPane {
        TabSetPane {
            tabs: tabs.iter().map(|s| s.to_string()).collect(),
            active,
            locked: locked.to_vec(),
        }
    }

    fn set(dual: bool, active_pane: usize, panes: Vec<TabSetPane>) -> TabSet {
        TabSet {
            name: "A".to_string(),
            dual,
            active_pane,
            panes,
        }
    }

    /// ペインのタブを開いている場所の並びで返す。
    fn paths_of(state: &WindowState, pane_index: usize) -> Vec<VirtualPath> {
        state.ui.pane_manager.panes[pane_index]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect()
    }

    fn vps(paths: &[&str]) -> Vec<VirtualPath> {
        paths.iter().map(|p| VirtualPath::from_string(p)).collect()
    }

    /// ペインへ帯のモックを据え、錠表示の観測口を返す。
    fn attach_tab_bar(state: &mut WindowState, pane_index: usize) -> Arc<Mutex<Vec<bool>>> {
        let pane = &mut state.ui.pane_manager.panes[pane_index];
        let mut tc = Box::new(MockTabControl::new());
        for i in 0..pane.tabs.len() {
            tc.insert_tab(i, "t", None);
        }
        let locked = tc.locked.clone();
        pane.tab_control = Some(tc);
        locked
    }

    /// 2 ペインのロック・アクティブ・アクティブペインを落とさず取り出す。
    #[test]
    fn capture_keeps_the_active_position_among_duplicate_paths() {
        // 同じ場所を 2 枚開いて 2 枚目（ロック中）を選んで保存 → 開き直すと 2 枚目が選ばれる。
        let left = saved(&["C:\\work", "C:\\work"], &[1]);
        let got = capture_from("A", &left, 1, None, 0).unwrap();
        assert_eq!(got.set.panes[0].active, 1);
    }

    #[test]
    fn capture_keeps_tabs_locks_active_and_dual() {
        let left = saved(&["C:\\a", "C:\\b", "C:\\c"], &[1]);
        let right = saved(&["D:\\x", "D:\\y"], &[]);
        let got = capture_from("A", &left, 2, Some((&right, 1)), 1).unwrap();
        assert_eq!(got.excluded, 0);
        assert_eq!(
            got.set,
            set(
                true,
                1,
                vec![
                    pane(&["C:\\a", "C:\\b", "C:\\c"], 2, &[1]),
                    pane(&["D:\\x", "D:\\y"], 1, &[])
                ]
            )
        );
    }

    /// 保存できない場所（`search://`・UNC）は落として数える。ロック index は詰めた後の
    /// 並びで数える（起動時の保存と同じ規則）。
    #[test]
    fn capture_excludes_non_local_tabs_and_counts_them() {
        let left = saved(
            &["C:\\a", "search://C:/?q=x", "\\\\server\\share", "C:\\b"],
            &[3],
        );
        let got = capture_from("A", &left, 3, None, 0).unwrap();
        assert_eq!(got.excluded, 2);
        assert_eq!(
            got.set,
            set(false, 0, vec![pane(&["C:\\a", "C:\\b"], 1, &[1])])
        );
    }

    /// 全部落ちたら保存しない。
    #[test]
    fn capture_returns_none_when_nothing_is_local() {
        let left = saved(&["search://C:/?q=x"], &[]);
        assert_eq!(capture_from("A", &left, 0, None, 0), None);
    }

    /// 右ペインだけ残ったら左へ繰り上げ、1 ペインのセットになる（起動時の保存と同じ）。
    #[test]
    fn capture_right_only_promotes_to_left() {
        let left = saved(&["search://C:/?q=x"], &[]);
        let right = saved(&["D:\\x", "D:\\y"], &[0]);
        let got = capture_from("A", &left, 0, Some((&right, 1)), 1).unwrap();
        assert_eq!(got.excluded, 1);
        assert_eq!(
            got.set,
            set(false, 0, vec![pane(&["D:\\x", "D:\\y"], 1, &[0])])
        );
    }

    /// 手で編集されたファイルの範囲外 index で panic せず、ロックは無視・アクティブは 0。
    /// `dual = false` なら右は読まない。
    #[test]
    fn to_startup_tabs_ignores_out_of_range_locks_and_clamps_active() {
        let s = set(
            false,
            0,
            vec![
                pane(&["C:\\a", "C:\\b"], 9, &[1, 7]),
                pane(&["D:\\x"], 0, &[]),
            ],
        );
        let groups = to_startup_tabs(&s);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].active_index, 0);
        let locks: Vec<bool> = groups[0].tabs.iter().map(|t| t.attrs.locked).collect();
        assert_eq!(locks, vec![false, true]);
    }

    /// 置き換え: 未ロックの旧タブは閉じ、ロック中の旧タブは残ってセットのタブより前に並ぶ。
    #[test]
    fn replace_closes_old_unlocked_tabs_and_keeps_locked() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_string("E:\\locked"));
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = true;

        let s = set(false, 0, vec![pane(&["F:\\a", "F:\\b"], 0, &[])]);
        assert!(TabSetController::apply(
            &mut state,
            null_hwnd(),
            &s,
            TabSetMode::Replace
        ));

        assert_eq!(paths_of(&state, 0), vps(&["E:\\locked", "F:\\a", "F:\\b"]));
    }

    /// 同じ場所の旧タブへ合流しない（合流すると、その旧タブが直後に閉じられてセットのタブが
    /// 欠ける）。
    #[test]
    fn replace_does_not_merge_into_existing_tab_with_same_path() {
        let mut state = create_test_state();
        // 旧タブは `C:\`（create_test_state の 1 枚目）。セットにも `C:\` がある。
        let s = set(false, 0, vec![pane(&["C:\\", "F:\\b"], 0, &[])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Replace);
        assert_eq!(paths_of(&state, 0), vps(&["C:\\", "F:\\b"]));
    }

    /// 置き換え後のアクティブタブはセットの指定どおり。ロック中の旧タブが前に残っていても
    /// ずれない。
    #[test]
    fn replace_activates_saved_active_tab() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].tabs[0].attrs.locked = true;
        let s = set(false, 0, vec![pane(&["F:\\a", "F:\\b", "F:\\c"], 2, &[])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Replace);
        let pane = &state.ui.pane_manager.panes[0];
        assert_eq!(
            pane.active_tab().navigator.get_current_path(),
            &VirtualPath::from_string("F:\\c")
        );
    }

    /// 追記: 既存タブの後ろへ足し、アクティブタブは動かさない。
    #[test]
    fn append_keeps_current_active_tab() {
        let mut state = create_test_state();
        let s = set(false, 0, vec![pane(&["F:\\a", "F:\\b"], 1, &[])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Append);
        assert_eq!(paths_of(&state, 0), vps(&["C:\\", "F:\\a", "F:\\b"]));
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 0);
    }

    /// 1 ペインのセットの追記は**アクティブペイン**へ足す。
    #[test]
    fn append_single_set_goes_to_the_active_pane() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(1);
        let s = set(false, 0, vec![pane(&["F:\\a"], 0, &[])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Append);
        assert_eq!(paths_of(&state, 0), vps(&["C:\\"]));
        assert_eq!(paths_of(&state, 1), vps(&["C:\\", "F:\\a"]));
    }

    /// セットのロックはモデルだけでなく帯（錠の表示）へも届く（#1395 の教訓——帯へ
    /// 押し込まないと、モデルは locked なのに帯は × のまま）。
    #[test]
    fn applied_locks_reach_the_tab_bar() {
        let mut state = create_test_state();
        let bar = attach_tab_bar(&mut state, 0);
        let s = set(false, 0, vec![pane(&["F:\\a", "F:\\b"], 0, &[1])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Append);
        let pane = &state.ui.pane_manager.panes[0];
        assert!(pane.tabs[2].attrs.locked);
        assert!(!pane.tabs[1].attrs.locked);
        assert_eq!(*bar.lock().unwrap(), vec![false, false, true]);
    }

    /// 2 ペインのセットは 1 ペインの窓を 2 ペインにし、右ペインへ自動でできる 1 枚目は残さない。
    #[test]
    fn dual_set_switches_single_pane_to_dual() {
        let mut state = create_test_state();
        let s = set(
            true,
            1,
            vec![pane(&["F:\\a"], 0, &[]), pane(&["G:\\x", "G:\\y"], 1, &[])],
        );
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Replace);
        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert_eq!(paths_of(&state, 0), vps(&["F:\\a"]));
        assert_eq!(paths_of(&state, 1), vps(&["G:\\x", "G:\\y"]));
        assert_eq!(state.ui.pane_manager.panes[1].active_tab_index(), 1);
        assert_eq!(state.ui.pane_manager.active_pane_index(), 1);
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            1,
            "記録に入るのは左の旧タブだけ（右に自動でできた 1 枚は利用者が開いたタブではない）"
        );
    }

    /// 追記でも、2 ペイン化で右にできた 1 枚目は利用者が開いたタブではないので閉じる。
    #[test]
    fn append_dual_set_drops_the_auto_created_right_tab() {
        let mut state = create_test_state();
        let s = set(
            true,
            0,
            vec![pane(&["F:\\a"], 0, &[]), pane(&["G:\\x"], 0, &[])],
        );
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Append);
        assert_eq!(paths_of(&state, 0), vps(&["C:\\", "F:\\a"]));
        assert_eq!(paths_of(&state, 1), vps(&["G:\\x"]));
        assert!(
            state.ui.pane_manager.closed_tabs().is_empty(),
            "自動でできた 1 枚は閉じたタブの記録にも残さない"
        );
    }

    /// 1 ペインのセットで置き換えると 2 ペインの窓は 1 ペインへ畳む。
    #[test]
    fn single_set_replace_collapses_to_single() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        let s = set(false, 0, vec![pane(&["F:\\a"], 0, &[])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Replace);
        assert_eq!(state.ui.pane_manager.panes.len(), 1);
        assert_eq!(paths_of(&state, 0), vps(&["F:\\a"]));
    }

    // ---- 保存と削除（ダイアログを挟む経路）----

    use crate::infrastructure::tab_set_repository::TabSetRepository;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
    use crate::tests::mocks::{MockDialogService, MockFileSystem};
    use crate::tests::modal_pump::with_modal_pump;

    /// 一時ディレクトリの `tab_sets.toml` を配線した状態と、ダイアログのモックを返す。
    fn state_with_repo() -> (
        tempfile::TempDir,
        Arc<TabSetRepository>,
        WindowState,
        Arc<MockDialogService>,
    ) {
        let dir = tempfile::tempdir().expect("一時ディレクトリを作れるはず");
        let repo = Arc::new(TabSetRepository::new(dir.path().join("tab_sets.toml")));
        let (mut state, dialogs) =
            create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
        state.services.tab_set_repository = Some(repo.clone());
        (dir, repo, state, dialogs)
    }

    fn names(repo: &TabSetRepository) -> Vec<String> {
        repo.load().0.into_iter().map(|s| s.name).collect()
    }

    fn run_save(state: &mut WindowState) {
        with_modal_pump(state, |_, w| unsafe { TabSetController::handle_save(w) });
    }

    fn run_delete(state: &mut WindowState, name: &str) {
        let name = name.to_string();
        with_modal_pump(state, |_, w| unsafe {
            TabSetController::handle_delete(w, name)
        });
    }

    /// 名前の前後の空白は落として保存する。保存されるのは今のタブ構成。
    #[test]
    fn save_trims_the_name_and_writes_the_current_tabs() {
        let (_dir, repo, mut state, dialogs) = state_with_repo();
        dialogs.push_input_result(Some("  作業  ".to_string()));
        run_save(&mut state);

        let (sets, _) = repo.load();
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].name, "作業");
        assert_eq!(sets[0].panes.len(), 1);
        assert!(
            dialogs.confirm_calls.lock().unwrap().is_empty(),
            "新しい名前は確認しない"
        );
    }

    /// 空白だけの名前・キャンセルでは何も書かない。
    #[test]
    fn save_with_a_blank_name_or_cancel_writes_nothing() {
        let (dir, _repo, mut state, dialogs) = state_with_repo();
        dialogs.push_input_result(Some("   ".to_string()));
        run_save(&mut state);
        dialogs.push_input_result(None);
        run_save(&mut state);
        assert!(!dir.path().join("tab_sets.toml").exists());
    }

    /// 既存の名前と**完全一致**したときだけ上書きを確認し、断られたら書かない。大文字小文字が
    /// 違うだけの名前は別のタブセット。
    #[test]
    fn save_confirms_only_on_an_exact_name_match() {
        let (_dir, repo, mut state, dialogs) = state_with_repo();
        dialogs.push_input_result(Some("Work".to_string()));
        run_save(&mut state);
        let before = std::fs::read_to_string(_dir.path().join("tab_sets.toml")).unwrap();

        // 同名 → 確認 → 断る: ファイルは変わらない。
        state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_string("E:\\other"));
        dialogs.push_input_result(Some("Work".to_string()));
        dialogs.confirm_results.lock().unwrap().push_back(false);
        run_save(&mut state);
        assert_eq!(dialogs.confirm_calls.lock().unwrap().len(), 1);
        assert_eq!(
            std::fs::read_to_string(_dir.path().join("tab_sets.toml")).unwrap(),
            before
        );

        // 同名 → 確認 → 承諾: その場で置き換わる（件数は増えない）。
        dialogs.push_input_result(Some("Work".to_string()));
        dialogs.confirm_results.lock().unwrap().push_back(true);
        run_save(&mut state);
        let (sets, _) = repo.load();
        assert_eq!(names(&repo), vec!["Work"]);
        assert_eq!(sets[0].panes[0].tabs.len(), 2);

        // 大文字小文字違いは別の名前: 確認せず追加する。
        dialogs.push_input_result(Some("work".to_string()));
        run_save(&mut state);
        assert_eq!(dialogs.confirm_calls.lock().unwrap().len(), 2);
        assert_eq!(names(&repo), vec!["Work", "work"]);
    }

    /// 削除は確認を承諾したときだけ、その名前の 1 件だけを消す。
    #[test]
    fn delete_removes_only_the_confirmed_set() {
        let (_dir, repo, mut state, dialogs) = state_with_repo();
        for name in ["A", "B"] {
            dialogs.push_input_result(Some(name.to_string()));
            run_save(&mut state);
        }

        dialogs.confirm_results.lock().unwrap().push_back(false);
        run_delete(&mut state, "A");
        assert_eq!(names(&repo), vec!["A", "B"], "断ったら消さない");

        dialogs.confirm_results.lock().unwrap().push_back(true);
        run_delete(&mut state, "A");
        assert_eq!(names(&repo), vec!["B"]);
    }

    fn captured_named(name: &str) -> Option<Captured> {
        Some(Captured {
            set: set(false, 0, vec![pane(&["C:\\"], 0, &[])]).with_name(name),
            excluded: 0,
        })
    }

    impl TabSet {
        fn with_name(mut self, name: &str) -> Self {
            self.name = name.to_string();
            self
        }
    }

    /// 上限（ポップアップの帯に載る数）を超える**新しい名前**は保存しない——超えて保存できると
    /// 溢れた分は開くことも削除することもできない。同名の上書きは件数が増えないので通す。
    #[test]
    fn save_beyond_the_limit_is_refused_but_overwrite_passes() {
        let (_dir, repo, _state, _dialogs) = state_with_repo();
        let full: Vec<TabSet> = (0..TAB_SET_LIMIT)
            .map(|i| captured_named(&format!("s{i}")).unwrap().set)
            .collect();
        repo.save(&full).unwrap();

        assert_eq!(
            commit_save(&repo, captured_named("new")),
            SaveOutcome::LimitReached
        );
        assert_eq!(names(&repo).len(), TAB_SET_LIMIT);
        assert_eq!(
            commit_save(&repo, captured_named("s0")),
            SaveOutcome::Saved { excluded: 0 }
        );
    }

    /// 読めないファイルには書かない（空の一覧から書き直すと他のタブセットが消える）。
    #[test]
    fn save_and_delete_refuse_to_write_over_an_unreadable_file() {
        let (dir, repo, _state, _dialogs) = state_with_repo();
        std::fs::create_dir(dir.path().join("tab_sets.toml")).unwrap();
        assert_eq!(commit_save(&repo, captured_named("A")), SaveOutcome::Failed);
        assert!(!commit_delete(&repo, "A"));
        assert!(dir.path().join("tab_sets.toml").is_dir(), "原本に触らない");
    }

    /// 保存できるタブが残っていなければ（ダイアログ中にタブが変わった場合も）書かない。
    #[test]
    fn save_with_nothing_capturable_writes_nothing() {
        let (dir, repo, _state, _dialogs) = state_with_repo();
        assert_eq!(commit_save(&repo, None), SaveOutcome::NothingToSave);
        assert!(!dir.path().join("tab_sets.toml").exists());
    }

    /// 開けるタブが無いセットでは何もしない。
    #[test]
    fn empty_set_is_not_applied() {
        let mut state = create_test_state();
        let s = set(false, 0, vec![pane(&[], 0, &[])]);
        assert!(!TabSetController::apply(
            &mut state,
            null_hwnd(),
            &s,
            TabSetMode::Replace
        ));
        assert_eq!(paths_of(&state, 0), vps(&["C:\\"]));
    }
}
