//! アイテム状態オーバーレイ（#479）の走査の起動と取り込み。
//!
//! [`OverlayProviderRegistry`] への問い合わせは**必ず背景スレッド**で行う。Git のプロバイダは
//! `git` を起動するし、将来のクラウド/VCS プロバイダはネットワークへ出る——`Path::exists()`
//! ひとつで SMB が 47 秒ブロックした #1198 と同じ理由で、UI スレッドから呼んではならない。
//! 結果は [`AppMessage::OverlayStatesScanned`] で戻し、UI スレッドは表へ入れて描き直すだけ。
//!
//! # 同じフォルダーへ二重に走らせない
//!
//! 走査を起こす経路は「列挙の完了」「起動直後」「テーマ/設定の再適用」の 3 つあり、短い間に
//! 重なって呼ばれる。ディスク容量の問い合わせ（#1192）と同じく**進行中のディレクトリを印で
//! 押さえて**、同じフォルダーへ 2 本目を起こさない。印は [`ScanTicket`] の `Drop` で下りるので、
//! スレッドを起こせなかった場合にも残らない。
//!
//! # 途中で止めないこと
//!
//! 走査は中断しない。1 ディレクトリぶんの I/O は
//! [`OverlayProvider::begin`](crate::application::overlay_provider::OverlayProvider::begin) の
//! 1 回に閉じており（アイテムごとの問い合わせは表引きだけ）、その 1 回は外部プロセスの中なので
//! どのみち中断できない。移動した後に届いた結果は [`OverlayController::handle_scanned`] が
//! **受け取ってから捨てる**（表示中でないディレクトリの結果は入れない）。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use super::WindowState;
use crate::application::overlay_provider::OverlayStates;
use crate::domain::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::itemviews::overlay_badges::dir_key;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use windows::Win32::Foundation::HWND;

/// 進行中の走査（#479）。キーは [`dir_key`]。
#[derive(Default)]
pub struct OverlayScanState {
    in_flight: Arc<Mutex<HashSet<String>>>,
}

/// 進行中の走査 1 件を表す引換券。**`Drop` で印が下りる**（#1192 の `ProbeTicket` と同じ形）。
pub(crate) struct ScanTicket {
    key: String,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

impl Drop for ScanTicket {
    fn drop(&mut self) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.remove(&self.key);
        }
    }
}

impl OverlayScanState {
    /// `key` の走査を始めてよいなら引換券を返す。既に走っていれば `None`。
    fn begin(&self, key: &str) -> Option<ScanTicket> {
        let inserted = self
            .in_flight
            .lock()
            .map(|mut set| set.insert(key.to_string()))
            .unwrap_or(false);
        inserted.then(|| ScanTicket {
            key: key.to_string(),
            in_flight: Arc::clone(&self.in_flight),
        })
    }
}

pub struct OverlayController;

impl OverlayController {
    /// 当該ペインのアクティブタブが表示しているフォルダーの状態を背景で集める。
    ///
    /// **列挙が確定した後に呼ぶこと**（`apply_items_to_pane` の末尾）。走査はモデルが持つ
    /// 全項目（絞り込みで隠れているものも含む）に対して行うので、途中の一覧に対して呼ぶと
    /// その時点の項目ぶんしか状態が載らない。
    ///
    /// 次のいずれかなら何もしない: バッジが無効（設定オフ・ハイコントラスト）／プロバイダ
    /// 未登録／一覧が空／同じフォルダーを走査中。
    pub fn refresh_for_pane(state: &mut WindowState, pane_index: usize) {
        if !state.ui.overlay_badges.is_active() || state.services.overlay_providers.is_empty() {
            return;
        }
        // 結果の届け先が無いなら走らせない。走らせても通知は捨てられるうえ、印が立っている間は
        // 届け先が確定した後の走査まで抑止してしまう。
        let Some(hwnd) = state.ui.main_window else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let tab = pane.active_tab();
        let dir = tab.navigator.get_current_path().clone();
        let key = dir_key(&dir);
        // **一覧を集める前に**印を取る。走査を起こす経路は重なって呼ばれるので、抑止される側で
        // 全項目のクローンだけ作って捨てることになる（巨大フォルダーでは UI スレッドの無駄）。
        let Some(ticket) = state.ui.overlay_scan.begin(&key) else {
            return; // 同じフォルダーを走査中。
        };
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };
        // 絞り込み（#642）で隠れている項目も含めて集める。隠れているだけの項目に状態を載せて
        // おかないと、絞り込みを解いた瞬間だけバッジの無い一覧が出る。
        let mut items: Vec<FileItem> = Vec::new();
        lv.for_each_unfiltered_item(&mut |item| items.push(item.clone()));
        if items.is_empty() {
            return; // `ticket` はここで落ち、印も下りる。
        }

        let registry = Arc::clone(&state.services.overlay_providers);
        Self::spawn_scan(registry, dir, items, key, ticket, hwnd.0 as isize);
    }

    /// 全ペインへ [`refresh_for_pane`](Self::refresh_for_pane) を掛ける。
    ///
    /// 起動直後（HWND 確定後）とテーマ/設定の再適用から呼ぶ。設定でバッジを後から有効にした
    /// ときも、次のフォルダー移動を待たずに出る。
    pub fn refresh_all_panes(state: &mut WindowState) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            Self::refresh_for_pane(state, pane_index);
        }
    }

    /// 走査を背景スレッドで走らせ、結果を [`AppMessage::OverlayStatesScanned`] で戻す。
    fn spawn_scan(
        registry: Arc<crate::application::overlay_provider::OverlayProviderRegistry>,
        dir: VirtualPath,
        items: Vec<FileItem>,
        key: String,
        ticket: ScanTicket,
        hwnd_raw: isize,
    ) {
        let spawned = std::thread::Builder::new()
            .name("nf-overlay-scan".to_string())
            .spawn(move || {
                // シェルへ触るプロバイダ（将来のクラウド同期状態等）が COM を使えるようにする。
                // Git のプロバイダは使わないが、初期化は安価で、プロバイダごとに書くと
                // 忘れたものだけが静かに失敗する。
                let _com = crate::infrastructure::com_scope::ComScope::new();
                let states = registry.scan(&dir, &items);
                // 先に印を下ろす。UI が結果を受けて次の走査を起こせるようにしてから通知する。
                drop(ticket);
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::OverlayStatesScanned {
                            dir_key: key,
                            states: Box::new(states),
                        },
                    );
                }
            })
            .is_ok();
        if !spawned {
            log::warn!("[overlay] 走査スレッドを起こせなかった");
            // `ticket` はムーブ済みでここへは来ない（`spawn` が失敗すればクロージャごと
            // 落ちて Drop が走る）ため、印は自動で下りる。
        }
    }

    /// 背景で集めた状態を表へ取り込む（[`AppMessage::OverlayStatesScanned`]）。
    ///
    /// 走査中に移動していたら**捨てる**。今どのタブも表示していないフォルダーの結果を
    /// 入れても誰も見ないうえ、表だけが育つ。
    pub fn handle_scanned(state: &mut WindowState, scanned_dir: String, states: OverlayStates) {
        let displayed = Self::displayed_dirs(state);
        if !displayed.contains(&scanned_dir) {
            return;
        }
        state
            .ui
            .overlay_badges
            .set_states(scanned_dir.clone(), states);
        // どのタブも表示しなくなったフォルダーの結果を落とす。タブを渡り歩くたびに
        // 積み上がると、長く使うほど表が育つ。
        state.ui.overlay_badges.retain_dirs(&displayed);
        Self::invalidate_views_showing(state, &scanned_dir);
    }

    /// いずれかのペイン・タブが今表示しているフォルダーの [`dir_key`] 一式。
    fn displayed_dirs(state: &WindowState) -> HashSet<String> {
        state
            .ui
            .pane_manager
            .panes
            .iter()
            .flat_map(|pane| pane.tabs.iter())
            .map(|tab| dir_key(tab.navigator.get_current_path()))
            .collect()
    }

    /// `scanned_dir` を表示しているアクティブタブのビューを描き直す。
    ///
    /// 非アクティブタブは描かれていないので触らない（次に表へ切り替えたときに、装飾器が
    /// 同じ表を読んで新しい状態で描く）。
    fn invalidate_views_showing(state: &WindowState, scanned_dir: &str) {
        for pane in &state.ui.pane_manager.panes {
            let tab = pane.active_tab();
            if dir_key(tab.navigator.get_current_path()) != scanned_dir {
                continue;
            }
            if let Some(lv) = tab.list_view.as_ref() {
                lv.invalidate();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::OverlayCorner;
    use crate::application::overlay_provider::{
        OverlayProvider, OverlayProviderRegistry, OverlaySession,
    };
    use crate::domain::error::AppError;
    use crate::domain::file_system::FileType;
    use crate::domain::overlay_state::OverlayState;
    use crate::presentation::itemviews::overlay_badges::OverlayBadgeState;
    use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
    use std::path::PathBuf;

    fn dir(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
    }

    fn item(dir: &str, name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("{dir}\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    struct AlwaysModified;
    struct AlwaysModifiedSession;

    impl OverlaySession for AlwaysModifiedSession {
        fn state(&self, _item: &FileItem) -> Option<OverlayState> {
            Some(OverlayState::Modified)
        }
    }

    impl OverlayProvider for AlwaysModified {
        fn id(&self) -> &'static str {
            "always"
        }
        fn corner(&self) -> OverlayCorner {
            OverlayCorner::BottomRight
        }
        fn begin(&self, _dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError> {
            Ok(Some(Box::new(AlwaysModifiedSession)))
        }
    }

    #[test]
    fn a_second_scan_of_the_same_folder_is_not_started() {
        // 走査を起こす経路は 3 つあり短い間に重なる。押さえないと同じフォルダーに対して
        // `git` が何本も立つ。
        let scan = OverlayScanState::default();
        let first = scan.begin("c:/repo");
        assert!(first.is_some(), "1 本目は起きる");
        assert!(
            scan.begin("c:/repo").is_none(),
            "同じフォルダーへ 2 本目が起きている"
        );
        // 別フォルダーは独立して起こせる。
        assert!(scan.begin("c:/other").is_some());

        drop(first);
        assert!(scan.begin("c:/repo").is_some(), "完了後に再開できない");
    }

    #[test]
    fn a_dropped_ticket_releases_the_mark() {
        // スレッドを起こせなかったときも印が残らないこと。残るとそのフォルダーは
        // 二度と走査されない。
        let scan = OverlayScanState::default();
        drop(scan.begin("c:/repo"));
        assert!(
            scan.begin("c:/repo").is_some(),
            "起こせなかった走査の印が残っている"
        );
    }

    /// 走査中に移動していたら結果を捨てること（#1192 の `a_result_from_a_place_we_left_is_
    /// discarded` と同じ規則）。捨てないと、今いる場所と無関係なフォルダーの結果が表へ入り、
    /// 同名のファイルが並ぶだけで別フォルダーの状態が出る。
    #[test]
    fn a_result_from_a_folder_we_left_is_discarded() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state(); // アクティブは `C:\`
        state.ui.overlay_badges.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &crate::domain::config::AppConfig::default(),
        );
        let badges = state.ui.overlay_badges.clone();
        let here_path = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        let here = dir_key(&here_path);
        let left = dir_key(&dir("C:\\left"));
        let items = vec![item("C:", "a.txt")];
        let mut registry = OverlayProviderRegistry::new();
        registry.register(Arc::new(AlwaysModified));
        let states = registry.scan(&here_path, &items);

        // どのタブも表示していないフォルダーの結果は入らない。
        OverlayController::handle_scanned(&mut state, left.clone(), states.clone());
        assert!(decorate_in(&badges, &left, &items[0]).overlays.is_empty());

        // 表示中のフォルダーの結果は入る。
        OverlayController::handle_scanned(&mut state, here.clone(), states);
        assert_eq!(decorate_in(&badges, &here, &items[0]).overlays.len(), 1);
    }

    /// 表示中のフォルダーの結果を入れるついでに、誰も見ていないフォルダーの結果を落とすこと。
    /// タブを渡り歩くたびに積み上がると、長く使うほど表が育つ。
    #[test]
    fn applying_a_result_also_drops_folders_nobody_shows() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        state.ui.overlay_badges.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &crate::domain::config::AppConfig::default(),
        );
        let badges = state.ui.overlay_badges.clone();
        let here_path = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        let here = dir_key(&here_path);
        let stale_path = dir("C:\\stale");
        let stale = dir_key(&stale_path);
        let stale_items = vec![item("C:\\stale", "a.txt")];
        let mut registry = OverlayProviderRegistry::new();
        registry.register(Arc::new(AlwaysModified));
        // 過去に走査した（が、今はどのタブも表示していない）フォルダーの結果を残しておく。
        badges.set_states(stale.clone(), registry.scan(&stale_path, &stale_items));
        assert_eq!(
            decorate_in(&badges, &stale, &stale_items[0]).overlays.len(),
            1
        );

        let here_items = vec![item("C:", "b.txt")];
        OverlayController::handle_scanned(
            &mut state,
            here.clone(),
            registry.scan(&here_path, &here_items),
        );

        assert!(
            decorate_in(&badges, &stale, &stale_items[0])
                .overlays
                .is_empty(),
            "誰も表示していないフォルダーの結果が残っている"
        );
        assert_eq!(
            decorate_in(&badges, &here, &here_items[0]).overlays.len(),
            1
        );
    }

    /// `dir` を表示しているモデルの装飾器を通した結果。
    fn decorate_in(
        badges: &OverlayBadgeState,
        dir: &str,
        item: &FileItem,
    ) -> crate::application::item_model::ItemRoles {
        let mut roles = crate::application::item_model::ItemRoles::default();
        crate::application::item_model::RowDecorator::decorate(
            &badges.decorator(dir.to_string()),
            item,
            &mut roles,
        );
        roles
    }

    #[test]
    fn a_scan_result_shows_up_through_the_decorator() {
        // 走査 → 表 → 装飾器 の一続きが繋がっていること。
        let badges = OverlayBadgeState::new();
        badges.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &crate::domain::config::AppConfig::default(),
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(Arc::new(AlwaysModified));

        let items = vec![item("C:\\repo", "a.txt")];
        let states = registry.scan(&dir("C:\\repo"), &items);
        // 表のキーは `dir_key`（= `VirtualPath` の正準 URL）。生のパス文字列とは別物なので、
        // 入れる側と引く側で必ず同じ関数を通す。
        let key = dir_key(&dir("C:\\repo"));
        badges.set_states(key.clone(), states);

        assert_eq!(decorate_in(&badges, &key, &items[0]).overlays.len(), 1);
    }
}
