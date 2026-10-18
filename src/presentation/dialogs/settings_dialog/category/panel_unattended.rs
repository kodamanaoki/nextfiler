//! 「一般 > 確認と自動化 > 無人モード」パネル（#1448）。
//!
//! コピー / 移動で同名の項目に当たったときの既定動作を先に決めておき、確認ダイアログを
//! 出さずに流す。「ファイル操作」パネルと分けてあるのは、あちらが「運ぶときに何を保つか」
//! （アクセス権・フォルダーの更新日時）の設定で、こちらは「どこで手を止めるか」だから。
//!
//! **「確認と自動化」は枝**で、その下に確認を**増やす**側
//! （[`panel_confirm_before`](super::panel_confirm_before), #1484）と**減らす**側（ここ）が
//! 並ぶ。1 枚に収めなかったのは高さが足りなかったからで（パネル領域は 96dpi 換算で 446px、
//! 無人モードだけで 378px を使う）、**同じ枝の下に並べる**ことで #1448 の「増やす設定と
//! 減らす設定が別の場所にあると、利用者はどちらか一方しか見つけられない」は保っている。
//!
//! 選択肢の並びは [`UnattendedPolicy::CHOICES`] が単一ソース（宛先入力ダイアログの「衝突時」
//! コンボ #2017 と共有）で、表示名は型そのものから
//! `match` で引き、保存値は `as_config_str` が書く（「ファイル操作」パネルと同じ規約。
//! 並び順と綴りを別々に書き並べると、選択肢を 1 つ挟んだ瞬間にラベルと保存値が入れ違い、
//! しかも「index ↔ config 文字列の往復」テストは両方が同じ配列由来なので緑のまま通る）。
//!
//! **既定は「確認する」＝現行挙動**。ここが上書きへ倒れると、設定を触っていない利用者の
//! コピーが黙って既存を壊す。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::domain::job_ui::UnattendedPolicy;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに帯を分ける（1600 番台はファイル操作、1800 番台はエディター）。
pub const ID_CONFIRM_DESC_LABEL: i32 = 1900;
pub const ID_CONFIRM_UNATTENDED_LABEL: i32 = 1901;
pub const ID_CONFIRM_UNATTENDED_COMBO: i32 = 1902;
pub const ID_CONFIRM_UNATTENDED_DESC: i32 = 1903;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// 選択肢 1 つの表示名。並び順とは独立に、選択肢そのものから引く。
fn choice_label(choice: Option<UnattendedPolicy>) -> String {
    match choice {
        None => crate::fl!("settings-confirm-automation-unattended-off"),
        Some(UnattendedPolicy::Overwrite) => {
            crate::fl!("settings-confirm-automation-unattended-overwrite")
        }
        Some(UnattendedPolicy::Skip) => crate::fl!("settings-confirm-automation-unattended-skip"),
        Some(UnattendedPolicy::KeepBoth) => {
            crate::fl!("settings-confirm-automation-unattended-keep-both")
        }
        Some(UnattendedPolicy::KeepNewer) => {
            crate::fl!("settings-confirm-automation-unattended-newer")
        }
    }
}

// 行送りは 96dpi 換算で 20px（他のパネルと同じ見積もり）。説明は 5 行ぶん取る——幅 460 は
// 全角およそ 30 文字で、ja の文面は実測 3 行・en はそれより長い。
const DESC: (i32, i32, i32, i32) = (16, 12, 460, 100);
// **2 行ぶん取る。** en の文言（`Unattended mode (what to do when an item has the same name)`）が
// このパネルで最長で、実測（144DPI / Yu Gothic UI）では幅ちょうど 1 行に収まったが**余裕が
// 0px** だった。文言を数文字足すか UI フォントが 1 段大きい環境では 2 行になり、STATIC は
// 溢れた行を黙って切る。
const UNATTENDED_LABEL: (i32, i32, i32, i32) = (16, 120, 460, 40);
// コンボは高さにドロップダウンぶんを含める（`CBS_DROPDOWNLIST` の慣例。閉じた高さは自動）。
const UNATTENDED_COMBO: (i32, i32, i32, i32) = (16, 164, 460, 200);
// 説明はコンボの**閉じた**高さぶんを空けた下。**9 行ぶん**取る——en の文面は実測（144DPI /
// Yu Gothic UI）で 8 行あり、7 行ぶん（=140）では最後の語が切れた。ja は 6 行なので、
// **日本語だけ見ていると気付けない**。STATIC は余った高さを描かないが、足りない行は黙って切る。
const UNATTENDED_DESC: (i32, i32, i32, i32) = (16, 198, 460, 180);

const ALL_IDS: [i32; 4] = [
    ID_CONFIRM_DESC_LABEL,
    ID_CONFIRM_UNATTENDED_LABEL,
    ID_CONFIRM_UNATTENDED_COMBO,
    ID_CONFIRM_UNATTENDED_DESC,
];

/// 無人モードカテゴリのパネル。
pub struct UnattendedPanel {
    container: HWND,
    unattended: HWND,
}

/// 保存済みの綴りをコンボの選択 index にする。未知の文字列は先頭（確認する）へ倒れる
/// （[`UnattendedPolicy::from_config_str`] と同じ扱い）。
fn unattended_index(value: Option<&str>) -> usize {
    let resolved = UnattendedPolicy::from_config_str(value);
    UnattendedPolicy::CHOICES
        .iter()
        .position(|c| *c == resolved)
        .unwrap_or(0)
}

/// 無人モードパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-automation-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_CONFIRM_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-automation-unattended-label"))
        .rect(
            UNATTENDED_LABEL.0,
            UNATTENDED_LABEL.1,
            UNATTENDED_LABEL.2,
            UNATTENDED_LABEL.3,
        )
        .id(ID_CONFIRM_UNATTENDED_LABEL)
        .build()?;

    let unattended = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(
            UNATTENDED_COMBO.0,
            UNATTENDED_COMBO.1,
            UNATTENDED_COMBO.2,
            UNATTENDED_COMBO.3,
        )
        .id(ID_CONFIRM_UNATTENDED_COMBO)
        .build()?;
    for choice in UnattendedPolicy::CHOICES {
        let wide: Vec<u16> = choice_label(choice)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` は NUL 終端で、`SendMessageW` の呼び出し中は生存している。
        unsafe {
            SendMessageW(
                unattended,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    // SAFETY: `unattended` は直前に作った有効なコンボボックス。
    unsafe {
        SendMessageW(
            unattended,
            CB_SETCURSEL,
            Some(WPARAM(unattended_index(
                file_operations.unattended.as_deref(),
            ))),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-confirm-automation-unattended-description"
        ))
        .rect(
            UNATTENDED_DESC.0,
            UNATTENDED_DESC.1,
            UNATTENDED_DESC.2,
            UNATTENDED_DESC.3,
        )
        .id(ID_CONFIRM_UNATTENDED_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(UnattendedPanel {
        container: parent,
        unattended,
    }))
}

impl SettingsPanel for UnattendedPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。同じ
        // `[file_operations]` を「ファイル操作」パネルも触るので、走査順に依存しない。
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        // SAFETY: `self.unattended` はこのパネルが保持する有効なコンボボックス。
        let index = unsafe {
            SendMessageW(
                self.unattended,
                CB_GETCURSEL,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0
        };
        // 範囲外（未選択の -1 を含む）は先頭＝確認するへ倒す。
        let choice = usize::try_from(index)
            .ok()
            .and_then(|i| UnattendedPolicy::CHOICES.get(i))
            .copied()
            .unwrap_or(None);
        file_operations.unattended = Some(
            choice
                .map(UnattendedPolicy::as_config_str)
                .unwrap_or(UnattendedPolicy::OFF)
                .to_string(),
        );
        config.file_operations = Some(file_operations);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |ctrl: HWND, r: (i32, i32, i32, i32)| unsafe {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(r.0, dpi),
                s(r.1, dpi),
                s(r.2, dpi),
                s(r.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        unsafe {
            for (id, rect) in [
                (ID_CONFIRM_DESC_LABEL, DESC),
                (ID_CONFIRM_UNATTENDED_LABEL, UNATTENDED_LABEL),
                (ID_CONFIRM_UNATTENDED_DESC, UNATTENDED_DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.unattended, UNATTENDED_COMBO);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::FileOperationsConfig;

    /// コンボの並びと config 文字列が 1 対 1 で往復する。並び順と保存値を別々に書くと、
    /// 選択肢を 1 つ挟んだ瞬間に別の方針が保存される。
    #[test]
    fn choice_index_and_config_string_round_trip() {
        for (index, choice) in UnattendedPolicy::CHOICES.iter().enumerate() {
            let spelling = choice
                .map(UnattendedPolicy::as_config_str)
                .unwrap_or(UnattendedPolicy::OFF);
            assert_eq!(unattended_index(Some(spelling)), index, "{choice:?}");
        }
    }

    /// 未設定・未知の綴りは先頭（＝確認する）を選ぶ。**先頭が現行挙動であること自体**を
    /// 固定する——並びを入れ替えると、設定を触っていない利用者のコピーが黙って上書きを
    /// 始める。
    #[test]
    fn the_first_choice_is_the_current_behaviour() {
        assert_eq!(unattended_index(None), 0);
        assert_eq!(unattended_index(Some("bogus")), 0);
        assert_eq!(
            UnattendedPolicy::CHOICES[0],
            None,
            "先頭は「確認する」でなければならない"
        );
    }

    /// 設定に既に入っている値がコンボの初期選択になる。
    #[test]
    fn saved_values_select_their_own_entry() {
        let saved = FileOperationsConfig {
            flatten_separator: None,
            copy_acl: None,
            move_acl: None,
            preserve_dir_timestamps: None,
            parallel_transfers: None,
            verify_after_copy: None,
            verify_after_move: None,
            attention_flash_taskbar: None,
            attention_restore_minimized: None,
            paste_name_format: None,
            clipboard_history_size: None,
            unattended: Some(UnattendedPolicy::KeepNewer.as_config_str().to_string()),
            timestamp_tolerance_secs: None,
            virtual_trash_days: None,
            virtual_trash_max_mb: None,
            operation_log_max_entries: None,
        };
        assert_eq!(
            unattended_index(saved.unattended.as_deref()),
            UnattendedPolicy::CHOICES.len() - 1
        );
    }

    /// 折り返すラベルは、**ja と en の両方**で予約した行数に収まる（#1384 の測定器）。
    ///
    /// このパネルの高さは #1448 が**実機で 2 度切ってから**決めた値（ラベルの余裕 0px と、
    /// en だけ 8 行必要なのに 7 行しか取っていなかった説明）。式で縛っておかないと、文言を
    /// 1 文足した次の回に同じ形で戻る——`ja は 6 行で収まるので日本語だけ見ていると
    /// 気付けない`。
    #[test]
    fn label_heights_fit_both_languages() {
        use crate::presentation::dialogs::layout_constants::{
            estimated_label_rows, ftl_message, reserved_label_rows,
        };

        let labels = [
            (
                "settings-confirm-automation-description",
                DESC.2,
                DESC.3,
                "説明",
            ),
            (
                "settings-confirm-automation-unattended-label",
                UNATTENDED_LABEL.2,
                UNATTENDED_LABEL.3,
                "無人モードの見出し",
            ),
            (
                "settings-confirm-automation-unattended-description",
                UNATTENDED_DESC.2,
                UNATTENDED_DESC.3,
                "無人モードの説明",
            ),
        ];

        for locale in ["ja", "en"] {
            for (key, width, height, what) in labels {
                let text = ftl_message(locale, key);
                let needed = estimated_label_rows(&text, width);
                let reserved = reserved_label_rows(height);
                assert!(
                    needed <= reserved,
                    "{locale} の{what}（{key}）が {needed} 行必要なのに {reserved} 行しか\
                     取っていない: {text}"
                );
            }
        }
    }

    /// 表示名は選択肢ごとに違う。同じ文言が 2 つ並ぶと、利用者はどちらを選んだか分からない
    /// まま設定を保存する（i18n キーの写し間違いはこの形で出る）。
    #[test]
    fn every_choice_has_its_own_label() {
        let labels: Vec<String> = UnattendedPolicy::CHOICES
            .iter()
            .map(|c| choice_label(*c))
            .collect();
        let unique: std::collections::BTreeSet<&String> = labels.iter().collect();
        assert_eq!(unique.len(), labels.len(), "{labels:?}");
    }
}
