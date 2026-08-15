use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WINDOW_STYLE, WS_CHILD, WS_GROUP, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::{ControlBuilder, NoTabStop};
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_RADIO_THEME_SYSTEM: i32 = 500;
pub const ID_RADIO_THEME_LIGHT: i32 = 501;
pub const ID_RADIO_THEME_DARK: i32 = 502;
pub const ID_THEME_EFFECTS_LABEL: i32 = 503;
pub const ID_CHECK_THEME_BACKDROP: i32 = 504;
pub const ID_CHECK_THEME_ANIMATIONS: i32 = 505;
pub const ID_THEME_EFFECTS_DESC: i32 = 506;

const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// 描画効果（#1421）の設定値。チェックが「自動判定に任せる」で、外すと強制的に切る。
const EFFECT_AUTO: &str = "auto";
const EFFECT_OFF: &str = "off";

// 行送りは 96dpi 換算。ラジオは従来どおり 44/72/100 に置き、描画効果はその下へ足す。
const MODE_LABEL: (i32, i32, i32, i32) = (16, 16, 120, 20);
const MODE_SYSTEM: (i32, i32, i32, i32) = (16, 44, 160, 24);
const MODE_LIGHT: (i32, i32, i32, i32) = (16, 72, 160, 24);
const MODE_DARK: (i32, i32, i32, i32) = (16, 100, 160, 24);
const EFFECTS_LABEL: (i32, i32, i32, i32) = (16, 140, 460, 20);
const EFFECTS_BACKDROP: (i32, i32, i32, i32) = (16, 168, 460, 24);
const EFFECTS_ANIMATIONS: (i32, i32, i32, i32) = (16, 196, 460, 24);
// 説明は **4 行ぶん**取る。高さは最も嵩む言語で決める（#1375 の watch パネルと同じ見積もり）
// ——日本語は 2 行で収まるが、英語は 1 行あたりの文字数が多いぶん行数が増える。
const EFFECTS_DESC: (i32, i32, i32, i32) = (16, 228, 460, 88);

const THEME_IDS: [i32; 7] = [
    ID_RADIO_THEME_SYSTEM,
    ID_RADIO_THEME_LIGHT,
    ID_RADIO_THEME_DARK,
    ID_THEME_EFFECTS_LABEL,
    ID_CHECK_THEME_BACKDROP,
    ID_CHECK_THEME_ANIMATIONS,
    ID_THEME_EFFECTS_DESC,
];

/// テーマカテゴリのパネル。テーマモード（system/light/dark）のラジオボタンと、
/// 描画効果の手動 OFF（#1421）のチェックボックスを保持する。
///
/// テーマモードは `config.theme.mode` に、フォント設定（`font_family`/`font_size`）は
/// `FontPanel` に分かれるが、いずれも `config.theme` を clone→変更→格納する。
/// パネルは index 順（テーマ=4 → フォント=5）に `write_to_config` されるため、
/// 双方の書き込みが互いを破壊しない。
pub struct ThemePanel {
    container: HWND,
    system: HWND,
    light: HWND,
    dark: HWND,
    backdrop: HWND,
    animations: HWND,
}

/// チェック状態を保存する文字列へ写す。**チェック＝`"auto"`**（自動判定に任せる）で、
/// 外したときだけ `"off"`。
///
/// `"on"` を書かないのは、この設定が「必ず出す」ではなく「自動判定を殺さない」を意味するため
/// （ハイコントラストや OS のアニメーション設定は `"auto"` でも効く）。
fn effect_value(checked: bool) -> &'static str {
    if checked { EFFECT_AUTO } else { EFFECT_OFF }
}

/// テーマパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let theme_config = config.theme.clone().unwrap_or_default();

    // パネル先頭のコントロールにも `WS_GROUP` を付ける。付けないと群の先頭を探す走査が
    // 子リストの端を回り込み、最後の群とつながる（#1681 の実測。`panel_display` と同型）。
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-theme-label"))
        .style(WS_CHILD | WS_VISIBLE | WS_GROUP)
        .rect(MODE_LABEL.0, MODE_LABEL.1, MODE_LABEL.2, MODE_LABEL.3)
        .build()?;

    let system = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-system"))
        .style(WS_CHILD | WS_VISIBLE | WS_GROUP | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(MODE_SYSTEM.0, MODE_SYSTEM.1, MODE_SYSTEM.2, MODE_SYSTEM.3)
        .id(ID_RADIO_THEME_SYSTEM)
        .build()?;

    let light = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-light"))
        .no_tab_stop(NoTabStop::RadioGroupMember)
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(MODE_LIGHT.0, MODE_LIGHT.1, MODE_LIGHT.2, MODE_LIGHT.3)
        .id(ID_RADIO_THEME_LIGHT)
        .build()?;

    let dark = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-dark"))
        .no_tab_stop(NoTabStop::RadioGroupMember)
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(MODE_DARK.0, MODE_DARK.1, MODE_DARK.2, MODE_DARK.3)
        .id(ID_RADIO_THEME_DARK)
        .build()?;

    // 描画効果の手動 OFF（#1421）。ラジオのグループは**次に `WS_GROUP` を持つコントロール**まで
    // 続くので、直後のこのラベルで切る。**STATIC も群の一員になる**（矢印キーが使う
    // `GetNextDlgGroupItem` は Tab の `GetNextDlgTabItem` と違って `WS_TABSTOP` を見ない）ので、
    // 切るのは下の `backdrop` ではなくここでなければならない——`backdrop` で切ると、ダークから
    // 下矢印を押した先がこのラベルになる（#1681 の実測）。
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-theme-effects-label"))
        .style(WS_CHILD | WS_VISIBLE | WS_GROUP)
        .rect(
            EFFECTS_LABEL.0,
            EFFECTS_LABEL.1,
            EFFECTS_LABEL.2,
            EFFECTS_LABEL.3,
        )
        .id(ID_THEME_EFFECTS_LABEL)
        .build()?;

    let backdrop = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-effects-backdrop"))
        .style(WS_CHILD | WS_VISIBLE | WS_GROUP | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            EFFECTS_BACKDROP.0,
            EFFECTS_BACKDROP.1,
            EFFECTS_BACKDROP.2,
            EFFECTS_BACKDROP.3,
        )
        .id(ID_CHECK_THEME_BACKDROP)
        .build()?;

    let animations = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-effects-animations"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            EFFECTS_ANIMATIONS.0,
            EFFECTS_ANIMATIONS.1,
            EFFECTS_ANIMATIONS.2,
            EFFECTS_ANIMATIONS.3,
        )
        .id(ID_CHECK_THEME_ANIMATIONS)
        .build()?;

    // 説明文もチェックボックスの群を切る（同上。切らないとアニメーションから下矢印で
    // 説明文へ着地する）。
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-theme-effects-description"))
        .style(WS_CHILD | WS_VISIBLE | WS_GROUP)
        .rect(
            EFFECTS_DESC.0,
            EFFECTS_DESC.1,
            EFFECTS_DESC.2,
            EFFECTS_DESC.3,
        )
        .id(ID_THEME_EFFECTS_DESC)
        .build()?;

    unsafe {
        let (sys_chk, light_chk, dark_chk) = match theme_config.mode.as_str() {
            "light" => (BST_UNCHECKED, BST_CHECKED, BST_UNCHECKED),
            "dark" => (BST_UNCHECKED, BST_UNCHECKED, BST_CHECKED),
            _ => (BST_CHECKED, BST_UNCHECKED, BST_UNCHECKED),
        };
        SendMessageW(system, BM_SETCHECK, Some(WPARAM(sys_chk)), Some(LPARAM(0)));
        SendMessageW(light, BM_SETCHECK, Some(WPARAM(light_chk)), Some(LPARAM(0)));
        SendMessageW(dark, BM_SETCHECK, Some(WPARAM(dark_chk)), Some(LPARAM(0)));

        // 初期状態は解決側と同じ述語で決める（"auto" も未知の値も空欄もチェック済み＝自動判定）。
        let check = |on: bool| if on { BST_CHECKED } else { BST_UNCHECKED };
        SendMessageW(
            backdrop,
            BM_SETCHECK,
            Some(WPARAM(check(theme_config.backdrop_allowed()))),
            Some(LPARAM(0)),
        );
        SendMessageW(
            animations,
            BM_SETCHECK,
            Some(WPARAM(check(theme_config.animations_allowed()))),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &THEME_IDS, h_font);

    Ok(Box::new(ThemePanel {
        container: parent,
        system,
        light,
        dark,
        backdrop,
        animations,
    }))
}

impl SettingsPanel for ThemePanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let is_checked = |hwnd: HWND| -> bool {
            let r = unsafe {
                SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize
            };
            r == BST_CHECKED
        };
        let mode = if is_checked(self.dark) {
            "dark"
        } else if is_checked(self.light) {
            "light"
        } else {
            "system"
        };
        let mut theme = config.theme.clone().unwrap_or_default();
        theme.mode = mode.to_string();
        theme.backdrop = effect_value(is_checked(self.backdrop)).to_string();
        theme.animations = effect_value(is_checked(self.animations)).to_string();
        config.theme = Some(theme);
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
                (ID_THEME_EFFECTS_LABEL, EFFECTS_LABEL),
                (ID_THEME_EFFECTS_DESC, EFFECTS_DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.system, MODE_SYSTEM);
        place(self.light, MODE_LIGHT);
        place(self.dark, MODE_DARK);
        place(self.backdrop, EFFECTS_BACKDROP);
        place(self.animations, EFFECTS_ANIMATIONS);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &THEME_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ThemeConfig;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// #1681: パネル内のコントロールが Tab 巡回に入り、テーマのラジオは矢印キーで群内に閉じる
    /// （`panel_display` と同型。ラジオを持つ設定パネルはこの 2 つだけ）。
    #[test]
    fn the_theme_radios_form_a_group_reachable_by_tab() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("テーマパネルを作れない");

        let system = host.control(ID_RADIO_THEME_SYSTEM);
        let light = host.control(ID_RADIO_THEME_LIGHT);
        let dark = host.control(ID_RADIO_THEME_DARK);
        let backdrop = host.control(ID_CHECK_THEME_BACKDROP);

        assert_eq!(
            host.next_tab_item(host.start()),
            system,
            "先頭のラジオへ Tab が届かない（手前の STATIC は巡回の対象外）"
        );
        assert_eq!(
            host.next_tab_item(system),
            backdrop,
            "Tab はラジオ群をまたいで描画効果のチェックボックスへ進む"
        );

        assert_eq!(
            host.next_group_item(system),
            light,
            "矢印キーで次のラジオへ移らない"
        );
        assert_eq!(
            host.next_group_item(light),
            dark,
            "矢印キーで次のラジオへ移らない"
        );
        assert_eq!(
            host.next_group_item(dark),
            system,
            "群の末尾から先頭へ折り返さない（描画効果のラベルまで伸びている）"
        );

        // STATIC も群の一員なので、説明文で切らないと矢印キーが説明文へ着地する。
        assert_eq!(
            host.next_group_item(host.control(ID_CHECK_THEME_ANIMATIONS)),
            backdrop,
            "描画効果のチェックボックス群が説明文まで伸びている"
        );
    }

    /// チェックの有無が保存値へ写り、**その保存値を解決側がそのまま読む**（#1420 / #1375 と同じ形）。
    ///
    /// パネルが `"on"` のような自分だけの綴りを書くと、解決側（`ThemeConfig::*_allowed`）が
    /// 「未知＝auto」へ倒すので、外したチェックが次の起動で戻る。往復で縛る。
    #[test]
    fn the_written_value_is_the_effective_value() {
        for checked in [true, false] {
            let config = ThemeConfig {
                backdrop: effect_value(checked).to_string(),
                animations: effect_value(checked).to_string(),
                ..Default::default()
            };
            assert_eq!(
                config.backdrop_allowed(),
                checked,
                "チェック {checked} が backdrop へ往復すること"
            );
            assert_eq!(
                config.animations_allowed(),
                checked,
                "チェック {checked} が animations へ往復すること"
            );
        }
    }

    /// コントロールが縦に重ならず、ボタン領域より上に収まっている（#867 / #1375 と同型）。
    #[test]
    fn controls_do_not_overlap_and_fit_above_the_buttons() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        let rows = [
            ("テーマのラベル", MODE_LABEL),
            ("システム", MODE_SYSTEM),
            ("ライト", MODE_LIGHT),
            ("ダーク", MODE_DARK),
            ("描画効果のラベル", EFFECTS_LABEL),
            ("半透明の背景", EFFECTS_BACKDROP),
            ("アニメーション", EFFECTS_ANIMATIONS),
            ("描画効果の説明", EFFECTS_DESC),
        ];
        for pair in rows.windows(2) {
            let (upper_name, upper) = pair[0];
            let (lower_name, lower) = pair[1];
            assert!(
                upper.1 + upper.3 <= lower.1,
                "{upper_name}（y={}..{}）が {lower_name}（y={}）に食い込んでいる",
                upper.1,
                upper.1 + upper.3,
                lower.1
            );
        }

        let bottom = EFFECTS_DESC.1 + EFFECTS_DESC.3;
        assert!(
            bottom <= BUTTON_AREA_TOP,
            "最下端 {bottom} が OK/キャンセルの領域（{BUTTON_AREA_TOP}）へはみ出している"
        );
    }
}
