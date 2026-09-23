//! 保存したフィルターだけを出すポップアップ（#1451）。
//!
//! `[[saved_filters]]` に登録した名前付きの条件を、`名前 — 条件` の一覧から選んでその場で
//! 呼び出す（[`mark_preset_menu`] / [`filter_preset_menu`] と同型のポップアップ）。登録は
//! 設定ダイアログの「保存したフィルター」パネルで行う。
//!
//! # `filter_preset_menu` との違い
//!
//! [`filter_preset_menu`] は即時フィルターの入力欄を置き換えるための入口で、固定表の下段に
//! 保存したフィルターを併載する。こちらは**保存したフィルターだけ**を出す別のポップアップで、
//! 呼び出し元によって選んだ後の動作が変わる（[`SavedFilterPurpose`]）。
//!
//! # 借用の区間割り（#1725）
//!
//! [`filter_preset_menu`] / [`mark_preset_menu`] と同じ 3 段——開く前に
//! [`OmnibarController::resolve_saved_filters`] で読んだ結果を値で運び（`PopupRequest::with_data`）、
//! 選択の解決は閉じた直後のその場で終わらせる。
//!
//! [`mark_preset_menu`]: super::mark_preset_menu
//! [`filter_preset_menu`]: super::filter_preset_menu
//! [`OmnibarController::resolve_saved_filters`]: super::OmnibarController::resolve_saved_filters

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::domain::config::SavedFilterConfig;
use crate::domain::named_presets::NamedPreset;
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use windows::Win32::Foundation::HWND;

/// 呼び出し元ごとの用途。選んだ後にどう使うかだけが違う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedFilterPurpose {
    /// 選んだ条件で検索する（`search-saved-filter`）。
    Search,
    /// 選んだ条件に一致するものだけをコピー / 移動する（`copy-filtered` / `move-filtered`）。
    Transfer {
        /// 移動なら真。
        is_move: bool,
    },
    /// 選んだ条件に一致するファイルだけをごみ箱へ送る（`delete-filtered`, #2240）。
    Delete,
}

/// ラベルに載せる 1 件ぶんの最大文字数（数えるのは文字、バイトで切らない。
/// `mark_preset_menu` と同じ値）。
const MAX_LABEL_CHARS: usize = 64;

/// 保存したフィルターのポップアップを開く（#1451）。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`window` はメインウィンドウで、`GWLP_USERDATA` に有効な
/// `WindowState`（または null）が載っていること。
pub unsafe fn open(window: HWND, purpose: SavedFilterPurpose) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let saved = super::OmnibarController::resolve_saved_filters(state);
                let Some(builder) = build_menu(state, &saved) else {
                    log::warn!("保存したフィルターのポップアップを作れなかった");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor).with_data(saved))
            },
            move |state, cmd, saved: Vec<SavedFilterConfig>| {
                if let Some(preset) = chosen_preset(&saved, cmd) {
                    match purpose {
                        SavedFilterPurpose::Search => {
                            super::OmnibarController::search_with_query(
                                state,
                                window,
                                preset.query(),
                            );
                        }
                        SavedFilterPurpose::Transfer { is_move } => {
                            super::FileOperationController::handle_transfer_filtered(
                                state,
                                window,
                                is_move,
                                preset.query(),
                            );
                        }
                        SavedFilterPurpose::Delete => {
                            super::FileOperationController::handle_delete_filtered(
                                state,
                                window,
                                preset.query(),
                                preset.preset_name(),
                            );
                        }
                    }
                }
                // どの用途も `wnd_proc` へ再入する後始末は持たない（検索はナビゲーション、
                // 転送と削除は投入か断りの通知で、どれもその場で完結する——削除の確認は走査の
                // 完了後に投函で開く）。
                || {}
            },
        );
    }
}

/// 選ばれた id に対応する登録。**index は開いたときの一覧の中だけで意味を持つ。**
fn chosen_preset(saved: &[SavedFilterConfig], cmd: usize) -> Option<&SavedFilterConfig> {
    let index = menu::saved_filter_cmd_index(cmd)?;
    saved.get(index)
}

/// 候補をポップアップへ積む。0 件なら無効な 1 行を出す（選べる項目が無いことを知らせる）。
fn build_menu(state: &WindowState, saved: &[SavedFilterConfig]) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    if saved.is_empty() {
        // 無効項目の id は「何も選ばれなかった」と同じ 0 にする（`mark_preset_menu` と同型）。
        builder = builder.add_disabled_item(0, &crate::fl!("saved-filter-menu-empty"));
        return Some(builder);
    }

    let (items, dropped) = menu_items(saved);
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
fn menu_items(saved: &[SavedFilterConfig]) -> (Vec<(usize, String)>, usize) {
    let shown = saved.len().min(menu::SAVED_FILTER_CMD_CAPACITY);
    let items = saved[..shown]
        .iter()
        .enumerate()
        .map(|(index, preset)| {
            (
                menu::SAVED_FILTER_CMD_FIRST + index,
                numbered_label(index, &display_label(preset)),
            )
        })
        .collect();
    (items, saved.len() - shown)
}

/// 1 件ぶんのラベル（`名前 — 条件`）を、載る長さへ詰める（[`MAX_LABEL_CHARS`]）。
/// [`filter_preset_menu`] の保存段も同じラベルを使う。
pub(super) fn display_label(preset: &SavedFilterConfig) -> String {
    let label = format!("{} — {}", preset.preset_name(), preset.query());
    let chars: Vec<char> = label.chars().collect();
    if chars.len() <= MAX_LABEL_CHARS {
        return label;
    }
    let kept: String = chars[..MAX_LABEL_CHARS - 1].iter().collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(name: &str, query: &str) -> SavedFilterConfig {
        SavedFilterConfig {
            name: Some(name.to_string()),
            query: Some(query.to_string()),
        }
    }

    /// 0 件は build_menu が無効な 1 行だけを積む（呼べないことを示す）。
    #[test]
    fn zero_presets_yield_no_selectable_ids() {
        let (items, dropped) = menu_items(&[]);
        assert!(items.is_empty());
        assert_eq!(dropped, 0);
    }

    /// N 件は帯の先頭から連番で、選んだ id は往復する。
    #[test]
    fn presets_round_trip_from_the_start_of_the_band() {
        let list = vec![
            saved("大きい画像", "size:>=1MB"),
            saved("今日", "after:2026-09-22"),
        ];
        let (items, dropped) = menu_items(&list);
        assert_eq!(dropped, 0);
        assert_eq!(
            items,
            vec![
                (
                    menu::SAVED_FILTER_CMD_FIRST,
                    "&1 大きい画像 — size:>=1MB".to_string()
                ),
                (
                    menu::SAVED_FILTER_CMD_FIRST + 1,
                    "&2 今日 — after:2026-09-22".to_string()
                ),
            ]
        );
        assert_eq!(
            chosen_preset(&list, menu::SAVED_FILTER_CMD_FIRST).map(|p| p.preset_name()),
            Some("大きい画像")
        );
        assert_eq!(
            chosen_preset(&list, menu::SAVED_FILTER_CMD_FIRST + 1).map(|p| p.preset_name()),
            Some("今日")
        );
        // 帯の中だが登録が無い位置、帯の外。
        assert!(chosen_preset(&list, menu::SAVED_FILTER_CMD_FIRST + 2).is_none());
        assert!(chosen_preset(&list, 0).is_none());
        assert!(chosen_preset(&list, menu::FILTER_PRESET_CMD_FIRST).is_none());
    }

    /// 帯に載りきらない分は落とし、落とした件数を返す（黙って切らない）。
    #[test]
    fn presets_beyond_the_band_are_reported_as_dropped() {
        let many: Vec<SavedFilterConfig> = (0..menu::SAVED_FILTER_CMD_CAPACITY + 3)
            .map(|i| saved(&format!("p{i}"), "*"))
            .collect();
        let (items, dropped) = menu_items(&many);
        assert_eq!(items.len(), menu::SAVED_FILTER_CMD_CAPACITY);
        assert_eq!(dropped, 3);
        assert_eq!(items.last().expect("末尾").0, menu::SAVED_FILTER_CMD_LAST);
    }

    /// 長いラベルは末尾を省略する（文字単位）。
    #[test]
    fn a_long_label_is_truncated_at_a_character_boundary() {
        let long = saved(&"名".repeat(40), &"*".repeat(40));
        let label = display_label(&long);
        assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
        assert!(label.ends_with('…'));
        assert!(label.starts_with('名'));
    }

    /// 収まるラベルは詰めない。
    #[test]
    fn a_short_label_is_left_alone() {
        assert_eq!(display_label(&saved("a", "*.txt")), "a — *.txt");
    }
}
