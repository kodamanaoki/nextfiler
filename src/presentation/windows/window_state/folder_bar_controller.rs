//! 登録フォルダー常設バー（#1431）の中身の同期と、バーからの要求の処理。
//!
//! # 中身の同期
//!
//! 登録フォルダーは全窓で 1 つの [`RegisteredFolderManager`] を共有し（#798）、変更の経路は
//! 多い（`register-folder`・項目の右クリック・設定ダイアログ・クラウド接続・SharePoint・
//! 設定のインポート）。各経路にバーの更新を覚えさせる代わりに、manager が中身の変わるたびに
//! 世代を進め（[`RegisteredFolderManager::generation`]）、ここが世代を照合して食い違ったときだけ
//! 張り替える。照合は安いので、呼び出しが重なっても害は無い。呼ぶ契機は
//! `AppMessage::RegisteredFoldersChanged`（変更した側が全窓へ broadcast）と `WM_ACTIVATE`
//! （設定ダイアログを Cancel してもメモリ上の変更は残るので、その取りこぼしを拾う）。
//!
//! # 宛先の確かめ方
//!
//! バーからの要求は「登録の index」と「その index を数えた世代」の組で届く。投函から処理までの
//! 間に一覧が変わると、同じ index が別のフォルダーを指しうる。[`Self::resolve`] は世代が一致する
//! ときだけパスを返し、食い違えば要求を捨ててバーを張り替える（別のフォルダーへ移動するより、
//! 1 回空振りするほうが害が小さい）。ドロップの宛先（`DropDestination::RegisteredFolder`）も
//! 同じ関数で確かめる。
//!
//! [`RegisteredFolderManager`]: crate::application::registered_folder_manager::RegisteredFolderManager
//! [`RegisteredFolderManager::generation`]: crate::application::registered_folder_manager::RegisteredFolderManager::generation

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::FolderBarItem;
use crate::presentation::windows::window_state::NavigationController;
use windows::Win32::Foundation::HWND;

pub struct FolderBarController;

impl FolderBarController {
    /// 登録フォルダーを変えた側が呼ぶ。全窓へ `RegisteredFoldersChanged` を投函し、各窓が
    /// [`Self::sync`] で張り替える（自窓も投函で受ける——呼び出し元はたいてい `&mut WindowState`
    /// を握った途中なので、その場で張り替えずメッセージループへ戻してからにする）。
    pub fn notify_changed() {
        crate::presentation::windows::window_registry::broadcast(|| {
            crate::presentation::windows::main_window::app_message::AppMessage::RegisteredFoldersChanged
        });
    }

    /// バーの中身を登録フォルダーの今の一覧へ合わせる。世代が同じなら何もしない。
    pub fn sync(state: &mut WindowState) {
        let manager = state.services.registered_folder_manager.clone();
        let Some(bar) = state.ui.ui_components.folder_bar.as_mut() else {
            return;
        };
        if bar.generation() == Some(manager.generation()) {
            return;
        }
        let (generation, folders) = manager.snapshot();
        let items = folders
            .iter()
            .map(|f| FolderBarItem {
                label: f.display_label(),
                path: f.path.clone(),
            })
            .collect();
        bar.set_folders(generation, items);
    }

    /// 登録 `index` のパス。`generation` が今の一覧の世代と食い違えば `None`（同期もし直す）。
    pub fn resolve(state: &mut WindowState, index: usize, generation: u64) -> Option<VirtualPath> {
        let (current, folders) = state.services.registered_folder_manager.snapshot();
        if current != generation {
            Self::sync(state);
            return None;
        }
        folders
            .get(index)
            .map(|f| VirtualPath::from_string(&f.path))
    }

    /// 登録 `index` の表示名（`display_label()`）。世代が食い違えば `None`（同期はしない——
    /// ドラッグ中に毎回呼ばれるので、張り替えは `resolve` 側の契機に任せる）。
    pub fn label(state: &WindowState, index: usize, generation: u64) -> Option<String> {
        let (current, folders) = state.services.registered_folder_manager.snapshot();
        (current == generation)
            .then(|| folders.get(index).map(|f| f.display_label()))
            .flatten()
    }

    /// ボタンが押された。`new_tab` なら新しいタブ、そうでなければアクティブペインで移動する。
    pub fn on_activated(
        state: &mut WindowState,
        window: HWND,
        index: usize,
        generation: u64,
        new_tab: bool,
    ) {
        let Some(path) = Self::resolve(state, index, generation) else {
            return;
        };
        Self::open(state, window, path, new_tab);
    }

    /// `path` を開く。移動は登録フォルダーダイアログ（`file_ops.rs`）と同じ合流点を通る。
    fn open(state: &mut WindowState, window: HWND, path: VirtualPath, new_tab: bool) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        if new_tab {
            // #1418 の合流点。設定 `new_tab_find_existing`（#1712）もそのまま効く。
            // SAFETY: `window` はメインウィンドウ（呼び出し側はいずれも `wnd_proc` の配送か
            // `popup_host` の閉じた後の区間）。パンくずの右クリックと同じ呼び方。
            unsafe {
                crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
                    state, window, pane_index, path,
                );
            }
        } else {
            NavigationController::navigate_to_path(
                state,
                window,
                pane_index,
                path,
                Some(String::new()),
            );
        }
    }

    /// ボタン `index` のコンテキストメニュー（［新しいタブで開く・もう一方のペインで開く］）。
    /// パンくずの右クリック（#1714）と同じ並び・同じ合流点。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウ。呼び出し側は `&mut WindowState` を握っていないこと
    /// （ポップアップのモーダルループを回すため。借用の区間割りは [`popup_host::with_state`]）。
    pub unsafe fn on_context_menu_requested(
        window: HWND,
        index: usize,
        generation: u64,
        x: i32,
        y: i32,
    ) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::glyph_icon::glyph;

        /// id 0 は「何も選ばれなかった」なので 1 始まり。
        const CMD_OPEN: usize = 1;
        const CMD_NEW_TAB: usize = 2;
        const CMD_OTHER_PANE: usize = 3;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let target = Self::resolve(state, index, generation)?;
                    let theme = &state.ui.theme_state.theme;
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme))
                        .add_icon_item(CMD_OPEN, &crate::fl!("menu-file-open"), glyph::FOLDER)
                        .add_icon_item(
                            CMD_NEW_TAB,
                            &crate::fl!("menu-open-in-new-tab"),
                            glyph::FOLDER,
                        )
                        .add_icon_item(
                            CMD_OTHER_PANE,
                            &crate::fl!("menu-open-in-other-pane"),
                            glyph::DUAL_PANE,
                        );
                    Some(PopupRequest::new(builder, window, (x, y)).with_data(target))
                },
                |state, cmd, target| {
                    match cmd {
                        CMD_OPEN => Self::open(state, window, target, false),
                        CMD_NEW_TAB => Self::open(state, window, target, true),
                        CMD_OTHER_PANE => {
                            NavigationController::open_path_in_other_pane(state, window, target);
                        }
                        _ => {}
                    }
                    || {}
                },
            );
        }
    }

    /// 「»」: 入りきらなかった登録フォルダーの一覧。選ぶとアクティブペインで移動する。
    ///
    /// # Safety
    ///
    /// [`Self::on_context_menu_requested`] と同じ。
    pub unsafe fn on_overflow_requested(window: HWND, generation: u64, x: i32, y: i32) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::glyph_icon::glyph;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let (current, folders) = state.services.registered_folder_manager.snapshot();
                    if current != generation {
                        Self::sync(state);
                        return None;
                    }
                    let hidden = state
                        .ui
                        .ui_components
                        .folder_bar
                        .as_ref()
                        .map(|b| b.hidden_indices())
                        .unwrap_or_default();
                    if hidden.is_empty() {
                        return None;
                    }
                    let theme = &state.ui.theme_state.theme;
                    let mut builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme));
                    for &i in &hidden {
                        if let Some(f) = folders.get(i) {
                            // id 0 は「何も選ばれなかった」なので index + 1。
                            builder =
                                builder.add_icon_item(i + 1, &f.display_label(), glyph::FOLDER);
                        }
                    }
                    Some(PopupRequest::new(builder, window, (x, y)).with_data(generation))
                },
                |state, cmd, generation| {
                    if cmd > 0
                        && let Some(path) = Self::resolve(state, cmd - 1, generation)
                    {
                        Self::open(state, window, path, false);
                    }
                    || {}
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::ui_mock::MockFolderBar;

    /// 張り替えは世代が変わったときだけ。中身は登録順で、ラベルは `display_label()`。
    #[test]
    fn sync_follows_the_generation() {
        let mut state = create_test_state();
        let bar = MockFolderBar::default();
        let seen = bar.folders.clone();
        state.ui.ui_components.folder_bar = Some(Box::new(bar));
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"C:\Work".to_string());
        manager.add_with_label(r"D:\Data".to_string(), Some("データ".to_string()));

        FolderBarController::sync(&mut state);
        let (g1, items) = seen.lock().unwrap().clone().expect("張り替えられる");
        assert_eq!(g1, manager.generation());
        let labels: Vec<_> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["Work", "データ"]);

        manager.remove(r"C:\Work");
        FolderBarController::sync(&mut state);
        let (g2, items) = seen.lock().unwrap().clone().unwrap();
        assert!(g2 > g1);
        assert_eq!(items.len(), 1);
    }

    /// ボタンを押すとアクティブペインがそのフォルダーへ移る。世代が食い違えば移らない
    /// （削除で詰まった同じ index が別のフォルダーを指しているかもしれない）。
    #[test]
    fn activation_navigates_only_with_the_current_generation() {
        let mut state = create_test_state();
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"D:\first".to_string());
        manager.add(r"D:\second".to_string());
        let window = HWND(std::ptr::null_mut());
        // 通常の移動は列挙の完了で現在地が変わる（非同期）。行き先を同期で観測するため、
        // タブをロックして `navigate_to_path` の迂回（#1395。移動先を新規タブへ開く）を使う。
        state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;

        let stale = manager.generation();
        manager.remove(r"D:\first");
        FolderBarController::on_activated(&mut state, window, 0, stale, false);
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            1,
            "古い世代の要求では移動しない"
        );

        FolderBarController::on_activated(&mut state, window, 0, manager.generation(), false);
        let pane = &state.ui.pane_manager.panes[0];
        assert_eq!(
            pane.tabs.len(),
            2,
            "移動した（ロック中なので新規タブへ迂回）"
        );
        assert_eq!(
            pane.active_tab().navigator.get_current_path(),
            &VirtualPath::from_string(r"D:\second"),
            "今の世代の index 0 は D:\\second"
        );
    }

    /// `new_tab`（中クリック・右クリックの「新しいタブで開く」）はタブを増やし、元のタブは動かさない。
    #[test]
    fn activation_with_new_tab_opens_a_tab() {
        let mut state = create_test_state();
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"D:\first".to_string());
        let before = state.ui.pane_manager.panes[0].get_current_path().clone();

        FolderBarController::on_activated(
            &mut state,
            HWND(std::ptr::null_mut()),
            0,
            manager.generation(),
            true,
        );
        let pane = &state.ui.pane_manager.panes[0];
        assert_eq!(pane.tabs.len(), 2, "新しいタブが増える");
        assert_eq!(pane.tabs[0].navigator.get_current_path(), &before);
        assert_eq!(
            pane.tabs[1].navigator.get_current_path(),
            &VirtualPath::from_string(r"D:\first")
        );
    }

    /// 投函から処理までの間に一覧が変わったら（世代の食い違い）、index は使わない。
    /// 同じ index が別のフォルダーを指しうるため。
    #[test]
    fn stale_generation_resolves_to_nothing() {
        let mut state = create_test_state();
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"C:\A".to_string());
        manager.add(r"C:\B".to_string());
        let g = manager.generation();
        assert_eq!(
            FolderBarController::resolve(&mut state, 1, g),
            Some(VirtualPath::from_string(r"C:\B"))
        );
        assert_eq!(FolderBarController::resolve(&mut state, 5, g), None);

        manager.remove(r"C:\A");
        assert_eq!(
            FolderBarController::resolve(&mut state, 0, g),
            None,
            "世代が変わった後の index 0 は C:\\B を指してしまう"
        );
    }
}
