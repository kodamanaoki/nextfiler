//! 保存したタブセット（#1396）だけを出すポップアップ。
//!
//! `tab_sets.toml` に登録した名前付きのタブ構成を、名前の一覧から選んでその場で開く／削除する
//! ([`saved_filter_menu`](super::saved_filter_menu) と同型のポップアップ)。登録はタブの右クリック
//! メニュー・コマンドパレットの `tab-set-save` から行う。
//!
//! # 借用の区間割り（#1725）
//!
//! [`saved_filter_menu`](super::saved_filter_menu) と同じ 3 段——開く前に `repo.load()` で
//! 読んだ一覧を値で運び（`PopupRequest::with_data`）、選択の解決は閉じた直後のその場で終わらせる。

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use super::tab_set_controller::{TabSetController, TabSetMode};
use crate::infrastructure::tab_set_repository::TabSet;
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use windows::Win32::Foundation::HWND;

/// 呼び出し元ごとの用途。選んだ後にどう使うかだけが違う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabSetPurpose {
    /// 選んだタブセットで**置き換える**（`tab-set-open`）。
    Open,
    /// 選んだタブセットを**追記する**（`tab-set-append`）。
    Append,
    /// 選んだタブセットを削除する（`tab-set-delete`）。
    Delete,
}

/// ラベルに載せる 1 件ぶんの最大文字数（数えるのは文字、バイトで切らない。
/// `saved_filter_menu` と同じ値）。
const MAX_LABEL_CHARS: usize = 64;

/// タブセットのポップアップを開く（#1396）。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`window` はメインウィンドウで、`GWLP_USERDATA` に有効な
/// `WindowState`（または null）が載っていること。
pub unsafe fn open(window: HWND, purpose: TabSetPurpose) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let sets = loaded_sets(state);
                let Some(builder) = build_menu(state, &sets) else {
                    log::warn!("タブセットのポップアップを作れなかった");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor).with_data(sets))
            },
            move |state, cmd, sets: Vec<TabSet>| {
                if let Some(set) = chosen(&sets, cmd) {
                    match purpose {
                        TabSetPurpose::Open => {
                            TabSetController::apply(state, window, set, TabSetMode::Replace);
                        }
                        TabSetPurpose::Append => {
                            TabSetController::apply(state, window, set, TabSetMode::Append);
                        }
                        TabSetPurpose::Delete => {
                            // 削除の確認は投函する（#1940）——ここは `&mut WindowState` を
                            // 握っている最中で、確認ダイアログのモーダルループはその借用と重なる。
                            use crate::presentation::windows::main_window::app_message::{
                                AppMessage, ModalDialogKind, post_app_message,
                            };
                            post_app_message(
                                window,
                                AppMessage::ShowModalDialog(ModalDialogKind::TabSetDelete(
                                    set.name.clone(),
                                )),
                            );
                        }
                    }
                }
                || {}
            },
        );
    }
}

/// 保存済みタブセットの一覧を読む。リポジトリが無ければ空。
fn loaded_sets(state: &WindowState) -> Vec<TabSet> {
    state
        .services
        .tab_set_repository
        .as_ref()
        .map(|repo| repo.load().0)
        .unwrap_or_default()
}

/// 選ばれた id に対応するタブセット。**index は開いたときの一覧の中だけで意味を持つ。**
fn chosen(sets: &[TabSet], cmd: usize) -> Option<&TabSet> {
    let index = menu::tab_set_cmd_index(cmd)?;
    sets.get(index)
}

/// 候補をポップアップへ積む。0 件なら無効な 1 行を出す（選べる項目が無いことを知らせる）。
fn build_menu(state: &WindowState, sets: &[TabSet]) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    if sets.is_empty() {
        // 無効項目の id は「何も選ばれなかった」と同じ 0 にする（`saved_filter_menu` と同型）。
        builder = builder.add_disabled_item(0, &crate::fl!("tab-set-menu-empty"));
        return Some(builder);
    }

    let (items, dropped) = menu_items(sets);
    for (id, label) in &items {
        builder = builder.add_item(*id, label);
    }
    if dropped > 0 {
        builder = builder
            .add_separator()
            .add_disabled_item(0, &crate::fl!("mark-preset-truncated", count = dropped));
    }
    Some(builder)
}

/// 候補から (コマンド id, ラベル) の並びと、**帯に載りきらず落とした件数**を作る。
fn menu_items(sets: &[TabSet]) -> (Vec<(usize, String)>, usize) {
    let shown = sets.len().min(menu::TAB_SET_CMD_CAPACITY);
    let items = sets[..shown]
        .iter()
        .enumerate()
        .map(|(index, set)| {
            (
                menu::TAB_SET_CMD_BASE + index,
                numbered_label(index, &display_label(set)),
            )
        })
        .collect();
    (items, sets.len() - shown)
}

/// 1 件ぶんのラベル（タブセットの名前）を、載る長さへ詰める（[`MAX_LABEL_CHARS`]）。
fn display_label(set: &TabSet) -> String {
    let chars: Vec<char> = set.name.chars().collect();
    if chars.len() <= MAX_LABEL_CHARS {
        return set.name.clone();
    }
    let kept: String = chars[..MAX_LABEL_CHARS - 1].iter().collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(name: &str) -> TabSet {
        TabSet {
            name: name.to_string(),
            dual: false,
            active_pane: 0,
            panes: vec![],
        }
    }

    /// 0 件は build_menu が無効な 1 行だけを積む（呼べないことを示す）。
    #[test]
    fn zero_sets_yield_no_selectable_ids() {
        let (items, dropped) = menu_items(&[]);
        assert!(items.is_empty());
        assert_eq!(dropped, 0);
    }

    /// N 件は帯の先頭から連番で、選んだ id は往復する。
    #[test]
    fn sets_round_trip_from_the_start_of_the_band() {
        let list = vec![set("作業用"), set("調査")];
        let (items, dropped) = menu_items(&list);
        assert_eq!(dropped, 0);
        assert_eq!(
            items,
            vec![
                (menu::TAB_SET_CMD_BASE, "&1 作業用".to_string()),
                (menu::TAB_SET_CMD_BASE + 1, "&2 調査".to_string()),
            ]
        );
        assert_eq!(
            chosen(&list, menu::TAB_SET_CMD_BASE).map(|s| s.name.as_str()),
            Some("作業用")
        );
        assert_eq!(
            chosen(&list, menu::TAB_SET_CMD_BASE + 1).map(|s| s.name.as_str()),
            Some("調査")
        );
        // 帯の中だが登録が無い位置、帯の外。
        assert!(chosen(&list, menu::TAB_SET_CMD_BASE + 2).is_none());
        assert!(chosen(&list, 0).is_none());
        assert!(chosen(&list, menu::SAVED_FILTER_CMD_FIRST).is_none());
    }

    /// 帯に載りきらない分は落とし、落とした件数を返す（黙って切らない）。
    #[test]
    fn sets_beyond_the_band_are_reported_as_dropped() {
        let many: Vec<TabSet> = (0..menu::TAB_SET_CMD_CAPACITY + 3)
            .map(|i| set(&format!("s{i}")))
            .collect();
        let (items, dropped) = menu_items(&many);
        assert_eq!(items.len(), menu::TAB_SET_CMD_CAPACITY);
        assert_eq!(dropped, 3);
        assert_eq!(items.last().expect("末尾").0, menu::TAB_SET_CMD_LAST);
    }

    /// 長い名前は末尾を省略する（文字単位）。
    #[test]
    fn a_long_label_is_truncated_at_a_character_boundary() {
        let long = set(&"名".repeat(80));
        let label = display_label(&long);
        assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
        assert!(label.ends_with('…'));
        assert!(label.starts_with('名'));
    }
}
