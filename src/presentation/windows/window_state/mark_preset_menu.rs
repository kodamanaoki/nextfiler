//! パターンマークの名前付きプリセットを選ぶポップアップ（#1487）。
//!
//! `[[mark_pattern_presets]]` に登録したパターンを、`名前 — パターン` の一覧から選んでその場で
//! 適用する（あふw の「登録マスクをメニューから呼び出す」に相当）。登録は設定ダイアログの
//! 「一般 > パターンマーク」で行う。
//!
//! # なぜ Omnibar のドロップダウンではないのか
//!
//! `G`（[`OmnibarController::activate_mark`]）の COMBOBOX へ候補を並べる形は 2 つの理由で
//! 採れない。
//!
//! 1. **キーボードで選べない。** マークモードのキーは
//!    [`FilterInputKeyHandler`](crate::presentation::keyboard::handlers::filter_input) が捌いて
//!    おり、`F4` / `↑` / `↓` は COMBOBOX へ渡す前に握り潰される（#644。パス履歴の走査が
//!    照合語の入力と衝突するため）。ここを開けるとフィルター・検索モードの規約まで変わる。
//! 2. **編集欄の中身を奪い合う。** COMBOBOX は選んだ**行の文字列**を自分で編集欄へ写す。
//!    行を `名前 — パターン` にすると、こちらが書いたパターンを見出しで上書きされうる
//!    （`batch_rename_dialog` が「ドロップダウンが開いている最中に編集欄へ書かない」と
//!    結論している面と同じ）。行をパターンだけにすれば衝突は消えるが、それでは**名前で
//!    呼び出す**という機能そのものが無くなる。
//!
//! ポップアップにはどちらの制約も無い。
//!
//! # 候補は「活性化した瞬間」に確定させて運ぶ
//!
//! [`MarkPresetRequest`] は候補を**値で**持つ。id だけを `WM_COMMAND` で投げて受信側に設定を
//! 引き直させると、開いている隙に設定が変わったときに**選んだのと違うパターンでマークが走る**
//! （#1440 / #1358 で 2 度踏んだ形）。帯（[`menu::MARK_PRESET_CMD_FIRST`]）の index が意味を
//! 持つのは、この `MarkPresetRequest` の並びの中だけである。
//!
//! [`OmnibarController::activate_mark`]: super::OmnibarController::activate_mark

use crate::domain::config::MarkPatternPresetConfig;
use crate::domain::named_presets::NamedPreset;
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::windows::window_state::WindowState;
use crate::presentation::windows::window_state::popup_host::{self, PopupRequest};
use windows::Win32::Foundation::HWND;

/// ポップアップを出すのに必要なものすべて（#1487）。
///
/// `WindowState` を一切参照しないので、投函（`PostMessageW`）を跨いでも意味が変わらない。
pub struct MarkPresetRequest {
    /// 候補の並び。**登録順そのまま**で、これがポップアップの並びになる。
    /// 名前の無い登録は呼び出し側が落としてある（`named_presets::sanitize`）。
    pub presets: Vec<MarkPatternPresetConfig>,
}

/// ラベルに載せる 1 件ぶんの最大文字数（#1487）。
///
/// 名前もパターンも自由記述なので、そのまま並べるとポップアップが画面幅を超えて広がる。
/// **末尾を省略する**のは、[`open_with_menu`] の前置きと違って**区別に要る情報が先頭に寄って
/// いる**ため——利用者が付けた名前が先頭に来る書式（`名前 — パターン`）なので、頭から読めれば
/// どの登録かは決まる。
///
/// [`open_with_menu`]: super::open_with_menu
const MAX_LABEL_CHARS: usize = 64;

/// プリセットのポップアップを開き、選ばれたパターンでマークする（#1487）。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`window` はメインウィンドウで、`GWLP_USERDATA` に有効な
/// `WindowState`（または null）が載っていること。
pub unsafe fn open(window: HWND, request: MarkPresetRequest) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let Some(builder) = build_menu(state, &request) else {
                    log::warn!("パターンマークのプリセットのポップアップを作れなかった");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor).with_data(request))
            },
            |state, cmd, request| {
                // 帯の外の id（0 = 未選択、省略件数の無効項目）はここで落ちる。
                if let Some(pattern) = chosen_pattern(&request, cmd) {
                    super::OmnibarController::apply_mark_pattern(state, &pattern);
                }
                // どの枝も `wnd_proc` へ再入しない（マークは選択状態の更新と再描画、
                // 書式の誤りはトースト＝自前の重ね描き）。
                || {}
            },
        );
    }
}

/// 選ばれた id に対応するパターン（#1487）。マークはしない。
///
/// **index は `request.presets` の中だけで意味を持つ。**
fn chosen_pattern(request: &MarkPresetRequest, cmd: usize) -> Option<String> {
    let index = menu::mark_preset_cmd_index(cmd)?;
    Some(request.presets.get(index)?.pattern().to_string())
}

/// 候補をポップアップへ積む。
fn build_menu(state: &WindowState, request: &MarkPresetRequest) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    let (items, dropped) = menu_items(&request.presets);
    for (id, label) in &items {
        builder = builder.add_item(*id, label);
    }
    if dropped > 0 {
        builder = builder
            .add_separator()
            // 無効項目の id は「何も選ばれなかった」と同じ 0 にする。
            .add_disabled_item(0, &crate::fl!("mark-preset-truncated", count = dropped));
    }
    Some(builder)
}

/// 候補から (コマンド id, ラベル) の並びと、**帯に載りきらず落とした件数**を作る。
///
/// 落とした件数を返すのは、黙って切ると「全部出ている」と誤読されるため（ユーザーコマンドの
/// ランチャー・開くアプリの選択と同じ規約）。
fn menu_items(presets: &[MarkPatternPresetConfig]) -> (Vec<(usize, String)>, usize) {
    let shown = presets.len().min(menu::MARK_PRESET_CMD_CAPACITY);
    let items = presets[..shown]
        .iter()
        .enumerate()
        .map(|(index, preset)| {
            (
                menu::MARK_PRESET_CMD_FIRST + index,
                numbered_label(index, &display_label(preset)),
            )
        })
        .collect();
    (items, presets.len() - shown)
}

/// 1 件ぶんのラベル（`名前 — パターン`）を、載る長さへ詰める（[`MAX_LABEL_CHARS`]）。
///
/// 数えるのは**文字**（`char`）で、バイトではない。バイトで切ると日本語の名前が途中で
/// 割れてパニックする。
fn display_label(preset: &MarkPatternPresetConfig) -> String {
    let label = format!("{} — {}", preset.preset_name(), preset.pattern());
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

    fn preset(name: &str, pattern: &str) -> MarkPatternPresetConfig {
        MarkPatternPresetConfig {
            name: Some(name.to_string()),
            pattern: Some(pattern.to_string()),
        }
    }

    fn request(presets: Vec<MarkPatternPresetConfig>) -> MarkPresetRequest {
        MarkPresetRequest { presets }
    }

    /// id は帯の先頭からの通し番号で、ラベルは `名前 — パターン`（先頭 9 件は番号付き）。
    #[test]
    fn presets_are_numbered_from_the_start_of_the_band() {
        let (items, dropped) =
            menu_items(&[preset("画像だけ", "-F *.jpg"), preset("古い", "*.bak")]);

        assert_eq!(dropped, 0);
        assert_eq!(
            items,
            vec![
                (
                    menu::MARK_PRESET_CMD_FIRST,
                    "&1 画像だけ — -F *.jpg".to_string()
                ),
                (
                    menu::MARK_PRESET_CMD_FIRST + 1,
                    "&2 古い — *.bak".to_string()
                ),
            ]
        );
    }

    /// 帯に載りきらない分は落とし、**落とした件数を返す**（黙って切らない）。
    #[test]
    fn presets_beyond_the_band_are_reported_as_dropped() {
        let many: Vec<MarkPatternPresetConfig> = (0..menu::MARK_PRESET_CMD_CAPACITY + 3)
            .map(|i| preset(&format!("p{i}"), "*"))
            .collect();

        let (items, dropped) = menu_items(&many);

        assert_eq!(items.len(), menu::MARK_PRESET_CMD_CAPACITY);
        assert_eq!(dropped, 3);
        assert_eq!(items.last().expect("末尾").0, menu::MARK_PRESET_CMD_LAST);
    }

    /// 選ばれた id は**この一覧の中でだけ** index として意味を持ち、帯の外は何も返さない。
    #[test]
    fn only_ids_inside_the_band_resolve_to_a_pattern() {
        let req = request(vec![preset("a", "*.txt"), preset("b", "-D *")]);

        assert_eq!(
            chosen_pattern(&req, menu::MARK_PRESET_CMD_FIRST).as_deref(),
            Some("*.txt")
        );
        assert_eq!(
            chosen_pattern(&req, menu::MARK_PRESET_CMD_FIRST + 1).as_deref(),
            Some("-D *")
        );
        // 登録が無い位置（帯の中だが範囲外）。
        assert_eq!(chosen_pattern(&req, menu::MARK_PRESET_CMD_FIRST + 2), None);
        // 帯の外（0 = 未選択、省略件数の無効項目、他のコマンド）。
        assert_eq!(chosen_pattern(&req, 0), None);
        assert_eq!(chosen_pattern(&req, menu::MARK_PRESET_CMD_LAST + 1), None);
        assert_eq!(chosen_pattern(&req, menu::OPEN_WITH_CMD_FIRST), None);
    }

    /// 長いラベルは末尾を省略する。**文字単位で切る**（バイトで切ると日本語が割れる）。
    #[test]
    fn a_long_label_is_truncated_at_a_character_boundary() {
        let long = preset(&"名".repeat(40), &"*".repeat(40));

        let label = display_label(&long);

        assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
        assert!(label.ends_with('…'));
        assert!(label.starts_with('名'), "先頭＝名前は読める形で残す");
    }

    /// 収まるラベルは詰めない。
    #[test]
    fn a_short_label_is_left_alone() {
        assert_eq!(display_label(&preset("a", "*.txt")), "a — *.txt");
    }

    /// パターンを書いていない登録も、名前だけの行として出す（選ぶと何も該当しないだけ）。
    #[test]
    fn a_preset_without_a_pattern_still_gets_a_row() {
        let nameless_pattern = MarkPatternPresetConfig {
            name: Some("空".to_string()),
            pattern: None,
        };
        let (items, _) = menu_items(&[nameless_pattern]);
        assert_eq!(items[0].1, "&1 空 — ");
    }
}
