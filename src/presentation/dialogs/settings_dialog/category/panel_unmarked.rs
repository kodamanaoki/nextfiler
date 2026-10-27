//! 「一般 > 確認と自動化 > 未マーク時」パネル（#2589）。
//!
//! マーク（チェック）を 1 つも付けずに操作キーを押したときの既定動作
//! （`confirmations.unmarked_action`）を選ぶ。#2589 まで「操作前の確認」パネル
//! （[`panel_confirm_before`](super::panel_confirm_before)）の下半分にあった。config のキーは
//! 変えていない。
//!
//! 選択肢の並び順ではなく [`UnmarkedAction`] が単一ソースで、表示名は型から `match` で引き、
//! 保存値は `as_config_str` が書く（無人モードのコンボと同じ規約。並び順と綴りを別々に書き並べると、
//! 選択肢を 1 つ挟んだ瞬間にラベルと保存値が入れ違い、しかも「index ↔ config 文字列の往復」
//! テストは両方が同じ配列由来なので緑のまま通る）。
//!
//! 書き戻しは `[confirmations]` を clone-modify-write する。同じセクションを「操作前の確認」
//! パネルも書くので、どちらが先に走っても相手のキーを巻き添えにしない。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::domain::confirm_policy::{ConfirmationPolicy, UnmarkedAction};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（3600 番台はレイアウト）。
pub const ID_UNMARKED_LABEL: i32 = 3700;
pub const ID_UNMARKED_COMBO: i32 = 3701;
pub const ID_UNMARKED_DESC: i32 = 3702;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// 「マークが無いとき」コンボの並び（**単一ソース**）。先頭は現行挙動。
const UNMARKED_CHOICES: [UnmarkedAction; 3] = [
    UnmarkedAction::Operate,
    UnmarkedAction::Mark,
    UnmarkedAction::Nothing,
];

/// 「マークが無いとき」の選択肢 1 つの表示名。並び順とは独立に、動作そのものから引く。
fn unmarked_label(action: UnmarkedAction) -> String {
    match action {
        UnmarkedAction::Operate => crate::fl!("settings-confirm-before-unmarked-operate"),
        UnmarkedAction::Mark => crate::fl!("settings-confirm-before-unmarked-mark"),
        UnmarkedAction::Nothing => crate::fl!("settings-confirm-before-unmarked-nothing"),
    }
}

// 折り返すラベルの高さは [`LABEL_LINE_H`]（96dpi で 20px）の整数倍で取る。**取り足りないと
// 溢れた行が枠の下へ静かに切れる**ので、行数は `label_heights_fit_both_languages` が ja / en
// 両方で縛る。パネル領域の高さは 446px（`layout::BUTTON_AREA_TOP`）で、下端 12px を余白に残す
// ため**中身は 434px まで**。`every_control_fits_inside_the_panel` が縛る。
//
// [`LABEL_LINE_H`]: crate::presentation::dialogs::layout_constants::LABEL_LINE_H
/// 見出しは 2 行ぶん（ja / en とも 1 行だが、**余裕 0 行では文言 1 語で切れる**）。
const LABEL: (i32, i32, i32, i32) = (16, 12, 460, LABEL_LINE_H * 2);
/// コンボは高さにドロップダウンぶんを含める（`CBS_DROPDOWNLIST` の慣例。閉じた高さは自動）。
const COMBO: (i32, i32, i32, i32) = (16, 56, 460, 200);
/// 説明はコンボの**閉じた**高さぶんを空けた下。5 行ぶん（ja は 4 行・en は 5 行）。
const DESC: (i32, i32, i32, i32) = (16, 84, 460, LABEL_LINE_H * 5);

/// フォント適用・再配置が触る id の全部。
const UNMARKED_IDS: [i32; 3] = [ID_UNMARKED_LABEL, ID_UNMARKED_COMBO, ID_UNMARKED_DESC];

/// 未マーク時カテゴリのパネル。
pub struct UnmarkedPanel {
    container: HWND,
    combo: HWND,
}

/// 動作をコンボの選択 index にする。並びに無い値は先頭（現行挙動）へ倒れる。
///
/// 綴り → 動作の解決は [`UnmarkedAction::from_config_str`] が単独で持つので、ここは
/// 「動作 → 並びの位置」だけを答える。両方をここで書くと、未知の綴りの倒し方が 2 か所に
/// 散る（#1885 の「読む場所は 1 か所」と同じ規約）。
fn unmarked_index(action: UnmarkedAction) -> usize {
    UNMARKED_CHOICES
        .iter()
        .position(|c| *c == action)
        .unwrap_or(0)
}

/// 未マーク時パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    // **既定の解決は config 側と同じ 1 か所**（`ConfirmationPolicy::from_config`）。
    let policy = ConfirmationPolicy::from_config(config);

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-before-unmarked-label"))
        .rect(LABEL.0, LABEL.1, LABEL.2, LABEL.3)
        .id(ID_UNMARKED_LABEL)
        .build()?;

    let combo = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(COMBO.0, COMBO.1, COMBO.2, COMBO.3)
        .id(ID_UNMARKED_COMBO)
        .build()?;
    for choice in UNMARKED_CHOICES {
        let wide: Vec<u16> = unmarked_label(choice)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` は NUL 終端で、`SendMessageW` の呼び出し中は生存している。
        unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    // SAFETY: `combo` は直前に作った有効なコンボボックス。
    unsafe {
        SendMessageW(
            combo,
            CB_SETCURSEL,
            Some(WPARAM(unmarked_index(policy.unmarked))),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-before-unmarked-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_UNMARKED_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &UNMARKED_IDS, h_font);

    Ok(Box::new(UnmarkedPanel {
        container: parent,
        combo,
    }))
}

impl SettingsPanel for UnmarkedPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。
        let mut confirmations = config.confirmations.clone().unwrap_or_default();
        // SAFETY: `self.combo` はこのパネルが保持する有効なコンボボックス。
        let index =
            unsafe { SendMessageW(self.combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
        // 範囲外（未選択の -1 を含む）は先頭＝現行挙動へ倒す。
        let action = usize::try_from(index)
            .ok()
            .and_then(|i| UNMARKED_CHOICES.get(i))
            .copied()
            .unwrap_or_default();
        confirmations.unmarked_action = Some(action.as_config_str().to_string());
        config.confirmations = Some(confirmations);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        unsafe {
            for (id, r) in [
                (ID_UNMARKED_LABEL, LABEL),
                (ID_UNMARKED_COMBO, COMBO),
                (ID_UNMARKED_DESC, DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(r.0, dpi),
                        s(r.1, dpi),
                        s(r.2, dpi),
                        s(r.3, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &UNMARKED_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ConfirmationsConfig;

    /// 閉じたコンボのドロップダウン矢印ぶん。**文字が入る実効幅はこのぶん狭い**ので、
    /// 行数の見積もりからは差し引く。
    const COMBO_ARROW_W: i32 = 24;

    /// 保存した綴りを読み戻すと、同じ選択肢の index に戻る。並び順と保存値を別々に書くと、
    /// 選択肢を 1 つ挟んだ瞬間に別の動作が保存される。
    #[test]
    fn unmarked_index_and_config_string_round_trip() {
        for (index, choice) in UNMARKED_CHOICES.iter().enumerate() {
            let resolved = UnmarkedAction::from_config_str(Some(choice.as_config_str()));
            assert_eq!(unmarked_index(resolved), index, "{choice:?}");
        }
    }

    /// 未設定・未知の綴りは先頭（＝現行挙動）を選ぶ。**先頭が現行挙動であること自体**を
    /// 固定する——並びを入れ替えると、設定を触っていない利用者の操作キーが黙って効かなくなる。
    #[test]
    fn the_first_unmarked_choice_is_the_current_behaviour() {
        assert_eq!(unmarked_index(UnmarkedAction::from_config_str(None)), 0);
        assert_eq!(
            unmarked_index(UnmarkedAction::from_config_str(Some("bogus"))),
            0
        );
        assert_eq!(UNMARKED_CHOICES[0], UnmarkedAction::Operate);
    }

    /// 設定に既に入っている値がコンボの初期選択になる。**パネルが読むのと同じ
    /// [`ConfirmationPolicy`] を通す**——ここで `from_config_str` を直に呼ぶと、
    /// `create` が実際に見ている経路（config → policy → index）を測らない。
    #[test]
    fn a_saved_unmarked_action_selects_its_own_entry() {
        let config = Config {
            confirmations: Some(ConfirmationsConfig {
                unmarked_action: Some(UnmarkedAction::Nothing.as_config_str().to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let policy = ConfirmationPolicy::from_config(&config);
        assert_eq!(unmarked_index(policy.unmarked), UNMARKED_CHOICES.len() - 1);
    }

    /// 表示名は選択肢ごとに違う。同じ文言が 2 つ並ぶと、利用者はどちらを選んだか分からない
    /// まま設定を保存する（i18n キーの写し間違いはこの形で出る）。
    #[test]
    fn every_label_is_distinct() {
        crate::tests::i18n::init_i18n();
        let choices: Vec<String> = UNMARKED_CHOICES
            .iter()
            .map(|c| unmarked_label(*c))
            .collect();
        let unique: std::collections::BTreeSet<&String> = choices.iter().collect();
        assert_eq!(unique.len(), choices.len(), "{choices:?}");
    }

    /// 折り返すラベルは、**ja と en の両方**で予約した行数に収まる（#1384 の測定器）。
    ///
    /// 溢れた行は枠の下へ静かに切れる——エラーも警告も出ないので実機で見るまで気付けない。
    /// 必要な行数は言語で違うので、片方だけ測っても意味がない。
    #[test]
    fn label_heights_fit_both_languages() {
        use crate::presentation::dialogs::layout_constants::{
            estimated_label_rows, ftl_message, reserved_label_rows,
        };

        // (i18n キー, 幅, 高さ, 説明)
        let labels = [
            (
                "settings-confirm-before-unmarked-label",
                LABEL.2,
                LABEL.3,
                "マーク無しの見出し",
            ),
            (
                "settings-confirm-before-unmarked-description",
                DESC.2,
                DESC.3,
                "マーク無しの説明",
            ),
        ];

        for locale in ["ja", "en"] {
            for (key, width, height, what) in &labels {
                let text = ftl_message(locale, key);
                let needed = estimated_label_rows(&text, *width);
                let reserved = reserved_label_rows(*height);
                assert!(
                    needed <= reserved,
                    "{locale} の{what}（{key}）が {needed} 行必要なのに {reserved} 行しか\
                     取っていない: {text}"
                );
            }
        }
    }

    /// コンボの選択肢も 1 行に収まる。閉じたコンボは折り返さず、はみ出した分は「…」ではなく
    /// **単に見えない**（横に切れる）。
    #[test]
    fn combo_choices_fit_on_one_line() {
        use crate::presentation::dialogs::layout_constants::{estimated_label_rows, ftl_message};

        for locale in ["ja", "en"] {
            for key in [
                "settings-confirm-before-unmarked-operate",
                "settings-confirm-before-unmarked-mark",
                "settings-confirm-before-unmarked-nothing",
            ] {
                let text = ftl_message(locale, key);
                // ドロップダウンの矢印ぶんを差し引いた実効幅。
                let rows = estimated_label_rows(&text, COMBO.2 - COMBO_ARROW_W);
                assert_eq!(rows, 1, "{locale} の {key} が 1 行に収まらない: {text}");
            }
        }
    }

    /// 全コントロールがパネル領域（96dpi 換算で高さ 446px）に収まり、上から下へ重ならずに
    /// 並ぶ。**足りない高さは STATIC が黙って切る**。下端 12px は余白。
    #[test]
    fn every_control_fits_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        let bottom = BUTTON_AREA_TOP - 12;
        // コンボは矩形の高さにドロップダウンぶんを含むので、閉じた高さ（≒ 24px）で見る。
        let combo_closed = (COMBO.0, COMBO.1, COMBO.2, 24);
        for (name, r) in [("見出し", LABEL), ("コンボ", combo_closed), ("説明", DESC)] {
            assert!(
                r.1 + r.3 <= bottom,
                "{name} の下端 {} がパネル（{bottom}）を超えている",
                r.1 + r.3
            );
        }
        assert!(LABEL.1 + LABEL.3 <= COMBO.1);
        assert!(combo_closed.1 + combo_closed.3 <= DESC.1);
    }
}
