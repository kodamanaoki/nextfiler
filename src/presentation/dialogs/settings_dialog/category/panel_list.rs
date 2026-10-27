//! 「一般 > 一覧」パネル（#2589）。ファイル一覧の見せ方と並び・列の既定を切り替める。
//!
//! #2589 まで「表示」パネル（`panel_display.rs`）にあった 5 つ（非アクティブペインの減光 #1429・
//! 交互行色 #1430・自然順ソート #1357・全列の常時オートフィット #1829・列の自動非表示 #1422）。
//! config のキーは変えていない。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// id の値は「表示」パネルから引き継いだ（空き番は詰め直さない）。
pub const ID_CHECK_DIM_INACTIVE_PANE: i32 = 405;
pub const ID_CHECK_NATURAL_SORT: i32 = 406;
pub const ID_CHECK_ALTERNATING_ROWS: i32 = 412;
pub const ID_CHECK_AUTO_FIT_COLUMNS: i32 = 413;
pub const ID_CHECK_AUTO_HIDE_COLUMNS: i32 = 414;

// 行の矩形（96dpi 換算・`(x, y, width, height)`）。**`create` と `reposition` はこの表だけを
// 見る**（座標を両方へ書くと、行を足した人が片方だけ直して DPI 変更でパネルが崩れる。#1505）。
const ROW_DIM_INACTIVE_PANE: (i32, i32, i32, i32) = (16, 16, 460, 24);
const ROW_ALTERNATING_ROWS: (i32, i32, i32, i32) = (16, 48, 460, 24);
const ROW_NATURAL_SORT: (i32, i32, i32, i32) = (16, 80, 460, 24);
const ROW_AUTO_FIT_COLUMNS: (i32, i32, i32, i32) = (16, 112, 460, 24);
// 幅が足りないとき優先度の低い列から自動で隠すか（#1422）。オートフィットの直後。
const ROW_AUTO_HIDE_COLUMNS: (i32, i32, i32, i32) = (16, 144, 460, 24);

/// 生成順に並べた行の矩形。`reposition` が [`ListPanel::controls_in_row_order`] と
/// **同じ長さの配列**として対にするので、片方だけ増やすとコンパイルが通らない。
///
/// 件数は `LIST_IDS` とも突き合わせる（`the_rows_stack_without_overlapping_inside_the_panel`）。
const ROWS: [(i32, i32, i32, i32); 5] = [
    ROW_DIM_INACTIVE_PANE,
    ROW_ALTERNATING_ROWS,
    ROW_NATURAL_SORT,
    ROW_AUTO_FIT_COLUMNS,
    ROW_AUTO_HIDE_COLUMNS,
];

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// フォント適用の対象。ラベルも含める（含めないとダイアログのフォントが当たらず、
/// システム既定の見た目のまま残る）。
const LIST_IDS: [i32; ROWS.len()] = [
    ID_CHECK_DIM_INACTIVE_PANE,
    ID_CHECK_ALTERNATING_ROWS,
    ID_CHECK_NATURAL_SORT,
    ID_CHECK_AUTO_FIT_COLUMNS,
    ID_CHECK_AUTO_HIDE_COLUMNS,
];

/// 一覧カテゴリのパネル。非アクティブペインの減光・交互行色・自然順ソート・全列の常時
/// オートフィット・列の自動非表示のチェックボックスを保持する。
pub struct ListPanel {
    container: HWND,
    dim_inactive_pane: HWND,
    alternating_rows: HWND,
    natural_sort: HWND,
    auto_fit_columns: HWND,
    auto_hide_columns: HWND,
}

/// 一覧パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let check_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX);

    // 生成順がそのまま Tab 順（メインループに `IsDialogMessage` が無く、順序は z オーダー）。
    let make = |text: String, row: (i32, i32, i32, i32), id: i32, on: bool| {
        let hwnd = ControlBuilder::new(parent, dpi)
            .class(w!("BUTTON"))
            .text(&text)
            .style(check_style)
            .rect(row.0, row.1, row.2, row.3)
            .id(id)
            .build()?;
        let check = if on { BST_CHECKED } else { BST_UNCHECKED };
        unsafe {
            SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
        }
        anyhow::Ok(hwnd)
    };

    // 非アクティブペインの減光（#1429）。細かい不透明度は `config.toml` の
    // `[panes] inactive_opacity`（既定 80%）で、ここは ON/OFF だけを見せる。
    // 既定はオフ。`[panes]` セクションが無い旧 config も未チェックで開く。
    let dim_inactive_pane = make(
        crate::fl!("settings-display-dim-inactive-pane"),
        ROW_DIM_INACTIVE_PANE,
        ID_CHECK_DIM_INACTIVE_PANE,
        config
            .panes
            .as_ref()
            .and_then(|p| p.dim_inactive)
            .unwrap_or(false),
    )?;
    // 交互行色（#1430）。帯の色はテーマの背景から導出し、`config.toml` の
    // `[theme] alternating_row_light` / `_dark` で上書きできる。ここは ON/OFF だけを見せる。
    // 既定はオフ。`[theme]` セクションが無い旧 config も未チェックで開く。
    let alternating_rows = make(
        crate::fl!("settings-display-alternating-rows"),
        ROW_ALTERNATING_ROWS,
        ID_CHECK_ALTERNATING_ROWS,
        config.theme.as_ref().is_some_and(|t| t.alternating_rows),
    )?;
    // 自然順ソート（#1357）。
    let natural_sort = make(
        crate::fl!("settings-display-natural-sort"),
        ROW_NATURAL_SORT,
        ID_CHECK_NATURAL_SORT,
        config.natural_sort_enabled(),
    )?;
    // 全列を常に内容へ合わせる（常時オートフィット, #1829）。既定はオフ。`[columns]` セクションが
    // 無い旧 config も未チェックで開く。
    let auto_fit_columns = make(
        crate::fl!("settings-display-auto-fit-columns"),
        ROW_AUTO_FIT_COLUMNS,
        ID_CHECK_AUTO_FIT_COLUMNS,
        config.auto_fit_columns_enabled(),
    )?;
    // 幅が足りないとき優先度の低い列から自動で隠す（#1422）。既定はオン。`[columns]` セクションが
    // 無い旧 config もチェック済みで開く。
    let auto_hide_columns = make(
        crate::fl!("settings-display-auto-hide-columns"),
        ROW_AUTO_HIDE_COLUMNS,
        ID_CHECK_AUTO_HIDE_COLUMNS,
        config.auto_hide_columns_enabled(),
    )?;

    DialogHelper::apply_font_to_controls(parent, &LIST_IDS, h_font);

    Ok(Box::new(ListPanel {
        container: parent,
        dim_inactive_pane,
        alternating_rows,
        natural_sort,
        auto_fit_columns,
        auto_hide_columns,
    }))
}

impl ListPanel {
    /// `ROWS` と 1:1 で対応する、生成順のコントロール。
    ///
    /// 長さを `ROWS` と同じに固定してあるので、行を足して片方だけ直すとコンパイルが
    /// 通らない（`zip` で組むと末尾が黙って落ちる）。
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.dim_inactive_pane,
            self.alternating_rows,
            self.natural_sort,
            self.auto_fit_columns,
            self.auto_hide_columns,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for ListPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        write_dim_inactive(config, Self::is_checked(self.dim_inactive_pane));
        write_alternating_rows(config, Self::is_checked(self.alternating_rows));
        // 既定（ON）側も明示的に書き出す。`natural_sort_enabled()` は未設定を ON と読むので、
        // 書かないと OFF にしたつもりが次回起動で ON へ戻る (#1357)。
        config.sort.get_or_insert_with(Default::default).natural =
            Some(Self::is_checked(self.natural_sort));
        write_auto_fit_columns(config, Self::is_checked(self.auto_fit_columns));
        write_auto_hide_columns(config, Self::is_checked(self.auto_hide_columns));
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            // 座標は `create` と同じ表（`ROWS`）から引く。ここへ数値を書き写すと、行を足した
            // 人が片方だけ直して DPI 変更でパネルが崩れる（#1505 のレビュー指摘）。
            for (hwnd, r) in self.controls_in_row_order().into_iter().zip(ROWS) {
                let _ = SetWindowPos(
                    hwnd,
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

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &LIST_IDS, font);
    }
}

/// 非アクティブペインの減光（#1429）のチェック状態を config へ書き出す。
///
/// **既定側（オフ）も明示的に書く。** 書かないと、一度オンにしてから戻したときに
/// `dim_inactive = true` が残る（新規タブの初期表示 #1261 と同じ理由）。手書きの
/// `inactive_opacity` は `[panes]` セクションを取り回すので巻き添えで消えない。
///
/// `write_to_config` から切り出してあるのは、コントロールを作らずにこの規則を固定するため。
fn write_dim_inactive(config: &mut Config, checked: bool) {
    config
        .panes
        .get_or_insert_with(Default::default)
        .dim_inactive = Some(checked);
}

/// 常時オートフィット（#1829）のチェック状態を config へ書き出す。
///
/// 減光（#1429）と同じく**既定側（オフ）も明示的に書く**。書かないと、一度オンにしてから戻したときに
/// `auto_fit = true` が残り、設定で切ったのに列が合わされ続ける。
///
/// `write_to_config` から切り出してあるのは、コントロールを作らずにこの規則を固定するため。
fn write_auto_fit_columns(config: &mut Config, checked: bool) {
    config.columns.get_or_insert_with(Default::default).auto_fit = Some(checked);
}

/// 列の自動非表示（#1422）のチェック状態を config へ書き出す。
///
/// 常時オートフィット（#1829）と同じく**既定側（オン）も明示的に書く**。`auto_hide_columns_enabled()`
/// は未設定をオンと読むので、キーごと消すと、オフにしたつもりが次回起動でオンへ戻る。
///
/// `write_to_config` から切り出してあるのは、コントロールを作らずにこの規則を固定するため。
fn write_auto_hide_columns(config: &mut Config, checked: bool) {
    config
        .columns
        .get_or_insert_with(Default::default)
        .auto_hide = Some(checked);
}

/// 交互行色（#1430）のチェック状態を config へ書き出す。
///
/// [`ThemeConfig::alternating_rows`] は `Option<bool>` ではなく素の `bool` なので、`false` は
/// **必ず書き出される**——「オフへ戻したらキーごと消えて旧 `true` が生き残る」（#1429 が
/// `Some(false)` を明示的に書いて避けている穴）が型の側で起こり得ない。
///
/// 既に `[theme]` を持つ config では**そのセクションの他のキーを巻き添えにしない**。`[theme]` は
/// テーマパネル（モード・描画効果）・フォントパネル（`font_family` / `font_size`）・この一覧
/// パネル（交互行色）の**3 つ**が書く唯一のセクションで、3 つとも clone-modify-write する。
///
/// [`ThemeConfig::alternating_rows`]: crate::domain::config::ThemeConfig::alternating_rows
fn write_alternating_rows(config: &mut Config, checked: bool) {
    config
        .theme
        .get_or_insert_with(Default::default)
        .alternating_rows = checked;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{ColumnsConfig, PaneConfig, ThemeConfig};
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// 行が重ならず、生成順どおりに上から下へ積まれ、パネルの中に収まること（#1505）。
    ///
    /// 生成順はそのまま Tab 順（メインループに `IsDialogMessage` が無く、順序は z オーダー）
    /// なので、**y が単調増加でないと Tab が画面を上下に飛ぶ**。件数を `LIST_IDS` と
    /// 突き合わせるので、コントロールを足して `ROWS` へ載せ忘れても落ちる。
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        assert_eq!(
            ROWS.len(),
            LIST_IDS.len(),
            "行の表とフォント適用の対象が食い違っている（コントロールを足して片方へ載せ忘れた）"
        );

        let mut previous_bottom = 0;
        for (index, &(x, y, width, height)) in ROWS.iter().enumerate() {
            assert_eq!(x, 16, "行 {index}: 左端は揃える");
            assert!(width > 0 && height > 0, "行 {index}: 大きさが 0");
            assert!(
                y >= previous_bottom,
                "行 {index}: y={y} が直前の行の下端 {previous_bottom} と重なる（生成順＝Tab 順なので、\
                 差し込んだら以降を下げること）"
            );
            previous_bottom = y + height;
        }
        assert!(
            previous_bottom <= BUTTON_AREA_TOP,
            "最下端 {previous_bottom} がパネルの高さ {BUTTON_AREA_TOP} を超えている"
        );
    }

    /// パネル内のコントロールが Tab 巡回に入り、チェックボックスは 1 つずつ群を閉じる（#1681）。
    ///
    /// 測るのは `IsDialogMessageW` が Tab / 矢印キーの行き先を決めるのに使うのと同じ 2 関数。
    /// パネルは入れ物（`WS_EX_CONTROLPARENT`）の中にあるので、**群の判定が入れ物越しでも
    /// 効くこと**まで一緒に確かめている。
    #[test]
    fn the_checkboxes_are_reachable_by_tab_and_each_closes_its_group() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("一覧パネルを作れない");

        let first = host.control(ID_CHECK_DIM_INACTIVE_PANE);
        assert_eq!(
            host.next_tab_item(host.start()),
            first,
            "パネル先頭のチェックボックスへ Tab が届かない"
        );
        assert_eq!(
            host.next_tab_item(first),
            host.control(ID_CHECK_ALTERNATING_ROWS),
            "Tab が次のチェックボックスへ進まない"
        );

        // 1 コントロール 1 群。**STATIC も群の一員になる**（`GetNextDlgGroupItem` は
        // `WS_TABSTOP` を見ない）ので、閉じていないと矢印キーが隣へ着地する（#1697）。
        for id in LIST_IDS {
            let hwnd = host.control(id);
            assert_eq!(
                host.next_group_item(hwnd),
                hwnd,
                "id={id} のチェックボックスの群が隣まで伸びている"
            );
        }
    }

    /// #1429: オフへ戻した設定は `Some(false)` として書き出す。キーごと消すと旧 `true` が
    /// 生き残り、設定で切ったのに減光が続く。
    #[test]
    fn turning_the_dim_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            panes: Some(PaneConfig {
                dim_inactive: Some(true),
                inactive_opacity: Some(70),
            }),
            ..Default::default()
        };

        write_dim_inactive(&mut config, false);

        let panes = config.panes.as_ref().expect("[panes] は残る");
        assert_eq!(panes.dim_inactive, Some(false));
        assert_eq!(
            panes.inactive_opacity,
            Some(70),
            "手書きの不透明度は巻き添えで消えない"
        );
        assert_eq!(config.inactive_pane_dim_alpha(), 0);
    }

    /// #1429: `[panes]` セクションが無い旧 config でも、オンにすればセクションごと作られる。
    #[test]
    fn turning_the_dim_on_creates_the_section() {
        let mut config = Config::default();

        write_dim_inactive(&mut config, true);

        assert_eq!(
            config.panes.as_ref().and_then(|p| p.dim_inactive),
            Some(true)
        );
        assert_eq!(
            config.inactive_pane_dim_alpha(),
            51,
            "不透明度は既定 80% で解決する"
        );
    }

    /// #1430: オフへ戻しても `[theme]` の他のキーを巻き添えにしない。
    ///
    /// `[theme]` はテーマパネル（モード・フォント・描画効果）と一覧パネル（交互行色）の
    /// **複数のパネルが書く**唯一のセクション。片方がセクションごと差し替えると、もう片方の
    /// 設定が OK のたびに消える。
    #[test]
    fn toggling_the_stripe_leaves_the_rest_of_the_theme_section_alone() {
        let mut config = Config {
            theme: Some(ThemeConfig {
                mode: "dark".into(),
                font_family: Some("Meiryo UI".into()),
                font_size: Some(11),
                backdrop: "off".into(),
                animations: "off".into(),
                alternating_rows: true,
                alternating_row_light: Some("#123456".into()),
                alternating_row_dark: Some("#654321".into()),
            }),
            ..Default::default()
        };

        write_alternating_rows(&mut config, false);

        let theme = config.theme.as_ref().expect("[theme] は残る");
        assert!(!theme.alternating_rows, "オフが書かれていない");
        assert_eq!(theme.mode, "dark");
        assert_eq!(theme.font_family.as_deref(), Some("Meiryo UI"));
        assert_eq!(theme.font_size, Some(11));
        assert_eq!(theme.backdrop, "off");
        assert_eq!(theme.animations, "off");
        assert_eq!(
            theme.alternating_row_light.as_deref(),
            Some("#123456"),
            "手書きの色は巻き添えで消えない（次にオンへ戻したとき効く）"
        );
        assert_eq!(theme.alternating_row_dark.as_deref(), Some("#654321"));
    }

    /// #1430: `[theme]` セクションが無い旧 config でも、オンにすればセクションごと作られる。
    #[test]
    fn turning_the_stripe_on_creates_the_theme_section() {
        let mut config = Config::default();

        write_alternating_rows(&mut config, true);

        assert!(
            config.theme.as_ref().is_some_and(|t| t.alternating_rows),
            "[theme] が作られてオンになっていない"
        );
    }

    /// #1829: `[columns]` セクションが無い旧 config でも、オンにすればセクションごと作られる。
    #[test]
    fn turning_the_auto_fit_on_creates_the_section() {
        let mut config = Config::default();

        write_auto_fit_columns(&mut config, true);

        assert!(config.auto_fit_columns_enabled());
    }

    /// #1829: オフへ戻した設定は `Some(false)` として書き出す。キーごと消すと旧 `true` が
    /// 生き残り、設定で切ったのに列が合わされ続ける（#1429/#1442/#1506 と同じ形）。
    #[test]
    fn turning_the_auto_fit_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            columns: Some(ColumnsConfig {
                auto_fit: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };

        write_auto_fit_columns(&mut config, false);

        assert_eq!(
            config.columns.as_ref().expect("[columns] は残る").auto_fit,
            Some(false)
        );
        assert!(!config.auto_fit_columns_enabled());
    }

    /// #1422: `[columns]` セクションが無い旧 config でも、オフにすればセクションごと作られ、
    /// 既定（オン）側へ戻した値も `Some(true)` として明示的に残る（キーごと消さない）。
    #[test]
    fn the_auto_hide_writes_both_values_explicitly() {
        let mut config = Config::default();

        write_auto_hide_columns(&mut config, false);
        assert_eq!(
            config
                .columns
                .as_ref()
                .expect("[columns] が作られる")
                .auto_hide,
            Some(false)
        );
        assert!(!config.auto_hide_columns_enabled());

        write_auto_hide_columns(&mut config, true);
        assert_eq!(
            config.columns.as_ref().expect("[columns] は残る").auto_hide,
            Some(true)
        );
        assert!(config.auto_hide_columns_enabled());
    }
}
