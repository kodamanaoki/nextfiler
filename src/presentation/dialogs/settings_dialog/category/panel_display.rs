use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, NEW_TAB_FIND_EXISTING_NEVER, NEW_TAB_FIND_EXISTING_PANE,
    NEW_TAB_LOCATION_CURRENT, NEW_TAB_LOCATION_HOME,
};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_CHECK_DUAL_PANE: i32 = 400;
pub const ID_CHECK_TREE_VIEW: i32 = 401;
pub const ID_LABEL_NEW_TAB: i32 = 402;
pub const ID_RADIO_NEW_TAB_CURRENT: i32 = 403;
pub const ID_RADIO_NEW_TAB_HOME: i32 = 404;
pub const ID_CHECK_DIM_INACTIVE_PANE: i32 = 405;
pub const ID_CHECK_NATURAL_SORT: i32 = 406;
pub const ID_CHECK_FILTER_CLEAR_ON_GO_UP: i32 = 407;
pub const ID_CHECK_NEW_TAB_FIND_EXISTING: i32 = 408;
pub const ID_CHECK_BLANK_DBLCLICK_GO_UP: i32 = 409;
pub const ID_CHECK_TOOLBAR: i32 = 410;
pub const ID_CHECK_STATUS_BAR: i32 = 411;
pub const ID_CHECK_ALTERNATING_ROWS: i32 = 412;
pub const ID_CHECK_AUTO_FIT_COLUMNS: i32 = 413;

// 行の矩形（96dpi 換算・`(x, y, width, height)`）。**`create` と `reposition` はこの表だけを
// 見る。** 座標を両方へ書いていたため、#1505 で 2 行足したときに `reposition` 側が旧座標のまま
// 取り残された（DPI 変更でパネルが崩れる）——レビュー指摘。`panel_theme.rs` と同じ流儀。
const ROW_DUAL_PANE: (i32, i32, i32, i32) = (16, 16, 220, 24);
const ROW_TREE_VIEW: (i32, i32, i32, i32) = (16, 48, 220, 24);
const ROW_TOOLBAR: (i32, i32, i32, i32) = (16, 80, 300, 24);
const ROW_STATUS_BAR: (i32, i32, i32, i32) = (16, 112, 300, 24);
const ROW_DIM_INACTIVE_PANE: (i32, i32, i32, i32) = (16, 144, 300, 24);
const ROW_ALTERNATING_ROWS: (i32, i32, i32, i32) = (16, 176, 420, 24);
// 群と群のあいだも 8px（行間と同じ）にしてある。#1829 の 1 行を足した時点で最下端が
// `BUTTON_AREA_TOP`（446）を超えたため、16px 空けていた 2 か所を詰めて 16px を捻り出した。
// 群の区切りは「新しいタブで開く場所」のラベル行が担う。**このパネルはもう 2px しか余って
// いない**ので、次に行を足すときは既存の行を削るかカテゴリを分けること
// （`the_rows_stack_without_overlapping_inside_the_panel` が超過を落とす）。
const ROW_NEW_TAB_LABEL: (i32, i32, i32, i32) = (16, 208, 300, 20);
const ROW_NEW_TAB_CURRENT: (i32, i32, i32, i32) = (16, 232, 300, 24);
const ROW_NEW_TAB_HOME: (i32, i32, i32, i32) = (16, 260, 300, 24);
const ROW_NEW_TAB_FIND_EXISTING: (i32, i32, i32, i32) = (16, 292, 420, 24);
const ROW_NATURAL_SORT: (i32, i32, i32, i32) = (16, 324, 360, 24);
const ROW_FILTER_CLEAR_ON_GO_UP: (i32, i32, i32, i32) = (16, 356, 420, 24);
const ROW_BLANK_DBLCLICK_GO_UP: (i32, i32, i32, i32) = (16, 388, 420, 24);
const ROW_AUTO_FIT_COLUMNS: (i32, i32, i32, i32) = (16, 420, 420, 24);

/// 生成順に並べた行の矩形。`reposition` が [`DisplayPanel::controls_in_row_order`] と
/// **同じ長さの配列**として対にするので、片方だけ増やすとコンパイルが通らない。
///
/// 件数は `DISPLAY_IDS` とも突き合わせる（`the_rows_stack_without_overlapping_inside_the_panel`）。
const ROWS: [(i32, i32, i32, i32); 14] = [
    ROW_DUAL_PANE,
    ROW_TREE_VIEW,
    ROW_TOOLBAR,
    ROW_STATUS_BAR,
    ROW_DIM_INACTIVE_PANE,
    ROW_ALTERNATING_ROWS,
    ROW_NEW_TAB_LABEL,
    ROW_NEW_TAB_CURRENT,
    ROW_NEW_TAB_HOME,
    ROW_NEW_TAB_FIND_EXISTING,
    ROW_NATURAL_SORT,
    ROW_FILTER_CLEAR_ON_GO_UP,
    ROW_BLANK_DBLCLICK_GO_UP,
    ROW_AUTO_FIT_COLUMNS,
];

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// フォント適用の対象。ラベルも含める（含めないとダイアログのフォントが当たらず、
/// システム既定の見た目のまま残る）。
const DISPLAY_IDS: [i32; 14] = [
    ID_CHECK_DUAL_PANE,
    ID_CHECK_TREE_VIEW,
    ID_CHECK_TOOLBAR,
    ID_CHECK_STATUS_BAR,
    ID_CHECK_DIM_INACTIVE_PANE,
    ID_CHECK_ALTERNATING_ROWS,
    ID_LABEL_NEW_TAB,
    ID_RADIO_NEW_TAB_CURRENT,
    ID_RADIO_NEW_TAB_HOME,
    ID_CHECK_NEW_TAB_FIND_EXISTING,
    ID_CHECK_NATURAL_SORT,
    ID_CHECK_FILTER_CLEAR_ON_GO_UP,
    ID_CHECK_BLANK_DBLCLICK_GO_UP,
    ID_CHECK_AUTO_FIT_COLUMNS,
];

/// 表示カテゴリのパネル。デュアルペイン/ツリービュー表示・非アクティブペインの減光（#1429）・
/// 交互行色（#1430）のチェックボックスと、新規タブの初期表示（#1261）のラジオボタン、
/// 既存タブへの合流（#1712）・
/// 自然順ソート（#1357）・即時フィルター中の「上へ」（#1442）・余白のダブルクリックで「上へ」
/// （#1506）・ツールバー / ステータスバーの表示（#1505）のチェックボックスを保持する。
pub struct DisplayPanel {
    container: HWND,
    dual_pane: HWND,
    tree_view: HWND,
    toolbar: HWND,
    status_bar: HWND,
    dim_inactive_pane: HWND,
    alternating_rows: HWND,
    new_tab_label: HWND,
    new_tab_current: HWND,
    new_tab_home: HWND,
    new_tab_find_existing: HWND,
    natural_sort: HWND,
    filter_clear_on_go_up: HWND,
    blank_dblclick_go_up: HWND,
    auto_fit_columns: HWND,
}

/// 表示パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let check_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX);

    let dual_pane = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-dual-pane"))
        .style(check_style)
        .rect(
            ROW_DUAL_PANE.0,
            ROW_DUAL_PANE.1,
            ROW_DUAL_PANE.2,
            ROW_DUAL_PANE.3,
        )
        .id(ID_CHECK_DUAL_PANE)
        .build()?;

    let tree_view = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-tree-view"))
        .style(check_style)
        .rect(
            ROW_TREE_VIEW.0,
            ROW_TREE_VIEW.1,
            ROW_TREE_VIEW.2,
            ROW_TREE_VIEW.3,
        )
        .id(ID_CHECK_TREE_VIEW)
        .build()?;

    // ツールバー / ステータスバーの表示（#1505）。表示メニューのトグルと同じ値を書く。
    // 「窓の部品を出す/しまう」なのでツリービューの直下へ置き、以降のコントロールを 64 下げた。
    // **生成順がそのまま Tab 順**（メインループに `IsDialogMessage` が無く、順序は z オーダー）
    // なので、生成順だけ差し込んで y を末尾に置くと Tab が画面を上下に飛ぶ。
    let toolbar = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-toolbar"))
        .style(check_style)
        .rect(ROW_TOOLBAR.0, ROW_TOOLBAR.1, ROW_TOOLBAR.2, ROW_TOOLBAR.3)
        .id(ID_CHECK_TOOLBAR)
        .build()?;

    let status_bar = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-status-bar"))
        .style(check_style)
        .rect(
            ROW_STATUS_BAR.0,
            ROW_STATUS_BAR.1,
            ROW_STATUS_BAR.2,
            ROW_STATUS_BAR.3,
        )
        .id(ID_CHECK_STATUS_BAR)
        .build()?;

    // 非アクティブペインの減光（#1429）。ペインの見え方の設定なので、デュアルペインの並びへ
    // 置く。細かい不透明度は `config.toml` の `[panes] inactive_opacity`（既定 80%）で、
    // ここは ON/OFF だけを見せる。
    let dim_inactive_pane = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-dim-inactive-pane"))
        .style(check_style)
        .rect(
            ROW_DIM_INACTIVE_PANE.0,
            ROW_DIM_INACTIVE_PANE.1,
            ROW_DIM_INACTIVE_PANE.2,
            ROW_DIM_INACTIVE_PANE.3,
        )
        .id(ID_CHECK_DIM_INACTIVE_PANE)
        .build()?;

    // 交互行色（#1430）。減光と同じく「一覧の見せ方」の設定なので隣へ置く。帯の色は
    // テーマの背景から導出し、`config.toml` の `[theme] alternating_row_light` / `_dark` で
    // 上書きできる。ここは ON/OFF だけを見せる（`[panes] inactive_opacity` と同じ扱い）。
    let alternating_rows = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-alternating-rows"))
        .style(check_style)
        .rect(
            ROW_ALTERNATING_ROWS.0,
            ROW_ALTERNATING_ROWS.1,
            ROW_ALTERNATING_ROWS.2,
            ROW_ALTERNATING_ROWS.3,
        )
        .id(ID_CHECK_ALTERNATING_ROWS)
        .build()?;

    // 新規タブの初期表示（#1261）。
    let new_tab_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-display-new-tab-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            ROW_NEW_TAB_LABEL.0,
            ROW_NEW_TAB_LABEL.1,
            ROW_NEW_TAB_LABEL.2,
            ROW_NEW_TAB_LABEL.3,
        )
        .id(ID_LABEL_NEW_TAB)
        .build()?;

    let new_tab_current = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-new-tab-current"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(
            ROW_NEW_TAB_CURRENT.0,
            ROW_NEW_TAB_CURRENT.1,
            ROW_NEW_TAB_CURRENT.2,
            ROW_NEW_TAB_CURRENT.3,
        )
        .id(ID_RADIO_NEW_TAB_CURRENT)
        .build()?;

    let new_tab_home = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-new-tab-home"))
        .group_member(GroupMember::Radio)
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(
            ROW_NEW_TAB_HOME.0,
            ROW_NEW_TAB_HOME.1,
            ROW_NEW_TAB_HOME.2,
            ROW_NEW_TAB_HOME.3,
        )
        .id(ID_RADIO_NEW_TAB_HOME)
        .build()?;

    // 既存タブへの合流（#1712）。「新しいタブで開く」の設定なので新規タブの並びへ置く。
    // ラジオの群はここで閉じる——`ControlBuilder` が既定で `WS_GROUP` を付けるので、
    // 閉じるために書くことは無い（#1697）。
    let new_tab_find_existing = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-new-tab-find-existing"))
        .style(check_style)
        .rect(
            ROW_NEW_TAB_FIND_EXISTING.0,
            ROW_NEW_TAB_FIND_EXISTING.1,
            ROW_NEW_TAB_FIND_EXISTING.2,
            ROW_NEW_TAB_FIND_EXISTING.3,
        )
        .id(ID_CHECK_NEW_TAB_FIND_EXISTING)
        .build()?;

    // 自然順ソート（#1357）。
    let natural_sort = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-natural-sort"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            ROW_NATURAL_SORT.0,
            ROW_NATURAL_SORT.1,
            ROW_NATURAL_SORT.2,
            ROW_NATURAL_SORT.3,
        )
        .id(ID_CHECK_NATURAL_SORT)
        .build()?;

    // 即時フィルター中の「上へ」（#1442）。一覧の絞り込みに関わる操作なので自然順ソートの並びへ
    // 置く。
    let filter_clear_on_go_up = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-filter-clear-on-go-up"))
        .style(check_style)
        .rect(
            ROW_FILTER_CLEAR_ON_GO_UP.0,
            ROW_FILTER_CLEAR_ON_GO_UP.1,
            ROW_FILTER_CLEAR_ON_GO_UP.2,
            ROW_FILTER_CLEAR_ON_GO_UP.3,
        )
        .id(ID_CHECK_FILTER_CLEAR_ON_GO_UP)
        .build()?;

    // 一覧の余白のダブルクリックで「上へ」（#1506）。同じ「上へ」の設定なので直上へ置く。
    let blank_dblclick_go_up = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-blank-dblclick-go-up"))
        .style(check_style)
        .rect(
            ROW_BLANK_DBLCLICK_GO_UP.0,
            ROW_BLANK_DBLCLICK_GO_UP.1,
            ROW_BLANK_DBLCLICK_GO_UP.2,
            ROW_BLANK_DBLCLICK_GO_UP.3,
        )
        .id(ID_CHECK_BLANK_DBLCLICK_GO_UP)
        .build()?;

    // 全列を常に内容へ合わせる（常時オートフィット, #1829）。列の見え方の設定なので一覧まわりの
    // 並びの末尾へ置く。
    let auto_fit_columns = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-display-auto-fit-columns"))
        .style(check_style)
        .rect(
            ROW_AUTO_FIT_COLUMNS.0,
            ROW_AUTO_FIT_COLUMNS.1,
            ROW_AUTO_FIT_COLUMNS.2,
            ROW_AUTO_FIT_COLUMNS.3,
        )
        .id(ID_CHECK_AUTO_FIT_COLUMNS)
        .build()?;

    unsafe {
        // #1829: 既定はオフ。`[columns]` セクションが無い旧 config も未チェックで開く。
        let auto_fit_check = if config.auto_fit_columns_enabled() {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            auto_fit_columns,
            BM_SETCHECK,
            Some(WPARAM(auto_fit_check)),
            Some(LPARAM(0)),
        );

        // #1442: 既定はオフ。`[filter]` セクションが無い旧 config も未チェックで開く。
        let filter_check = if config.filter_clear_on_go_up() {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            filter_clear_on_go_up,
            BM_SETCHECK,
            Some(WPARAM(filter_check)),
            Some(LPARAM(0)),
        );

        // #1506: 既定はオフ。`[navigation]` セクションが無い旧 config も未チェックで開く。
        let blank_dblclick_check = if config.blank_double_click_goes_up() {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            blank_dblclick_go_up,
            BM_SETCHECK,
            Some(WPARAM(blank_dblclick_check)),
            Some(LPARAM(0)),
        );

        let natural_check = if config.natural_sort_enabled() {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            natural_sort,
            BM_SETCHECK,
            Some(WPARAM(natural_check)),
            Some(LPARAM(0)),
        );

        let dual_check = if config.window.is_dual_pane {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            dual_pane,
            BM_SETCHECK,
            Some(WPARAM(dual_check)),
            Some(LPARAM(0)),
        );

        let tree_check = if config.window.show_tree_view {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            tree_view,
            BM_SETCHECK,
            Some(WPARAM(tree_check)),
            Some(LPARAM(0)),
        );

        // #1505: 既定は両方 ON。フィールドの無い旧 config も `WindowConfig::default` から
        // 埋まるのでチェック付きで開く。
        for (hwnd, on) in [
            (toolbar, config.window.show_toolbar),
            (status_bar, config.window.show_status_bar),
        ] {
            let check = if on { BST_CHECKED } else { BST_UNCHECKED };
            SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
        }

        // #1429: 既定はオフ。`[panes]` セクションが無い旧 config も未チェックで開く。
        let dim_check = if config
            .panes
            .as_ref()
            .and_then(|p| p.dim_inactive)
            .unwrap_or(false)
        {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            dim_inactive_pane,
            BM_SETCHECK,
            Some(WPARAM(dim_check)),
            Some(LPARAM(0)),
        );

        // #1430: 既定はオフ。`[theme]` セクションが無い旧 config も未チェックで開く。
        let alternating_check = if config.theme.as_ref().is_some_and(|t| t.alternating_rows) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            alternating_rows,
            BM_SETCHECK,
            Some(WPARAM(alternating_check)),
            Some(LPARAM(0)),
        );

        // 未設定・未知の値はどちらも既定（カレントパス）側を選ぶ (#1261)。
        let home = config.new_tab_opens_home();
        SendMessageW(
            new_tab_current,
            BM_SETCHECK,
            Some(WPARAM(if home { BST_UNCHECKED } else { BST_CHECKED })),
            Some(LPARAM(0)),
        );
        SendMessageW(
            new_tab_home,
            BM_SETCHECK,
            Some(WPARAM(if home { BST_CHECKED } else { BST_UNCHECKED })),
            Some(LPARAM(0)),
        );

        // #1712: 既定はオフ。未設定・未知の値はどちらも「常に新規タブ」で開く。
        let find_existing_check = if config.new_tab_finds_existing() {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            new_tab_find_existing,
            BM_SETCHECK,
            Some(WPARAM(find_existing_check)),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &DISPLAY_IDS, h_font);

    Ok(Box::new(DisplayPanel {
        container: parent,
        dual_pane,
        tree_view,
        toolbar,
        status_bar,
        dim_inactive_pane,
        alternating_rows,
        new_tab_label,
        new_tab_current,
        new_tab_home,
        new_tab_find_existing,
        natural_sort,
        filter_clear_on_go_up,
        blank_dblclick_go_up,
        auto_fit_columns,
    }))
}

impl DisplayPanel {
    /// `ROWS` と 1:1 で対応する、生成順のコントロール。
    ///
    /// 長さを `ROWS` と同じ 14 に固定してあるので、行を足して片方だけ直すとコンパイルが
    /// 通らない（`zip` で組むと末尾が黙って落ちる）。
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.dual_pane,
            self.tree_view,
            self.toolbar,
            self.status_bar,
            self.dim_inactive_pane,
            self.alternating_rows,
            self.new_tab_label,
            self.new_tab_current,
            self.new_tab_home,
            self.new_tab_find_existing,
            self.natural_sort,
            self.filter_clear_on_go_up,
            self.blank_dblclick_go_up,
            self.auto_fit_columns,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for DisplayPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        config.window.is_dual_pane = Self::is_checked(self.dual_pane);
        config.window.show_tree_view = Self::is_checked(self.tree_view);
        config.window.show_toolbar = Self::is_checked(self.toolbar);
        config.window.show_status_bar = Self::is_checked(self.status_bar);
        write_dim_inactive(config, Self::is_checked(self.dim_inactive_pane));
        write_alternating_rows(config, Self::is_checked(self.alternating_rows));
        // 既定側も明示的に書き出す。書かないと、ホームから戻したときに旧値が残る (#1261)。
        config.window.new_tab_location = Some(
            if Self::is_checked(self.new_tab_home) {
                NEW_TAB_LOCATION_HOME
            } else {
                NEW_TAB_LOCATION_CURRENT
            }
            .to_string(),
        );
        // 既定側も明示的に書き出す（#1712）。書かないと、合流を切ったつもりが `None` へ
        // 戻らず旧値のまま残る（#1261 と同じ理由）。
        config.window.new_tab_find_existing = Some(
            if Self::is_checked(self.new_tab_find_existing) {
                NEW_TAB_FIND_EXISTING_PANE
            } else {
                NEW_TAB_FIND_EXISTING_NEVER
            }
            .to_string(),
        );
        // 既定（ON）側も明示的に書き出す。`natural_sort_enabled()` は未設定を ON と読むので、
        // 書かないと OFF にしたつもりが次回起動で ON へ戻る (#1357)。
        config.sort.get_or_insert_with(Default::default).natural =
            Some(Self::is_checked(self.natural_sort));
        write_filter_clear_on_go_up(config, Self::is_checked(self.filter_clear_on_go_up));
        write_blank_dblclick_go_up(config, Self::is_checked(self.blank_dblclick_go_up));
        write_auto_fit_columns(config, Self::is_checked(self.auto_fit_columns));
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
        DialogHelper::apply_font_to_controls(self.container, &DISPLAY_IDS, font);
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

/// 即時フィルター中の「上へ」でまずフィルターを解除するか（#1442）のチェック状態を config へ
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

/// 常時オートフィット（#1829）のチェック状態を config へ書き出す。
///
/// 減光（#1429）・即時フィルター（#1442）と同じく**既定側（オフ）も明示的に書く**。書かないと、
/// 一度オンにしてから戻したときに `auto_fit = true` が残り、設定で切ったのに列が合わされ続ける。
///
/// `write_to_config` から切り出してあるのは、コントロールを作らずにこの規則を固定するため。
fn write_auto_fit_columns(config: &mut Config, checked: bool) {
    config.columns.get_or_insert_with(Default::default).auto_fit = Some(checked);
}

/// 交互行色（#1430）のチェック状態を config へ書き出す。
///
/// [`ThemeConfig::alternating_rows`] は `Option<bool>` ではなく素の `bool` なので、`false` は
/// **必ず書き出される**——「オフへ戻したらキーごと消えて旧 `true` が生き残る」（#1429 が
/// `Some(false)` を明示的に書いて避けている穴）が型の側で起こり得ない。
///
/// 既に `[theme]` を持つ config では**そのセクションの他のキーを巻き添えにしない**。`[theme]` は
/// テーマパネル（モード・描画効果）・フォントパネル（`font_family` / `font_size`）・この表示
/// パネル（交互行色）の**3 つ**が書く唯一のセクションで、3 つとも clone-modify-write する。
///
/// [`ThemeConfig::alternating_rows`]: crate::domain::config::ThemeConfig::alternating_rows
fn write_alternating_rows(config: &mut Config, checked: bool) {
    config
        .theme
        .get_or_insert_with(Default::default)
        .alternating_rows = checked;
}

/// 一覧の余白のダブルクリックで親フォルダーへ移動するか（#1506）のチェック状態を config へ
/// 書き出す。
///
/// 減光（#1429）・即時フィルター（#1442）と同じく**既定側（オフ）も明示的に書く**。書かないと、
/// 一度オンにしてから戻したときに `blank_double_click_go_up = true` が残り、設定で切ったのに
/// 余白のダブルクリックで場所が変わり続ける。
///
/// `write_to_config` から切り出してあるのは、コントロールを作らずにこの規則を固定するため。
fn write_blank_dblclick_go_up(config: &mut Config, checked: bool) {
    config
        .navigation
        .get_or_insert_with(Default::default)
        .blank_double_click_go_up = Some(checked);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{
        ColumnsConfig, FilterConfig, NavigationConfig, PaneConfig, ThemeConfig,
    };
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// 行が重ならず、生成順どおりに上から下へ積まれ、パネルの中に収まること（#1505）。
    ///
    /// 生成順はそのまま Tab 順（メインループに `IsDialogMessage` が無く、順序は z オーダー）
    /// なので、**y が単調増加でないと Tab が画面を上下に飛ぶ**。行を差し込んだのに以降を
    /// 下げ忘れる／下げ幅を間違える、をここで落とす。件数を `DISPLAY_IDS` と突き合わせるので、
    /// コントロールを足して `ROWS` へ載せ忘れても落ちる。
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        assert_eq!(
            ROWS.len(),
            DISPLAY_IDS.len(),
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

    /// #1681: パネル内のコントロールが Tab 巡回に入り、ラジオは矢印キーで群内に閉じる。
    ///
    /// 測るのは `IsDialogMessageW` が Tab / 矢印キーの行き先を決めるのに使うのと同じ 2 関数。
    /// パネルは入れ物（`WS_EX_CONTROLPARENT`）の中にあるので、**群の判定が入れ物越しでも
    /// 効くこと**まで一緒に確かめている。
    #[test]
    fn the_new_tab_radios_form_a_group_reachable_by_tab() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("表示パネルを作れない");

        let current = host.control(ID_RADIO_NEW_TAB_CURRENT);
        let home = host.control(ID_RADIO_NEW_TAB_HOME);
        let natural = host.control(ID_CHECK_NATURAL_SORT);
        let find_existing = host.control(ID_CHECK_NEW_TAB_FIND_EXISTING);

        assert_eq!(
            host.next_tab_item(host.start()),
            host.control(ID_CHECK_DUAL_PANE),
            "パネル先頭のチェックボックスへ Tab が届かない"
        );
        assert_eq!(
            host.next_tab_item(current),
            find_existing,
            "Tab はラジオ群をまたいで次のコントロールへ進む（群の 2 番目は飛ばす）"
        );

        assert_eq!(
            host.next_group_item(current),
            home,
            "矢印キーで群内の次のラジオへ移らない"
        );
        assert_eq!(
            host.next_group_item(home),
            current,
            "群の末尾から先頭へ折り返さない（下のチェックボックスまで伸びている）"
        );

        // ラジオ以外は 1 コントロール 1 群。**STATIC も群の一員になる**（`GetNextDlgGroupItem`
        // は `WS_TABSTOP` を見ない）ので、閉じていないと矢印キーがラベルへ着地する（#1697）。
        let dim = host.control(ID_CHECK_DIM_INACTIVE_PANE);
        assert_eq!(
            host.next_group_item(dim),
            dim,
            "チェックボックスの群が隣まで伸びている"
        );
        let alternating = host.control(ID_CHECK_ALTERNATING_ROWS);
        assert_eq!(
            host.next_group_item(alternating),
            alternating,
            "交互行色（#1430）のチェックボックスの群が新規タブのラベルまで伸びている"
        );
        assert_eq!(
            host.next_group_item(natural),
            natural,
            "チェックボックスの群が隣まで伸びている"
        );
        assert_eq!(
            host.next_group_item(find_existing),
            find_existing,
            "合流のチェックボックス（#1712）がラジオの群を閉じていない"
        );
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
    /// `[theme]` はテーマパネル（モード・フォント・描画効果）と表示パネル（交互行色）の
    /// **2 つのパネルが書く**唯一のセクション。片方がセクションごと差し替えると、もう片方の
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

    /// #1442: オフへ戻した設定は `Some(false)` として書き出す。キーごと消すと旧 `true` が
    /// 生き残り、設定で切ったのに「上へ」が 2 段階のままになる（#1429 と同じ形）。
    #[test]
    fn turning_the_filter_clear_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            filter: Some(FilterConfig {
                clear_on_go_up: Some(true),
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

    /// #1506: オフへ戻した設定は `Some(false)` として書き出す。キーごと消すと旧 `true` が
    /// 生き残り、設定で切ったのに余白のダブルクリックで場所が変わり続ける（#1429/#1442 と同じ形）。
    #[test]
    fn turning_the_blank_dblclick_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            navigation: Some(NavigationConfig {
                blank_double_click_go_up: Some(true),
            }),
            ..Default::default()
        };

        write_blank_dblclick_go_up(&mut config, false);

        assert_eq!(
            config
                .navigation
                .as_ref()
                .expect("[navigation] は残る")
                .blank_double_click_go_up,
            Some(false)
        );
        assert!(!config.blank_double_click_goes_up());
    }

    /// #1506: `[navigation]` セクションが無い旧 config でも、オンにすればセクションごと作られる。
    #[test]
    fn turning_the_blank_dblclick_on_creates_the_section() {
        let mut config = Config::default();

        write_blank_dblclick_go_up(&mut config, true);

        assert!(config.blank_double_click_goes_up());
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
}
