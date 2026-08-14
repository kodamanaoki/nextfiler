//! アイテム状態オーバーレイ（#479）の走査の起動と取り込み。
//!
//! [`OverlayProviderRegistry`] への問い合わせは**必ず背景スレッド**で行う。Git のプロバイダーは
//! `git` を起動するし、将来のクラウド/VCS プロバイダーはネットワークへ出る——`Path::exists()`
//! ひとつで SMB が 47 秒ブロックした #1198 と同じ理由で、UI スレッドから呼んではならない。
//! 結果は [`AppMessage::OverlayStatesScanned`] で戻し、UI スレッドは表へ入れて描き直すだけ。
//!
//! # 走査の単位はフォルダー
//!
//! 結果は `dir_key` をキーに保持していてペインには依らないので、同じフォルダーを何ペインが
//! 表示していても**投入は 1 本**にする。そのぶん対象の項目は、そのフォルダーを表示している
//! **全ペインぶんを合併**する。1 ペインの一覧だけを見ると、別のペインだけが再列挙されて新しい
//! 項目を持っている場合（片方だけ F5 した直後など）にその項目が走査対象から外れ、そのペインの
//! 行にだけバッジが出ない。
//!
//! # 同じフォルダーへ二重に走らせない（ただし要求は捨てない）
//!
//! 走査を起こす経路は「列挙の完了」「起動直後」「テーマ/設定の再適用」の 3 つあり、短い間に
//! 重なって呼ばれる。ディスク容量の問い合わせ（#1192）と同じく**進行中のディレクトリを印で
//! 押さえて**、同じフォルダーへ 2 本目を起こさない。印は [`ScanTicket`] の `Drop` で下りるので、
//! スレッドを起こせなかった場合にも残らない。
//!
//! **押さえた要求は覚えておき、完了後に 1 回だけ走らせ直す**（ホームの読み込み #681 と同じ形）。
//! 捨てると、走査中に同じフォルダーが**再列挙**されたとき——F5・ファイル操作の完了は全ペインを
//! 再列挙する——その要求だけが落ちる。走り終えた側は「今もこのフォルダーを表示している」としか
//! 見ないので、**再列挙より前の Git 状態**を次の更新まで出し続けることになる（例: 新規作成した
//! ファイルに未追跡バッジが付かない）。覚えた要求がある結果は、古いと分かっているので取り込まず
//! に捨て、集め直す。
//!
//! # 途中で止めないこと
//!
//! 走査は中断しない。1 ディレクトリぶんの I/O は
//! [`OverlayProvider::begin`](crate::application::overlay_provider::OverlayProvider::begin) の
//! 1 回に閉じており（アイテムごとの問い合わせは表引きだけ）、その 1 回は外部プロセスの中なので
//! どのみち中断できない。移動した後に届いた結果は [`OverlayController::handle_scanned`] が
//! **受け取ってから捨てる**（表示中でないディレクトリの結果は入れない）。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::WindowState;
use crate::application::overlay_provider::OverlayStates;
use crate::domain::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::itemviews::overlay_badges::dir_key;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use windows::Win32::Foundation::HWND;

/// 走査の進行中・保留中の印（#479）。キーは [`dir_key`]。
#[derive(Default)]
struct ScanMarks {
    /// 走査中のディレクトリ。
    in_flight: HashSet<String>,
    /// 走査中に届いた再走査要求。**完了後に 1 回だけ**走らせ直す。
    ///
    /// 何回要求が来ても走らせ直すのは 1 回で足りる（毎回その時点の一覧を集め直すため）。
    pending: HashSet<String>,
}

/// 進行中の走査（#479）。
#[derive(Default)]
pub struct OverlayScanState {
    marks: Arc<Mutex<ScanMarks>>,
}

/// 進行中の走査 1 件を表す引換券。**`Drop` で印が下りる**（#1192 の `ProbeTicket` と同じ形）。
pub(crate) struct ScanTicket {
    key: String,
    marks: Arc<Mutex<ScanMarks>>,
}

impl Drop for ScanTicket {
    fn drop(&mut self) {
        if let Ok(mut marks) = self.marks.lock() {
            marks.in_flight.remove(&self.key);
        }
    }
}

impl OverlayScanState {
    /// `key` の走査を始めてよいなら引換券を返す。
    ///
    /// 既に走っていれば `None` を返し、**要求は保留として覚える**
    /// （[`take_pending`](Self::take_pending) が完了後に返す）。覚えずに捨てると、走査中に
    /// 起きた再列挙の結果が反映されない（モジュールドキュメント参照）。
    fn begin(&self, key: &str) -> Option<ScanTicket> {
        let mut marks = self.marks.lock().ok()?;
        if !marks.in_flight.insert(key.to_string()) {
            marks.pending.insert(key.to_string());
            return None;
        }
        Some(ScanTicket {
            key: key.to_string(),
            marks: Arc::clone(&self.marks),
        })
    }

    /// 走査中に `key` への再走査要求があったか。**印は取り出して消す**（1 回だけ効く）。
    fn take_pending(&self, key: &str) -> bool {
        self.marks
            .lock()
            .map(|mut marks| marks.pending.remove(key))
            .unwrap_or(false)
    }
}

pub struct OverlayController;

impl OverlayController {
    /// 当該ペインのアクティブタブが表示しているフォルダーの状態を背景で集める。
    ///
    /// **列挙が確定した後に呼ぶこと**（`apply_items_to_pane` の末尾）。走査はモデルが持つ
    /// 全項目（絞り込みで隠れているものも含む）に対して行うので、途中の一覧に対して呼ぶと
    /// その時点の項目ぶんしか状態が載らない。
    pub fn refresh_for_pane(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let dir = pane.active_tab().navigator.get_current_path().clone();
        Self::refresh_dir(state, &dir);
    }

    /// 表示中の各フォルダーの状態を背景で集める。
    ///
    /// 起動直後（HWND 確定後）とテーマ/設定の再適用から呼ぶ。設定でバッジを後から有効にした
    /// ときも、次のフォルダー移動を待たずに出る。
    pub fn refresh_all_panes(state: &mut WindowState) {
        for dir in Self::distinct_active_dirs(state) {
            Self::refresh_dir(state, &dir);
        }
    }

    /// 1 フォルダーぶんの走査を起こす。**走査の単位はペインではなくフォルダー**。
    ///
    /// 走査結果は `dir_key` をキーに保持していてペインには依らないので、同じフォルダーを
    /// 何ペインが表示していても投入は 1 本でよい（畳まないと、2 本目が毎回 `pending` を立てて
    /// 結果を捨てて走らせ直す往復が終わらない）。そのぶん**対象の項目は、そのフォルダーを
    /// 表示している全ペインぶんを合併する**——1 ペインの一覧だけを見ると、別のペインだけが
    /// 再列挙されて新しい項目を持っている場合にその項目が走査対象から外れ、そのペインの行に
    /// だけバッジが出ない（PR#1300 レビュー 3 巡目）。
    ///
    /// 次のいずれかなら何もしない: バッジが無効（設定オフ・ハイコントラスト）／プロバイダー
    /// 未登録／結果の届け先が未確定／一覧が空／同じフォルダーを走査中。
    fn refresh_dir(state: &mut WindowState, dir: &VirtualPath) {
        if !state.ui.overlay_badges.is_active() || state.services.overlay_providers.is_empty() {
            return;
        }
        // 結果の届け先が無いなら走らせない。走らせても通知は捨てられるうえ、印が立っている間は
        // 届け先が確定した後の走査まで抑止してしまう。
        let Some(hwnd) = state.ui.main_window else {
            return;
        };
        let key = dir_key(dir);
        // **一覧を集める前に**印を取る。走査を起こす経路は重なって呼ばれるので、抑止される側で
        // 全項目のクローンだけ作って捨てることになる（巨大フォルダーでは UI スレッドの無駄）。
        let Some(ticket) = state.ui.overlay_scan.begin(&key) else {
            return; // 同じフォルダーを走査中。
        };
        let items = Self::items_shown_in(state, &key);
        if items.is_empty() {
            return; // `ticket` はここで落ち、印も下りる。
        }

        let registry = Arc::clone(&state.services.overlay_providers);
        Self::spawn_scan(registry, dir.clone(), items, key, ticket, hwnd.0 as isize);
    }

    /// `key` のフォルダーを表示している全ペインのアクティブタブの項目を合併する。
    ///
    /// 絞り込み（#642）で隠れている項目も含めて集める。隠れているだけの項目に状態を載せて
    /// おかないと、絞り込みを解いた瞬間だけバッジの無い一覧が出る。
    ///
    /// 重複はパスで畳む。同じフォルダーを表示していてもモデルの新しさはペインごとに違いうる
    /// （片方だけ F5 した直後など）ので、**どれか 1 つを選ぶのではなく全部を足す**。
    fn items_shown_in(state: &WindowState, key: &str) -> Vec<FileItem> {
        let mut by_path: HashMap<PathBuf, FileItem> = HashMap::new();
        for pane in &state.ui.pane_manager.panes {
            let tab = pane.active_tab();
            if dir_key(tab.navigator.get_current_path()) != key {
                continue;
            }
            let Some(lv) = tab.list_view.as_ref() else {
                continue;
            };
            lv.for_each_unfiltered_item(&mut |item| {
                by_path
                    .entry(item.path.clone())
                    .or_insert_with(|| item.clone());
            });
        }
        by_path.into_values().collect()
    }

    /// アクティブタブが表示しているフォルダー（重複なし）。走査の投入単位。
    fn distinct_active_dirs(state: &WindowState) -> Vec<VirtualPath> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut dirs = Vec::new();
        for pane in &state.ui.pane_manager.panes {
            let dir = pane.active_tab().navigator.get_current_path();
            if seen.insert(dir_key(dir)) {
                dirs.push(dir.clone());
            }
        }
        dirs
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
                // シェルへ触るプロバイダー（将来のクラウド同期状態等）が COM を使えるようにする。
                // Git のプロバイダーは使わないが、初期化は安価で、プロバイダーごとに書くと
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
    /// 次の 2 つは取り込まない:
    ///
    /// - **走査中に移動していた**。今どのタブも表示していないフォルダーの結果を入れても誰も
    ///   見ないうえ、表だけが育つ。
    /// - **走査中に同じフォルダーが再列挙されていた**（保留の印がある）。この結果は再列挙より
    ///   前の状態なので、入れると古いバッジが次の更新まで残る。捨てて集め直す。
    pub fn handle_scanned(state: &mut WindowState, scanned_dir: String, states: OverlayStates) {
        // 印は結果の採否に関わらず必ず落とす（表示していないフォルダーへ走らせ直さない）。
        let superseded = state.ui.overlay_scan.take_pending(&scanned_dir);
        let displayed = Self::displayed_dirs(state);
        if !displayed.contains(&scanned_dir) {
            return;
        }
        if superseded {
            Self::refresh_dir_by_key(state, &scanned_dir);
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

    /// `key` のフォルダーへ走査を掛け直す。走査中に来た再列挙の要求を、走り終えた後に
    /// 消化するための入口。
    ///
    /// 掛け直しは 1 本（[`refresh_dir`](Self::refresh_dir)）で、対象の項目はそのフォルダーを
    /// 表示している全ペインぶんの合併になる。
    fn refresh_dir_by_key(state: &mut WindowState, key: &str) {
        let Some(dir) = Self::distinct_active_dirs(state)
            .into_iter()
            .find(|dir| dir_key(dir) == key)
        else {
            return; // どのペインも表示していない（呼び出し側が確認済みなので通常は来ない）。
        };
        Self::refresh_dir(state, &dir);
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

    /// 走査中に押さえた要求を覚えていること。捨てると、走査中に起きた再列挙の結果が
    /// 次の更新まで反映されない。
    #[test]
    fn a_suppressed_request_is_remembered_once() {
        let scan = OverlayScanState::default();
        let ticket = scan.begin("c:/repo");
        assert!(!scan.take_pending("c:/repo"), "まだ要求は来ていない");

        // 走査中に 2 回要求が来ても、走らせ直すのは 1 回で足りる。
        assert!(scan.begin("c:/repo").is_none());
        assert!(scan.begin("c:/repo").is_none());
        drop(ticket);

        assert!(scan.take_pending("c:/repo"), "押さえた要求を覚えていない");
        assert!(
            !scan.take_pending("c:/repo"),
            "印が消えていない（何度も走らせ直す）"
        );
        // 押さえられなかったフォルダーには印が立たない。
        assert!(!scan.take_pending("c:/other"));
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

    /// 走査中に同じフォルダーが再列挙されていたら、走り終えた結果は**取り込まない**こと
    /// （PR#1300 レビュー P2）。取り込むと、F5 やファイル操作の完了で一覧が変わったのに
    /// 再列挙より前の Git 状態が次の更新まで残る（新規作成したファイルに未追跡バッジが
    /// 付かない、など）。
    #[test]
    fn a_result_superseded_by_a_relisting_is_not_applied() {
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
        let items = vec![item("C:", "a.txt")];
        let mut registry = OverlayProviderRegistry::new();
        registry.register(Arc::new(AlwaysModified));
        let states = registry.scan(&here_path, &items);

        // 走査中に同じフォルダーの再列挙が来た状況を作る（1 本目の印を立てたまま 2 本目を要求）。
        let ticket = state.ui.overlay_scan.begin(&here);
        assert!(ticket.is_some());
        assert!(
            state.ui.overlay_scan.begin(&here).is_none(),
            "押さえられていない"
        );
        drop(ticket);

        OverlayController::handle_scanned(&mut state, here.clone(), states.clone());
        assert!(
            decorate_in(&badges, &here, &items[0]).overlays.is_empty(),
            "再列挙に追い越された結果を取り込んでいる"
        );

        // 保留の印は 1 回で消える。次に届いた結果は通常どおり取り込む。
        OverlayController::handle_scanned(&mut state, here.clone(), states);
        assert_eq!(decorate_in(&badges, &here, &items[0]).overlays.len(), 1);
    }

    /// 走査の単位はペインではなくフォルダーであること（PR#1300 レビュー 2 巡目）。
    ///
    /// 畳まないと、2 ペインが同じフォルダーを表示しているときに 2 本目の要求が毎回 `pending` を
    /// 立て、完了のたびに結果を捨てて走らせ直す往復が終わらない（結果が一度も適用されないまま
    /// `git` を回し続ける）。別々のフォルダーなら畳まないことも同時に見る（畳みすぎの逆向きの
    /// 守り）。
    #[test]
    fn one_scan_per_folder_not_per_pane() {
        use crate::application::navigator::NavKind;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, nav_commit, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state); // 2 ペインとも `C:\`
        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert_eq!(
            OverlayController::distinct_active_dirs(&state).len(),
            1,
            "同じフォルダーの 2 ペインへ二重に走査を掛けている"
        );

        let fs = state.services.file_system.clone();
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .begin_navigation(nav_commit("D:\\work", fs, NavKind::Push));
        assert_eq!(
            OverlayController::distinct_active_dirs(&state).len(),
            2,
            "別フォルダーのペインまで畳んでいる"
        );
    }

    /// 走査の対象は、そのフォルダーを表示している**全ペインの項目の合併**であること
    /// （PR#1300 レビュー 3 巡目）。
    ///
    /// どれか 1 ペインの一覧だけを見ると、別のペインだけが再列挙されて新しい項目を持っている
    /// 場合（片方だけ F5 した直後など）にその項目が走査対象から外れ、そのペインの行にだけ
    /// バッジが出ない。しかも保留の印は消えているので、次の更新まで直らない。
    #[test]
    fn the_scan_covers_items_from_every_pane_showing_the_folder() {
        use crate::presentation::windows::window_state::DirectoryListingController;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_mock_list_view, create_test_state, push_second_pane,
        };
        use crate::tests::mocks::ui_mock::MockListView;

        let mut state = create_test_state();
        push_second_pane(&mut state); // 2 ペインとも `C:\`
        let here = dir_key(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .navigator
                .get_current_path(),
        );

        // ペイン 0 は再列挙前の一覧、ペイン 1 だけが新しい項目を持っている。
        attach_mock_list_view(&mut state);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(Box::new(MockListView::new()));
        let old = vec![item("C:", "old.txt")];
        let fresh = vec![item("C:", "old.txt"), item("C:", "brand-new.txt")];
        DirectoryListingController::apply_items_to_pane(&mut state, 0, old, None, true)
            .expect("ペイン 0 の一覧");
        DirectoryListingController::apply_items_to_pane(&mut state, 1, fresh, None, true)
            .expect("ペイン 1 の一覧");

        let names: HashSet<String> = OverlayController::items_shown_in(&state, &here)
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert!(
            names.contains("brand-new.txt"),
            "新しい項目を持つペインの一覧が走査対象から外れている: {names:?}"
        );
        assert!(names.contains("old.txt"), "{names:?}");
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
