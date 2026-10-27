//! 「一般 > レイアウト」パネル（#2589）。窓に出す部品（ペイン・ツリー・ツールバー・ステータスバー・
//! フォルダーバー）の表示を切り替える。
//!
//! #2589 まで「表示」パネル（`panel_display.rs`）にあった 4 つ（2 画面・ツリー・ツールバー・
//! ステータスバー）に、登録フォルダーのパネルにあったフォルダーバー（#1431）を足した。
//! すべて `[window]` セクションのキーで、config のキーは変えていない。表示メニューの切替と
//! 同じ値を書く。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// 400 番台は「表示」パネルから id の値ごと引き継いだ（空き番は詰め直さない）。フォルダーバーは
// 「登録フォルダー」パネルの 708 を使い回さず、このパネルの 3600 番台から取った。
pub const ID_CHECK_DUAL_PANE: i32 = 400;
pub const ID_CHECK_TREE_VIEW: i32 = 401;
pub const ID_CHECK_TOOLBAR: i32 = 410;
pub const ID_CHECK_STATUS_BAR: i32 = 411;
pub const ID_CHECK_FOLDER_BAR: i32 = 3600;

// 行の矩形（96dpi 換算・`(x, y, width, height)`）。**`create` と `reposition` はこの表だけを
// 見る**（座標を両方へ書くと、行を足した人が片方だけ直して DPI 変更でパネルが崩れる。#1505）。
const ROW_DUAL_PANE: (i32, i32, i32, i32) = (16, 16, 300, 24);
const ROW_TREE_VIEW: (i32, i32, i32, i32) = (16, 48, 300, 24);
const ROW_TOOLBAR: (i32, i32, i32, i32) = (16, 80, 300, 24);
const ROW_STATUS_BAR: (i32, i32, i32, i32) = (16, 112, 300, 24);
const ROW_FOLDER_BAR: (i32, i32, i32, i32) = (16, 144, 300, 24);

/// 生成順に並べた行の矩形。`reposition` が [`LayoutPanel::controls_in_row_order`] と
/// **同じ長さの配列**として対にするので、片方だけ増やすとコンパイルが通らない。
///
/// 件数は `LAYOUT_IDS` とも突き合わせる（`the_rows_stack_without_overlapping_inside_the_panel`）。
const ROWS: [(i32, i32, i32, i32); 5] = [
    ROW_DUAL_PANE,
    ROW_TREE_VIEW,
    ROW_TOOLBAR,
    ROW_STATUS_BAR,
    ROW_FOLDER_BAR,
];

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// フォント適用の対象。ラベルも含める（含めないとダイアログのフォントが当たらず、
/// システム既定の見た目のまま残る）。
const LAYOUT_IDS: [i32; ROWS.len()] = [
    ID_CHECK_DUAL_PANE,
    ID_CHECK_TREE_VIEW,
    ID_CHECK_TOOLBAR,
    ID_CHECK_STATUS_BAR,
    ID_CHECK_FOLDER_BAR,
];

/// レイアウトカテゴリのパネル。2 画面 / ツリー / ツールバー / ステータスバー / フォルダーバーの
/// 表示のチェックボックスを保持する。
pub struct LayoutPanel {
    container: HWND,
    dual_pane: HWND,
    tree_view: HWND,
    toolbar: HWND,
    status_bar: HWND,
    folder_bar: HWND,
}

/// レイアウトパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let check_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX);

    // 生成順がそのまま Tab 順（メインループに `IsDialogMessage` が無く、順序は z オーダー）。
    // 既定は `WindowConfig::default` から埋まるので、フィールドの無い旧 config もそれに従う。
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

    let dual_pane = make(
        crate::fl!("settings-display-dual-pane"),
        ROW_DUAL_PANE,
        ID_CHECK_DUAL_PANE,
        config.window.is_dual_pane,
    )?;
    let tree_view = make(
        crate::fl!("settings-display-tree-view"),
        ROW_TREE_VIEW,
        ID_CHECK_TREE_VIEW,
        config.window.show_tree_view,
    )?;
    // ツールバー / ステータスバーの表示（#1505）。表示メニューのトグルと同じ値を書く。
    let toolbar = make(
        crate::fl!("settings-display-toolbar"),
        ROW_TOOLBAR,
        ID_CHECK_TOOLBAR,
        config.window.show_toolbar,
    )?;
    let status_bar = make(
        crate::fl!("settings-display-status-bar"),
        ROW_STATUS_BAR,
        ID_CHECK_STATUS_BAR,
        config.window.show_status_bar,
    )?;
    // フォルダーバー（#1431）。#2589 まで「登録フォルダー」パネルにあった。
    let folder_bar = make(
        crate::fl!("settings-bookmark-show-folder-bar"),
        ROW_FOLDER_BAR,
        ID_CHECK_FOLDER_BAR,
        config.window.show_folder_bar,
    )?;

    DialogHelper::apply_font_to_controls(parent, &LAYOUT_IDS, h_font);

    Ok(Box::new(LayoutPanel {
        container: parent,
        dual_pane,
        tree_view,
        toolbar,
        status_bar,
        folder_bar,
    }))
}

impl LayoutPanel {
    /// `ROWS` と 1:1 で対応する、生成順のコントロール。
    ///
    /// 長さを `ROWS` と同じに固定してあるので、行を足して片方だけ直すとコンパイルが
    /// 通らない（`zip` で組むと末尾が黙って落ちる）。
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.dual_pane,
            self.tree_view,
            self.toolbar,
            self.status_bar,
            self.folder_bar,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for LayoutPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        config.window.is_dual_pane = Self::is_checked(self.dual_pane);
        config.window.show_tree_view = Self::is_checked(self.tree_view);
        config.window.show_toolbar = Self::is_checked(self.toolbar);
        config.window.show_status_bar = Self::is_checked(self.status_bar);
        // 初期値はディスク上の config。表示メニューの切替（`IDM_VIEW_FOLDER_BAR`）がその場で
        // config を保存するので、ここで無条件に書いても窓の今の表示状態を古い値へ戻さない。
        config.window.show_folder_bar = Self::is_checked(self.folder_bar);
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
        DialogHelper::apply_font_to_controls(self.container, &LAYOUT_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// 行が重ならず、生成順どおりに上から下へ積まれ、パネルの中に収まること（#1505）。
    ///
    /// 生成順はそのまま Tab 順（メインループに `IsDialogMessage` が無く、順序は z オーダー）
    /// なので、**y が単調増加でないと Tab が画面を上下に飛ぶ**。件数を `LAYOUT_IDS` と
    /// 突き合わせるので、コントロールを足して `ROWS` へ載せ忘れても落ちる。
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        assert_eq!(
            ROWS.len(),
            LAYOUT_IDS.len(),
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
            .expect("レイアウトパネルを作れない");

        let dual = host.control(ID_CHECK_DUAL_PANE);
        assert_eq!(
            host.next_tab_item(host.start()),
            dual,
            "パネル先頭のチェックボックスへ Tab が届かない"
        );
        assert_eq!(
            host.next_tab_item(dual),
            host.control(ID_CHECK_TREE_VIEW),
            "Tab が次のチェックボックスへ進まない"
        );

        // 1 コントロール 1 群。**STATIC も群の一員になる**（`GetNextDlgGroupItem` は
        // `WS_TABSTOP` を見ない）ので、閉じていないと矢印キーが隣へ着地する（#1697）。
        for id in LAYOUT_IDS {
            let hwnd = host.control(id);
            assert_eq!(
                host.next_group_item(hwnd),
                hwnd,
                "id={id} のチェックボックスの群が隣まで伸びている"
            );
        }
    }

    /// 初期状態は config を映し、書き戻しで 5 つとも `[window]` へ届く（フォルダーバーは
    /// 登録フォルダーのパネルから移したので、ここで落ちると保存されなくなる）。
    #[test]
    fn the_panel_round_trips_all_five_window_flags() {
        let host = PanelHost::visible();
        let mut config = Config::default();
        config.window.is_dual_pane = false;
        config.window.show_tree_view = true;
        config.window.show_toolbar = false;
        config.window.show_status_bar = true;
        config.window.show_folder_bar = true;
        let panel = create(host.container(), HFONT::default(), 96, &config)
            .expect("レイアウトパネルを作れない");

        let state = LAYOUT_IDS.map(|id| LayoutPanel::is_checked(host.control(id)));
        assert_eq!(state, [false, true, false, true, true]);

        let mut written = Config::default();
        written.window.is_dual_pane = true;
        written.window.show_tree_view = false;
        written.window.show_toolbar = true;
        written.window.show_status_bar = false;
        written.window.show_folder_bar = false;
        panel.write_to_config(&mut written);
        assert!(!written.window.is_dual_pane);
        assert!(written.window.show_tree_view);
        assert!(!written.window.show_toolbar);
        assert!(written.window.show_status_bar);
        assert!(written.window.show_folder_bar);
    }
}
