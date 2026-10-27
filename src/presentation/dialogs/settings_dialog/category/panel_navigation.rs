//! 「移動 > カーソル」パネル（#1482）。カーソル・マウスによる移動の既定動作（`[navigation]`）を
//! チェックボックスで切り替える。
//!
//! 持つのは 4 つ（どれも既定オフ）に、#2589 で他のパネルから移した 2 つを末尾に足した 6 つ:
//!
//! - 一覧の端で ↑↓ を押すと反対の端へ回る（`wrap_cursor`）
//! - グループ非表示のとき、左ペインの ← / 右ペインの → で親フォルダーへ移動する
//!   （`side_arrow_go_up`）
//! - 親の無い場所で Backspace を押すとドライブ一覧へ移動する（`root_backspace_drives`）
//! - 一覧の余白のダブルクリックで親フォルダーへ移動する（`blank_double_click_go_up`, #1506）
//!
//! 最後の 1 つは #1482 まで「表示」パネルにあった。「表示」は 96dpi 換算の残り高さが
//! 乏しく、移動の設定を足す場所が無かったので、同じ `[navigation]` セクションを書く 4 つを
//! ここへまとめた。config のキーは変えていないので、既存の `config.toml` はそのまま読める。
//!
//! 末尾の 2 つは #2589 で移した:
//!
//! - ドライブ切替で前回のフォルダーへ戻る（`remember_drive_dirs`, #1350, 既定オン）。
//!   「タブ」パネルにあった。
//! - 即時フィルター中の「上へ」でまずフィルターを解除する（`filter.clear_on_go_up`, #1442,
//!   既定オフ）。「表示」パネルにあった。書き先は `[filter]` で、`[navigation]` ではない。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（3000 番台まで使用中）。
pub const ID_CHECK_WRAP_CURSOR: i32 = 3100;
pub const ID_CHECK_SIDE_ARROW_GO_UP: i32 = 3101;
pub const ID_CHECK_ROOT_BACKSPACE_DRIVES: i32 = 3102;
pub const ID_CHECK_BLANK_DBLCLICK_GO_UP: i32 = 3103;
pub const ID_CHECK_REMEMBER_DRIVE_DIRS: i32 = 3104;
pub const ID_CHECK_FILTER_CLEAR_ON_GO_UP: i32 = 3105;

// 行の矩形（96dpi 換算・`(x, y, width, height)`）。**`create` と `reposition` はこの表だけを
// 見る**（`panel_layout.rs` と同じ流儀）。
const ROW_WRAP_CURSOR: (i32, i32, i32, i32) = (16, 16, 460, 24);
const ROW_SIDE_ARROW_GO_UP: (i32, i32, i32, i32) = (16, 48, 460, 24);
const ROW_ROOT_BACKSPACE_DRIVES: (i32, i32, i32, i32) = (16, 80, 460, 24);
const ROW_BLANK_DBLCLICK_GO_UP: (i32, i32, i32, i32) = (16, 112, 460, 24);
const ROW_REMEMBER_DRIVE_DIRS: (i32, i32, i32, i32) = (16, 144, 460, 24);
const ROW_FILTER_CLEAR_ON_GO_UP: (i32, i32, i32, i32) = (16, 176, 460, 24);

/// 生成順に並べた行の矩形。`reposition` が [`NavigationPanel::controls_in_row_order`] と
/// **同じ長さの配列**として対にするので、片方だけ増やすとコンパイルが通らない。
const ROWS: [(i32, i32, i32, i32); 6] = [
    ROW_WRAP_CURSOR,
    ROW_SIDE_ARROW_GO_UP,
    ROW_ROOT_BACKSPACE_DRIVES,
    ROW_BLANK_DBLCLICK_GO_UP,
    ROW_REMEMBER_DRIVE_DIRS,
    ROW_FILTER_CLEAR_ON_GO_UP,
];

/// フォント適用の対象。件数は `ROWS` と突き合わせる。
const NAVIGATION_IDS: [i32; ROWS.len()] = [
    ID_CHECK_WRAP_CURSOR,
    ID_CHECK_SIDE_ARROW_GO_UP,
    ID_CHECK_ROOT_BACKSPACE_DRIVES,
    ID_CHECK_BLANK_DBLCLICK_GO_UP,
    ID_CHECK_REMEMBER_DRIVE_DIRS,
    ID_CHECK_FILTER_CLEAR_ON_GO_UP,
];

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// 移動カテゴリのパネル。
pub struct NavigationPanel {
    container: HWND,
    wrap_cursor: HWND,
    side_arrow_go_up: HWND,
    root_backspace_drives: HWND,
    blank_dblclick_go_up: HWND,
    remember_drive_dirs: HWND,
    filter_clear_on_go_up: HWND,
}

/// 移動パネルのコントロールを生成する。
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
        // 既定はオフ。`[navigation]` セクションが無い旧 config も未チェックで開く。
        let check = if on { BST_CHECKED } else { BST_UNCHECKED };
        unsafe {
            SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
        }
        anyhow::Ok(hwnd)
    };

    let wrap_cursor = make(
        crate::fl!("settings-navigation-wrap-cursor"),
        ROW_WRAP_CURSOR,
        ID_CHECK_WRAP_CURSOR,
        config.wrap_cursor(),
    )?;
    let side_arrow_go_up = make(
        crate::fl!("settings-navigation-side-arrow-go-up"),
        ROW_SIDE_ARROW_GO_UP,
        ID_CHECK_SIDE_ARROW_GO_UP,
        config.side_arrow_goes_up(),
    )?;
    let root_backspace_drives = make(
        crate::fl!("settings-navigation-root-backspace-drives"),
        ROW_ROOT_BACKSPACE_DRIVES,
        ID_CHECK_ROOT_BACKSPACE_DRIVES,
        config.root_backspace_opens_drives(),
    )?;
    let blank_dblclick_go_up = make(
        crate::fl!("settings-navigation-blank-dblclick-go-up"),
        ROW_BLANK_DBLCLICK_GO_UP,
        ID_CHECK_BLANK_DBLCLICK_GO_UP,
        config.blank_double_click_goes_up(),
    )?;
    // ドライブごとの最終訪問ディレクトリの記憶（#1350）。**既定はオン**で、`[navigation]` が
    // 無い旧 config もチェック付きで開く。
    let remember_drive_dirs = make(
        crate::fl!("settings-tab-remember-drive-dirs"),
        ROW_REMEMBER_DRIVE_DIRS,
        ID_CHECK_REMEMBER_DRIVE_DIRS,
        config.remember_drive_dirs(),
    )?;
    // 即時フィルター中の「上へ」（#1442）。既定はオフ。
    let filter_clear_on_go_up = make(
        crate::fl!("settings-display-filter-clear-on-go-up"),
        ROW_FILTER_CLEAR_ON_GO_UP,
        ID_CHECK_FILTER_CLEAR_ON_GO_UP,
        config.filter_clear_on_go_up(),
    )?;

    DialogHelper::apply_font_to_controls(parent, &NAVIGATION_IDS, h_font);

    Ok(Box::new(NavigationPanel {
        container: parent,
        wrap_cursor,
        side_arrow_go_up,
        root_backspace_drives,
        blank_dblclick_go_up,
        remember_drive_dirs,
        filter_clear_on_go_up,
    }))
}

impl NavigationPanel {
    /// `ROWS` と 1:1 で対応する、生成順のコントロール。
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.wrap_cursor,
            self.side_arrow_go_up,
            self.root_backspace_drives,
            self.blank_dblclick_go_up,
            self.remember_drive_dirs,
            self.filter_clear_on_go_up,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for NavigationPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        write_navigation(
            config,
            NavigationChecks {
                wrap_cursor: Self::is_checked(self.wrap_cursor),
                side_arrow_go_up: Self::is_checked(self.side_arrow_go_up),
                root_backspace_drives: Self::is_checked(self.root_backspace_drives),
                blank_dblclick_go_up: Self::is_checked(self.blank_dblclick_go_up),
            },
        );
        write_remember_drive_dirs(config, Self::is_checked(self.remember_drive_dirs));
        write_filter_clear_on_go_up(config, Self::is_checked(self.filter_clear_on_go_up));
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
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
        DialogHelper::apply_font_to_controls(self.container, &NAVIGATION_IDS, font);
    }
}

/// 4 つのチェックボックスの状態。
#[derive(Clone, Copy, Debug)]
struct NavigationChecks {
    wrap_cursor: bool,
    side_arrow_go_up: bool,
    root_backspace_drives: bool,
    blank_dblclick_go_up: bool,
}

/// チェック状態を `[navigation]` へ書き出す。
///
/// **既定側（オフ）も明示的に `Some(false)` で書く。** 書かないと、一度オンにしてから戻したときに
/// `= true` が残り、設定で切ったのに動作が続く（#1429 / #1442 / #1506 と同じ形）。同じセクションの
/// 他のキー（`double_click` / `remember_*`）は `get_or_insert_with` で取り回すので巻き添えにしない。
///
/// `write_to_config` から切り出してあるのは、コントロールを作らずにこの規則を固定するため。
fn write_navigation(config: &mut Config, checks: NavigationChecks) {
    let nav = config.navigation.get_or_insert_with(Default::default);
    nav.wrap_cursor = Some(checks.wrap_cursor);
    nav.side_arrow_go_up = Some(checks.side_arrow_go_up);
    nav.root_backspace_drives = Some(checks.root_backspace_drives);
    nav.blank_double_click_go_up = Some(checks.blank_dblclick_go_up);
}

/// ドライブごとの最終訪問ディレクトリの記憶（#1350）のチェック状態を `[navigation]` へ書き出す。
///
/// 余白のダブルクリック（#1506, `write_navigation`）と同じく**既定側（オン）も明示的に書く**。
/// 書かないと、一度オフにしてから戻したときに `remember_drive_dirs = false` が残り、設定で戻した
/// のに記憶が働かないままになる。
fn write_remember_drive_dirs(config: &mut Config, checked: bool) {
    config
        .navigation
        .get_or_insert_with(Default::default)
        .remember_drive_dirs = Some(checked);
}

/// 即時フィルター中の「上へ」でまずフィルターを解除するか（#1442）のチェック状態を `[filter]` へ
/// 書き出す。
///
/// 減光（#1429）と同じく**既定側（オフ）も明示的に書く**。書かないと、一度オンにしてから
/// 戻したときに `clear_on_go_up = true` が残り、設定で切ったのに 2 段階のままになる。
///
/// `write_to_config` から切り出してあるのは、コントロールを作らずにこの規則を固定するため。
fn write_filter_clear_on_go_up(config: &mut Config, checked: bool) {
    config
        .filter
        .get_or_insert_with(Default::default)
        .clear_on_go_up = Some(checked);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{FilterConfig, NavigationConfig};
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
    use std::collections::BTreeMap;

    /// 行が重ならず、生成順どおりに上から下へ積まれ、パネルの中に収まること。件数を
    /// `NAVIGATION_IDS` と突き合わせるので、コントロールを足して `ROWS` へ載せ忘れても落ちる。
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        assert_eq!(ROWS.len(), NAVIGATION_IDS.len());
        let mut previous_bottom = 0;
        for (index, &(x, y, width, height)) in ROWS.iter().enumerate() {
            assert_eq!(x, 16, "行 {index}: 左端は揃える");
            assert!(width > 0 && height > 0, "行 {index}: 大きさが 0");
            assert!(
                y >= previous_bottom,
                "行 {index}: y={y} が直前の行の下端 {previous_bottom} と重なる"
            );
            previous_bottom = y + height;
        }
        assert!(
            previous_bottom <= BUTTON_AREA_TOP,
            "最下端 {previous_bottom} がパネルの高さ {BUTTON_AREA_TOP} を超えている"
        );
    }

    /// コントロール id が重ならず、他のパネルの帯と衝突しない（3100 番台）。
    #[test]
    fn the_ids_are_distinct_and_in_this_panels_band() {
        let mut ids = NAVIGATION_IDS.to_vec();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), NAVIGATION_IDS.len(), "id が重複している");
        assert!(NAVIGATION_IDS.iter().all(|id| (3100..3200).contains(id)));
    }

    /// 6 つのチェックボックスが Tab 巡回に入り、それぞれ 1 コントロール 1 群で閉じる。
    #[test]
    fn the_checkboxes_are_reachable_by_tab_and_each_closes_its_group() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("移動パネルを作れない");

        let first = host.control(ID_CHECK_WRAP_CURSOR);
        assert_eq!(host.next_tab_item(host.start()), first);
        assert_eq!(
            host.next_tab_item(first),
            host.control(ID_CHECK_SIDE_ARROW_GO_UP)
        );
        for id in NAVIGATION_IDS {
            let hwnd = host.control(id);
            assert_eq!(
                host.next_group_item(hwnd),
                hwnd,
                "id={id} の群が隣へ伸びている"
            );
        }
    }

    /// 初期状態は config を映す。既定は「ドライブ切替で前回のフォルダー」（#1350）だけがオンで、
    /// ほかはオフ。オンにした項目だけがチェック付きで開く。
    #[test]
    fn the_panel_opens_with_the_config_state() {
        let state = |config: &Config| {
            let host = PanelHost::visible();
            create(host.container(), HFONT::default(), 96, config).expect("パネルを作れない");
            NAVIGATION_IDS.map(|id| NavigationPanel::is_checked(host.control(id)))
        };
        assert_eq!(
            state(&Config::default()),
            [false, false, false, false, true, false]
        );

        let config = Config {
            navigation: Some(NavigationConfig {
                wrap_cursor: Some(true),
                root_backspace_drives: Some(true),
                remember_drive_dirs: Some(false),
                ..Default::default()
            }),
            filter: Some(FilterConfig {
                clear_on_go_up: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(state(&config), [true, false, true, false, false, true]);
    }

    /// オフへ戻した設定は `Some(false)` として書き出す。キーごと消すと旧 `true` が生き残る。
    /// 同じセクションの手書きキー（`double_click` / `remember_*`）は巻き添えで消えない。
    #[test]
    fn turning_everything_off_writes_false_and_keeps_the_other_keys() {
        let mut double_click = BTreeMap::new();
        double_click.insert("Ctrl".to_string(), "open-in-new-tab".to_string());
        let mut config = Config {
            navigation: Some(NavigationConfig {
                wrap_cursor: Some(true),
                side_arrow_go_up: Some(true),
                root_backspace_drives: Some(true),
                blank_double_click_go_up: Some(true),
                double_click: Some(double_click.clone()),
                remember_drive_dirs: Some(false),
                remember_cursor_positions: Some(false),
            }),
            ..Default::default()
        };

        write_navigation(
            &mut config,
            NavigationChecks {
                wrap_cursor: false,
                side_arrow_go_up: false,
                root_backspace_drives: false,
                blank_dblclick_go_up: false,
            },
        );

        let nav = config.navigation.as_ref().expect("[navigation] は残る");
        assert_eq!(nav.wrap_cursor, Some(false));
        assert_eq!(nav.side_arrow_go_up, Some(false));
        assert_eq!(nav.root_backspace_drives, Some(false));
        assert_eq!(nav.blank_double_click_go_up, Some(false));
        assert!(!config.wrap_cursor());
        assert!(!config.side_arrow_goes_up());
        assert!(!config.root_backspace_opens_drives());
        assert!(!config.blank_double_click_goes_up());
        assert_eq!(nav.double_click, Some(double_click));
        assert_eq!(nav.remember_drive_dirs, Some(false));
        assert_eq!(nav.remember_cursor_positions, Some(false));
    }

    /// `[navigation]` が無い旧 config でも、オンにすればセクションごと作られ、各項目が独立に効く。
    #[test]
    fn turning_items_on_creates_the_section_and_each_is_independent() {
        let mut config = Config::default();
        write_navigation(
            &mut config,
            NavigationChecks {
                wrap_cursor: false,
                side_arrow_go_up: true,
                root_backspace_drives: false,
                blank_dblclick_go_up: true,
            },
        );
        assert!(!config.wrap_cursor());
        assert!(config.side_arrow_goes_up());
        assert!(!config.root_backspace_opens_drives());
        assert!(config.blank_double_click_goes_up());
    }

    /// #1350: オフへ戻した設定は `Some(false)` として書き出す。キーごと消すと旧 `true` が
    /// 生き残り、設定で切ったのにドライブの記憶が働き続ける。
    #[test]
    fn turning_the_remember_drive_dirs_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            navigation: Some(NavigationConfig {
                remember_drive_dirs: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };

        write_remember_drive_dirs(&mut config, false);

        assert_eq!(
            config
                .navigation
                .as_ref()
                .expect("[navigation] は残る")
                .remember_drive_dirs,
            Some(false)
        );
        assert!(!config.remember_drive_dirs());
    }

    /// #1350: `[navigation]` セクションが無い旧 config でも、オンにすればセクションごと
    /// 作られる。
    #[test]
    fn turning_the_remember_drive_dirs_on_creates_the_section() {
        let mut config = Config::default();

        write_remember_drive_dirs(&mut config, true);

        assert!(config.remember_drive_dirs());
    }

    /// #1442: オフへ戻した設定は `Some(false)` として書き出す。キーごと消すと旧 `true` が
    /// 生き残り、設定で切ったのに「上へ」が 2 段階のままになる。
    #[test]
    fn turning_the_filter_clear_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            filter: Some(FilterConfig {
                clear_on_go_up: Some(true),
                hide_patterns: None,
                held_scopes_operations: None,
            }),
            ..Default::default()
        };

        write_filter_clear_on_go_up(&mut config, false);

        assert_eq!(
            config
                .filter
                .as_ref()
                .expect("[filter] は残る")
                .clear_on_go_up,
            Some(false)
        );
        assert!(!config.filter_clear_on_go_up());
    }

    /// #1442: `[filter]` セクションが無い旧 config でも、オンにすればセクションごと作られる。
    #[test]
    fn turning_the_filter_clear_on_creates_the_section() {
        let mut config = Config::default();

        write_filter_clear_on_go_up(&mut config, true);

        assert!(config.filter_clear_on_go_up());
    }
}
