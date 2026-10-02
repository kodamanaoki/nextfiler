//! 「一般 > タブ」パネル（#1992）。タブを**開くとき**と**閉じたあと**の既定をまとめる。
//!
//! 持つのは 4 つ:
//!
//! - 新規タブで開く場所（#1261。`window.new_tab_location`）
//! - 同じフォルダーのタブがあれば切り替える（#1712。`window.new_tab_find_existing`）
//! - 新規タブの挿入位置（#1994。`window.new_tab_position`）
//! - タブを閉じたあとにアクティブにするタブ（#1992。`window.close_tab_focus`）
//!
//! 前の 2 つは #1992 まで「表示」パネルにあった。移したのは、あちらが**一覧とペインの
//! 見え方**で埋まっていて 96dpi 換算の残り高さが 2px しか無く、タブの設定を足す場所が
//! 無かったため（`panel_display.rs` の行表のコメント）。config のキーは変えていないので、
//! 既存の `config.toml` はそのまま読める。
//!
//! 値の意味と既定の倒し方は
//! [`AppConfig::new_tab_opens_home`](crate::domain::config::AppConfig::new_tab_opens_home) /
//! [`AppConfig::new_tab_finds_existing`](crate::domain::config::AppConfig::new_tab_finds_existing) /
//! [`AppConfig::new_tab_position`](crate::domain::config::AppConfig::new_tab_position) /
//! [`AppConfig::close_tab_focus`](crate::domain::config::AppConfig::close_tab_focus) が
//! 単独で持ち、ここは綴りを書き出すだけの窓口である。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, CLOSE_TAB_FOCUS_FIRST, CLOSE_TAB_FOCUS_LAST, CLOSE_TAB_FOCUS_LEFT,
    CLOSE_TAB_FOCUS_RECENT, CLOSE_TAB_FOCUS_RIGHT, CloseTabFocus, NEW_TAB_FIND_EXISTING_NEVER,
    NEW_TAB_FIND_EXISTING_PANE, NEW_TAB_LOCATION_CURRENT, NEW_TAB_LOCATION_HOME,
    NEW_TAB_POSITION_ADJACENT, NEW_TAB_POSITION_END, NewTabPosition,
};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（2300 番台まで使用中）。
pub const ID_LABEL_NEW_TAB: i32 = 2400;
pub const ID_RADIO_NEW_TAB_CURRENT: i32 = 2401;
pub const ID_RADIO_NEW_TAB_HOME: i32 = 2402;
pub const ID_CHECK_NEW_TAB_FIND_EXISTING: i32 = 2403;
pub const ID_LABEL_CLOSE_FOCUS: i32 = 2404;
pub const ID_RADIO_CLOSE_FOCUS_RIGHT: i32 = 2405;
pub const ID_RADIO_CLOSE_FOCUS_LEFT: i32 = 2406;
pub const ID_RADIO_CLOSE_FOCUS_FIRST: i32 = 2407;
pub const ID_RADIO_CLOSE_FOCUS_LAST: i32 = 2408;
pub const ID_RADIO_CLOSE_FOCUS_RECENT: i32 = 2409;
pub const ID_LABEL_NEW_TAB_POSITION: i32 = 2410;
pub const ID_RADIO_NEW_TAB_POSITION_END: i32 = 2411;
pub const ID_RADIO_NEW_TAB_POSITION_ADJACENT: i32 = 2412;
pub const ID_CHECK_REMEMBER_DRIVE_DIRS: i32 = 2413;

// 行の矩形（96dpi 換算・`(x, y, width, height)`）。**`create` と `reposition` はこの表だけを
// 見る**（`panel_display.rs` / `panel_startup.rs` と同じ流儀。座標を両方へ書くと、行を足した
// 人が片方だけ直して DPI 変更でパネルが崩れる）。
const ROW_NEW_TAB_LABEL: (i32, i32, i32, i32) = (16, 16, 440, 20);
const ROW_NEW_TAB_CURRENT: (i32, i32, i32, i32) = (16, 40, 440, 24);
const ROW_NEW_TAB_HOME: (i32, i32, i32, i32) = (16, 68, 440, 24);
const ROW_NEW_TAB_FIND_EXISTING: (i32, i32, i32, i32) = (16, 100, 440, 24);
// 挿入位置の群（#1994）。新規タブの群と「タブを閉じたあと」の群のあいだへ挟む。
const ROW_NEW_TAB_POSITION_LABEL: (i32, i32, i32, i32) = (16, 140, 440, 20);
const ROW_NEW_TAB_POSITION_END: (i32, i32, i32, i32) = (16, 164, 440, 24);
const ROW_NEW_TAB_POSITION_ADJACENT: (i32, i32, i32, i32) = (16, 192, 440, 24);
// 群の区切りは「タブを閉じたあと」のラベル行が担う（`panel_display.rs` と同じ 8px 空け）。
const ROW_CLOSE_FOCUS_LABEL: (i32, i32, i32, i32) = (16, 232, 440, 20);
const ROW_CLOSE_FOCUS_RIGHT: (i32, i32, i32, i32) = (16, 256, 440, 24);
const ROW_CLOSE_FOCUS_LEFT: (i32, i32, i32, i32) = (16, 284, 440, 24);
const ROW_CLOSE_FOCUS_FIRST: (i32, i32, i32, i32) = (16, 312, 440, 24);
const ROW_CLOSE_FOCUS_LAST: (i32, i32, i32, i32) = (16, 340, 440, 24);
const ROW_CLOSE_FOCUS_RECENT: (i32, i32, i32, i32) = (16, 368, 440, 24);
// ドライブ記憶（#1350）。見出しなしの単独チェックボックス。他の群と同じ 16px 空けで
// 「タブを閉じたあと」の群の直後へ置く（368 + 24 + 16 = 408）。下端 432 は
// `BUTTON_AREA_TOP`（446）に収まる。
const ROW_REMEMBER_DRIVE_DIRS: (i32, i32, i32, i32) = (16, 408, 440, 24);

/// 生成順に並べた行の矩形。`reposition` が [`TabPanel::controls_in_row_order`] と
/// **同じ長さの配列**として対にするので、片方だけ増やすとコンパイルが通らない。
const ROWS: [(i32, i32, i32, i32); 14] = [
    ROW_NEW_TAB_LABEL,
    ROW_NEW_TAB_CURRENT,
    ROW_NEW_TAB_HOME,
    ROW_NEW_TAB_FIND_EXISTING,
    ROW_NEW_TAB_POSITION_LABEL,
    ROW_NEW_TAB_POSITION_END,
    ROW_NEW_TAB_POSITION_ADJACENT,
    ROW_CLOSE_FOCUS_LABEL,
    ROW_CLOSE_FOCUS_RIGHT,
    ROW_CLOSE_FOCUS_LEFT,
    ROW_CLOSE_FOCUS_FIRST,
    ROW_CLOSE_FOCUS_LAST,
    ROW_CLOSE_FOCUS_RECENT,
    ROW_REMEMBER_DRIVE_DIRS,
];

/// フォント適用の対象。ラベルも含める（含めないとダイアログのフォントが当たらず、
/// システム既定の見た目のまま残る）。件数は `ROWS` と突き合わせる。
const TAB_IDS: [i32; ROWS.len()] = [
    ID_LABEL_NEW_TAB,
    ID_RADIO_NEW_TAB_CURRENT,
    ID_RADIO_NEW_TAB_HOME,
    ID_CHECK_NEW_TAB_FIND_EXISTING,
    ID_LABEL_NEW_TAB_POSITION,
    ID_RADIO_NEW_TAB_POSITION_END,
    ID_RADIO_NEW_TAB_POSITION_ADJACENT,
    ID_LABEL_CLOSE_FOCUS,
    ID_RADIO_CLOSE_FOCUS_RIGHT,
    ID_RADIO_CLOSE_FOCUS_LEFT,
    ID_RADIO_CLOSE_FOCUS_FIRST,
    ID_RADIO_CLOSE_FOCUS_LAST,
    ID_RADIO_CLOSE_FOCUS_RECENT,
    ID_CHECK_REMEMBER_DRIVE_DIRS,
];

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// タブカテゴリのパネル。ドライブごとの最終訪問ディレクトリの記憶（#1350）も、タブ切替と
/// 縁が近いのでここに置く（「表示」パネルは #1829 の時点で空きが 2px しか無く、
/// 足す場所が無かった——`panel_display.rs` の行表のコメント）。
pub struct TabPanel {
    container: HWND,
    new_tab_label: HWND,
    new_tab_current: HWND,
    new_tab_home: HWND,
    new_tab_find_existing: HWND,
    new_tab_position_label: HWND,
    new_tab_position_end: HWND,
    new_tab_position_adjacent: HWND,
    close_focus_label: HWND,
    close_focus_right: HWND,
    close_focus_left: HWND,
    close_focus_first: HWND,
    close_focus_last: HWND,
    close_focus_recent: HWND,
    remember_drive_dirs: HWND,
}

/// タブパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let radio_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON);

    // 新規タブの初期表示（#1261）。
    let new_tab_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-tab-new-tab-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            ROW_NEW_TAB_LABEL.0,
            ROW_NEW_TAB_LABEL.1,
            ROW_NEW_TAB_LABEL.2,
            ROW_NEW_TAB_LABEL.3,
        )
        .id(ID_LABEL_NEW_TAB)
        .build()?;

    // ラジオは**z オーダー上で連続**していなければならない（`GetNextDlgGroupItem` は
    // z オーダーを歩く）。別の群のコントロールを途中へ挟むと群がそこで切れる。
    let new_tab_current = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-new-tab-current"))
        .style(radio_style)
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
        .text(&crate::fl!("settings-tab-new-tab-home"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_NEW_TAB_HOME.0,
            ROW_NEW_TAB_HOME.1,
            ROW_NEW_TAB_HOME.2,
            ROW_NEW_TAB_HOME.3,
        )
        .id(ID_RADIO_NEW_TAB_HOME)
        .build()?;

    // 既存タブへの合流（#1712）。ラジオの群はここで閉じる——`ControlBuilder` が既定で
    // `WS_GROUP` を付けるので、閉じるために書くことは無い（#1697）。
    let new_tab_find_existing = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-new-tab-find-existing"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            ROW_NEW_TAB_FIND_EXISTING.0,
            ROW_NEW_TAB_FIND_EXISTING.1,
            ROW_NEW_TAB_FIND_EXISTING.2,
            ROW_NEW_TAB_FIND_EXISTING.3,
        )
        .id(ID_CHECK_NEW_TAB_FIND_EXISTING)
        .build()?;

    // 新規タブの挿入位置（#1994）。ラジオの群はここで閉じ、新しい群をここから始める
    // （`ControlBuilder` の既定 `WS_GROUP` に任せる。#1697）。
    let new_tab_position_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-tab-new-tab-position-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            ROW_NEW_TAB_POSITION_LABEL.0,
            ROW_NEW_TAB_POSITION_LABEL.1,
            ROW_NEW_TAB_POSITION_LABEL.2,
            ROW_NEW_TAB_POSITION_LABEL.3,
        )
        .id(ID_LABEL_NEW_TAB_POSITION)
        .build()?;

    let new_tab_position_end = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-new-tab-position-end"))
        .style(radio_style)
        .rect(
            ROW_NEW_TAB_POSITION_END.0,
            ROW_NEW_TAB_POSITION_END.1,
            ROW_NEW_TAB_POSITION_END.2,
            ROW_NEW_TAB_POSITION_END.3,
        )
        .id(ID_RADIO_NEW_TAB_POSITION_END)
        .build()?;

    let new_tab_position_adjacent = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-new-tab-position-adjacent"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_NEW_TAB_POSITION_ADJACENT.0,
            ROW_NEW_TAB_POSITION_ADJACENT.1,
            ROW_NEW_TAB_POSITION_ADJACENT.2,
            ROW_NEW_TAB_POSITION_ADJACENT.3,
        )
        .id(ID_RADIO_NEW_TAB_POSITION_ADJACENT)
        .build()?;

    // タブを閉じたあとの落とし先（#1992）。
    let close_focus_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-tab-close-focus-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            ROW_CLOSE_FOCUS_LABEL.0,
            ROW_CLOSE_FOCUS_LABEL.1,
            ROW_CLOSE_FOCUS_LABEL.2,
            ROW_CLOSE_FOCUS_LABEL.3,
        )
        .id(ID_LABEL_CLOSE_FOCUS)
        .build()?;

    let close_focus_right = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-close-focus-right"))
        .style(radio_style)
        .rect(
            ROW_CLOSE_FOCUS_RIGHT.0,
            ROW_CLOSE_FOCUS_RIGHT.1,
            ROW_CLOSE_FOCUS_RIGHT.2,
            ROW_CLOSE_FOCUS_RIGHT.3,
        )
        .id(ID_RADIO_CLOSE_FOCUS_RIGHT)
        .build()?;

    let close_focus_left = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-close-focus-left"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_CLOSE_FOCUS_LEFT.0,
            ROW_CLOSE_FOCUS_LEFT.1,
            ROW_CLOSE_FOCUS_LEFT.2,
            ROW_CLOSE_FOCUS_LEFT.3,
        )
        .id(ID_RADIO_CLOSE_FOCUS_LEFT)
        .build()?;

    let close_focus_first = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-close-focus-first"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_CLOSE_FOCUS_FIRST.0,
            ROW_CLOSE_FOCUS_FIRST.1,
            ROW_CLOSE_FOCUS_FIRST.2,
            ROW_CLOSE_FOCUS_FIRST.3,
        )
        .id(ID_RADIO_CLOSE_FOCUS_FIRST)
        .build()?;

    let close_focus_last = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-close-focus-last"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_CLOSE_FOCUS_LAST.0,
            ROW_CLOSE_FOCUS_LAST.1,
            ROW_CLOSE_FOCUS_LAST.2,
            ROW_CLOSE_FOCUS_LAST.3,
        )
        .id(ID_RADIO_CLOSE_FOCUS_LAST)
        .build()?;

    let close_focus_recent = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-close-focus-recent"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(
            ROW_CLOSE_FOCUS_RECENT.0,
            ROW_CLOSE_FOCUS_RECENT.1,
            ROW_CLOSE_FOCUS_RECENT.2,
            ROW_CLOSE_FOCUS_RECENT.3,
        )
        .id(ID_RADIO_CLOSE_FOCUS_RECENT)
        .build()?;

    // ドライブごとの最終訪問ディレクトリの記憶（#1350）。見出しなしの単独チェックボックス
    // なので、ラジオの群はここへ入らず「タブを閉じたあと」の群のまま閉じている
    // （`ControlBuilder` の既定 `WS_GROUP` に任せる。#1697）。
    let remember_drive_dirs = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-tab-remember-drive-dirs"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            ROW_REMEMBER_DRIVE_DIRS.0,
            ROW_REMEMBER_DRIVE_DIRS.1,
            ROW_REMEMBER_DRIVE_DIRS.2,
            ROW_REMEMBER_DRIVE_DIRS.3,
        )
        .id(ID_CHECK_REMEMBER_DRIVE_DIRS)
        .build()?;

    unsafe {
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

        // #1994: 初期選択は `new_tab_position()` から引く。未設定・未知の値はすべて末尾
        // （従来の挙動）で、その倒し方はアクセサ 1 か所が持つ。
        let (position_end_check, position_adjacent_check) = match config.new_tab_position() {
            NewTabPosition::End => (BST_CHECKED, BST_UNCHECKED),
            NewTabPosition::Adjacent => (BST_UNCHECKED, BST_CHECKED),
        };
        SendMessageW(
            new_tab_position_end,
            BM_SETCHECK,
            Some(WPARAM(position_end_check)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            new_tab_position_adjacent,
            BM_SETCHECK,
            Some(WPARAM(position_adjacent_check)),
            Some(LPARAM(0)),
        );

        // #1992: 初期選択は `close_tab_focus()` から引く。未設定・未知の値はすべて
        // 「右のタブ」（従来の挙動）で、その倒し方はアクセサ 1 か所が持つ。
        let selected = config.close_tab_focus();
        for (hwnd, focus) in close_focus_controls(
            close_focus_right,
            close_focus_left,
            close_focus_first,
            close_focus_last,
            close_focus_recent,
        ) {
            let check = if focus == selected {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            };
            SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
        }

        // #1350: 既定はオン。`[navigation]` セクションが無い旧 config もチェック付きで開く。
        let remember_drive_dirs_check = if config.remember_drive_dirs() {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            remember_drive_dirs,
            BM_SETCHECK,
            Some(WPARAM(remember_drive_dirs_check)),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &TAB_IDS, h_font);

    Ok(Box::new(TabPanel {
        container: parent,
        new_tab_label,
        new_tab_current,
        new_tab_home,
        new_tab_find_existing,
        new_tab_position_label,
        new_tab_position_end,
        new_tab_position_adjacent,
        close_focus_label,
        close_focus_right,
        close_focus_left,
        close_focus_first,
        close_focus_last,
        close_focus_recent,
        remember_drive_dirs,
    }))
}

/// ラジオと [`CloseTabFocus`] の対応（#1992）。**初期選択と書き戻しの両方がこの表を見る**
/// ので、片方だけに綴りを書く形にならない。
fn close_focus_controls(
    right: HWND,
    left: HWND,
    first: HWND,
    last: HWND,
    recent: HWND,
) -> [(HWND, CloseTabFocus); 5] {
    [
        (right, CloseTabFocus::Right),
        (left, CloseTabFocus::Left),
        (first, CloseTabFocus::First),
        (last, CloseTabFocus::Last),
        (recent, CloseTabFocus::Recent),
    ]
}

/// [`CloseTabFocus`] を config に書く綴りへ落とす。解釈側（`AppConfig::close_tab_focus`）と
/// 対になる唯一の変換で、ここを通らずに綴りを書く場所を作らない。
pub(crate) fn close_tab_focus_value(focus: CloseTabFocus) -> &'static str {
    match focus {
        CloseTabFocus::Right => CLOSE_TAB_FOCUS_RIGHT,
        CloseTabFocus::Left => CLOSE_TAB_FOCUS_LEFT,
        CloseTabFocus::First => CLOSE_TAB_FOCUS_FIRST,
        CloseTabFocus::Last => CLOSE_TAB_FOCUS_LAST,
        CloseTabFocus::Recent => CLOSE_TAB_FOCUS_RECENT,
    }
}

/// ドライブごとの最終訪問ディレクトリの記憶（#1350）のチェック状態を config へ書き出す。
///
/// 余白のダブルクリック（#1506, `panel_navigation.rs` の `write_navigation`）と同じく
/// **既定側（オン）も明示的に書く**。書かないと、一度オフにしてから戻したときに
/// `remember_drive_dirs = false` が残り、設定で戻したのに記憶が働かないままになる。
fn write_remember_drive_dirs(config: &mut Config, checked: bool) {
    config
        .navigation
        .get_or_insert_with(Default::default)
        .remember_drive_dirs = Some(checked);
}

impl TabPanel {
    /// `ROWS` と 1:1 で対応する、生成順のコントロール。
    ///
    /// 長さを `ROWS` と同じに固定してあるので、行を足して片方だけ直すとコンパイルが
    /// 通らない（`zip` で組むと末尾が黙って落ちる）。
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.new_tab_label,
            self.new_tab_current,
            self.new_tab_home,
            self.new_tab_find_existing,
            self.new_tab_position_label,
            self.new_tab_position_end,
            self.new_tab_position_adjacent,
            self.close_focus_label,
            self.close_focus_right,
            self.close_focus_left,
            self.close_focus_first,
            self.close_focus_last,
            self.close_focus_recent,
            self.remember_drive_dirs,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }

    /// 選ばれているラジオを [`CloseTabFocus`] で返す。どれも押されていなければ既定
    /// （[`CloseTabFocus::Right`]）——`BM_GETCHECK` が全部 0 を返す状況は生成直後には
    /// 起きないが、既定を返しておけば「どれでもない」を下流へ漏らさない。
    fn selected_close_focus(&self) -> CloseTabFocus {
        close_focus_controls(
            self.close_focus_right,
            self.close_focus_left,
            self.close_focus_first,
            self.close_focus_last,
            self.close_focus_recent,
        )
        .into_iter()
        .find(|&(hwnd, _)| Self::is_checked(hwnd))
        .map_or(CloseTabFocus::Right, |(_, focus)| focus)
    }
}

impl SettingsPanel for TabPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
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
        // 既定側（末尾）も明示的に書き出す（#1994。#1261 / #1712 と同じ理由）。
        config.window.new_tab_position = Some(
            if Self::is_checked(self.new_tab_position_adjacent) {
                NEW_TAB_POSITION_ADJACENT
            } else {
                NEW_TAB_POSITION_END
            }
            .to_string(),
        );
        // 既定（右のタブ）も明示的に書き出す（#1992。#1261 / #1712 と同じ理由）。
        config.window.close_tab_focus =
            Some(close_tab_focus_value(self.selected_close_focus()).to_string());
        write_remember_drive_dirs(config, Self::is_checked(self.remember_drive_dirs));
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            // 座標は `create` と同じ表（`ROWS`）から引く。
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
        DialogHelper::apply_font_to_controls(self.container, &TAB_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// #1681 / #1992 / #1994: **3 つのラジオ群が互いに閉じている**こと。
    ///
    /// 測るのは `IsDialogMessageW` が Tab / 矢印キーの行き先を決めるのに使うのと同じ 2 関数。
    /// このパネルはラジオ群を 3 つ持つので、**どの群の矢印キーも他の群へ流れ込まない**
    /// ことが要点になる——群を閉じるのは #1712 のチェックボックス（新規タブの群の直後）と
    /// 挿入位置のラベル（挿入位置の群の直前）と「タブを閉じたあと」のラベル（落とし先の群の
    /// 直前）で、どれも `ControlBuilder` の既定の `WS_GROUP` に任せている（#1697）。
    #[test]
    fn the_three_radio_groups_are_closed_against_each_other() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("タブパネルを作れない");

        let current = host.control(ID_RADIO_NEW_TAB_CURRENT);
        let home = host.control(ID_RADIO_NEW_TAB_HOME);
        let find_existing = host.control(ID_CHECK_NEW_TAB_FIND_EXISTING);
        let position_end = host.control(ID_RADIO_NEW_TAB_POSITION_END);
        let position_adjacent = host.control(ID_RADIO_NEW_TAB_POSITION_ADJACENT);
        let right = host.control(ID_RADIO_CLOSE_FOCUS_RIGHT);
        let recent = host.control(ID_RADIO_CLOSE_FOCUS_RECENT);

        assert_eq!(
            host.next_tab_item(host.start()),
            current,
            "パネル先頭のラジオへ Tab が届かない"
        );
        assert_eq!(
            host.next_tab_item(current),
            find_existing,
            "Tab はラジオ群をまたいで次のコントロールへ進む（群の 2 番目は飛ばす）"
        );
        assert_eq!(
            host.next_tab_item(find_existing),
            position_end,
            "Tab が挿入位置のラジオ群へ進まない"
        );
        assert_eq!(
            host.next_tab_item(position_end),
            right,
            "Tab が「タブを閉じたあと」のラジオ群へ進まない（挿入位置の群の 2 番目は飛ばす）"
        );

        assert_eq!(
            host.next_group_item(current),
            home,
            "矢印キーで群内の次のラジオへ移らない"
        );
        assert_eq!(
            host.next_group_item(home),
            current,
            "新規タブの群が折り返さない（合流のチェックボックスまで伸びている）"
        );
        assert_eq!(
            host.next_group_item(find_existing),
            find_existing,
            "合流のチェックボックス（#1712）がラジオの群を閉じていない"
        );
        assert_eq!(
            host.next_group_item(position_end),
            position_adjacent,
            "矢印キーで挿入位置の群内の次のラジオへ移らない"
        );
        assert_eq!(
            host.next_group_item(position_adjacent),
            position_end,
            "挿入位置の群が折り返さない（落とし先のラベルまで伸びている）"
        );
        assert_eq!(
            host.next_group_item(recent),
            right,
            "落とし先の群が折り返さない（5 つで閉じていない）"
        );
    }

    /// 行が重ならず、パネルの底（ボタン領域の上端）を超えないこと。`panel_display.rs` の
    /// 同名テストと同じ趣旨で、行を足したときに静かにはみ出すのを止める。
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        let mut bottom = 0;
        for (index, row) in ROWS.iter().enumerate() {
            assert!(
                row.1 >= bottom,
                "行 {index} の上端 {} が直前の行の下端 {bottom} より上にある",
                row.1
            );
            bottom = row.1 + row.3;
        }
        assert!(
            bottom <= BUTTON_AREA_TOP,
            "最下端 {bottom} がボタン領域の上端 {BUTTON_AREA_TOP} を超えている"
        );
    }

    /// ラジオの id と [`CloseTabFocus`] の対応（表示順）。**テストは表そのものを持たず、
    /// この 1 本の並びだけを見る**——`close_focus_controls` の対応表と同じ順で書いておくと、
    /// 表の 2 つを入れ替えたときに初期選択と書き戻しの両方が落ちる。
    const CLOSE_FOCUS_RADIOS: [(i32, CloseTabFocus); 5] = [
        (ID_RADIO_CLOSE_FOCUS_RIGHT, CloseTabFocus::Right),
        (ID_RADIO_CLOSE_FOCUS_LEFT, CloseTabFocus::Left),
        (ID_RADIO_CLOSE_FOCUS_FIRST, CloseTabFocus::First),
        (ID_RADIO_CLOSE_FOCUS_LAST, CloseTabFocus::Last),
        (ID_RADIO_CLOSE_FOCUS_RECENT, CloseTabFocus::Recent),
    ];

    fn config_with_close_focus(value: Option<&str>) -> Config {
        Config {
            window: crate::domain::config::WindowConfig {
                close_tab_focus: value.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// 保存済みの綴りで**画面のラジオの初期選択が決まる**（#1992）。
    ///
    /// `close_focus_controls` の対応表を入れ替えても、初期選択と書き戻しが同じ表を見るぶん
    /// 自己整合して緑のままになる——**id で見る**ことでその取り違えを落とす。未設定・未知の
    /// 綴りが既定（右）側を選ぶことも同じ表で見る。
    #[test]
    fn the_saved_value_decides_which_radio_is_checked() {
        let cases = [
            (None, CloseTabFocus::Right),
            (Some(CLOSE_TAB_FOCUS_RIGHT), CloseTabFocus::Right),
            (Some(CLOSE_TAB_FOCUS_LEFT), CloseTabFocus::Left),
            (Some(CLOSE_TAB_FOCUS_FIRST), CloseTabFocus::First),
            (Some(CLOSE_TAB_FOCUS_LAST), CloseTabFocus::Last),
            (Some(CLOSE_TAB_FOCUS_RECENT), CloseTabFocus::Recent),
            (Some("bogus"), CloseTabFocus::Right),
        ];
        for (value, expected) in cases {
            let host = PanelHost::visible();
            create(
                host.container(),
                HFONT::default(),
                96,
                &config_with_close_focus(value),
            )
            .expect("タブパネルを作れない");

            for (id, focus) in CLOSE_FOCUS_RADIOS {
                assert_eq!(
                    TabPanel::is_checked(host.control(id)),
                    focus == expected,
                    "{value:?}: id={id} の選択状態"
                );
            }
        }
    }

    /// OK 時は**選んだラジオの綴りを必ず書き出す**（#1992）。既定（右）側も書かないと、
    /// 別の方針から戻したときに旧値が残って切り替えが効かない（#1261 / #1712 と同じ形）。
    ///
    /// 押すのはラジオの id 側で、期待は `AppConfig::close_tab_focus()` の解釈結果で見る
    /// ——`write_to_config` が選択を無視して既定を固定で書いても落ちる。
    #[test]
    fn writing_back_records_the_selected_radio() {
        for (id, expected) in CLOSE_FOCUS_RADIOS {
            let host = PanelHost::visible();
            let panel = create(
                host.container(),
                HFONT::default(),
                96,
                // 既定と違う値で開いて、書き戻しが**開いたときの値ではなく画面**を見ることまで
                // 確かめる（`Recent` の回だけは初期値と一致するので、下で押し直しても変化なし）。
                &config_with_close_focus(Some(CLOSE_TAB_FOCUS_RECENT)),
            )
            .expect("タブパネルを作れない");

            unsafe {
                for (other, _) in CLOSE_FOCUS_RADIOS {
                    let check = if other == id {
                        BST_CHECKED
                    } else {
                        BST_UNCHECKED
                    };
                    SendMessageW(
                        host.control(other),
                        BM_SETCHECK,
                        Some(WPARAM(check)),
                        Some(LPARAM(0)),
                    );
                }
            }

            let mut config = config_with_close_focus(Some(CLOSE_TAB_FOCUS_RECENT));
            panel.write_to_config(&mut config);
            assert_eq!(config.close_tab_focus(), expected, "id={id}");
            assert!(
                config.window.close_tab_focus.is_some(),
                "id={id}: 既定側でもキーを消してはいけない"
            );
        }
    }

    /// ラジオと綴りの対応が全網羅であること。`CloseTabFocus` に値を足して
    /// [`close_tab_focus_value`] を直し忘れると、書き戻しが別の綴りへ倒れる。
    #[test]
    fn every_close_tab_focus_round_trips_through_its_config_value() {
        for focus in [
            CloseTabFocus::Right,
            CloseTabFocus::Left,
            CloseTabFocus::First,
            CloseTabFocus::Last,
            CloseTabFocus::Recent,
        ] {
            let config = Config {
                window: crate::domain::config::WindowConfig {
                    close_tab_focus: Some(close_tab_focus_value(focus).to_string()),
                    ..Default::default()
                },
                ..Default::default()
            };
            assert_eq!(config.close_tab_focus(), focus);
        }
    }

    /// ラジオの id と [`NewTabPosition`] の対応（表示順）。#1994。
    const NEW_TAB_POSITION_RADIOS: [(i32, NewTabPosition); 2] = [
        (ID_RADIO_NEW_TAB_POSITION_END, NewTabPosition::End),
        (ID_RADIO_NEW_TAB_POSITION_ADJACENT, NewTabPosition::Adjacent),
    ];

    fn config_with_new_tab_position(value: Option<&str>) -> Config {
        Config {
            window: crate::domain::config::WindowConfig {
                new_tab_position: value.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// 保存済みの綴りで**画面のラジオの初期選択が決まる**（#1994）。未設定・未知の綴りは
    /// どちらも既定（末尾）側を選ぶ。
    #[test]
    fn the_saved_value_decides_which_new_tab_position_radio_is_checked() {
        let cases = [
            (None, NewTabPosition::End),
            (Some(NEW_TAB_POSITION_END), NewTabPosition::End),
            (Some(NEW_TAB_POSITION_ADJACENT), NewTabPosition::Adjacent),
            (Some("bogus"), NewTabPosition::End),
        ];
        for (value, expected) in cases {
            let host = PanelHost::visible();
            create(
                host.container(),
                HFONT::default(),
                96,
                &config_with_new_tab_position(value),
            )
            .expect("タブパネルを作れない");

            for (id, position) in NEW_TAB_POSITION_RADIOS {
                assert_eq!(
                    TabPanel::is_checked(host.control(id)),
                    position == expected,
                    "{value:?}: id={id} の選択状態"
                );
            }
        }
    }

    /// ラジオと綴りの対応が全網羅であること（#1994）。押すのはラジオの id 側で、期待は
    /// `AppConfig::new_tab_position()` の解釈結果で見る——`write_to_config` が選択を無視して
    /// 既定を固定で書いても落ちる。既定と違う値で開いて、書き戻しが**開いたときの値ではなく
    /// 画面**を見ることまで確かめる（`Adjacent` の回だけは初期値と一致するので、下で押し
    /// 直しても変化なし）。
    #[test]
    fn every_new_tab_position_round_trips_through_its_config_value() {
        for (id, expected) in NEW_TAB_POSITION_RADIOS {
            let host = PanelHost::visible();
            let panel = create(
                host.container(),
                HFONT::default(),
                96,
                &config_with_new_tab_position(Some(NEW_TAB_POSITION_ADJACENT)),
            )
            .expect("タブパネルを作れない");

            unsafe {
                for (other, _) in NEW_TAB_POSITION_RADIOS {
                    let check = if other == id {
                        BST_CHECKED
                    } else {
                        BST_UNCHECKED
                    };
                    SendMessageW(
                        host.control(other),
                        BM_SETCHECK,
                        Some(WPARAM(check)),
                        Some(LPARAM(0)),
                    );
                }
            }

            let mut config = config_with_new_tab_position(Some(NEW_TAB_POSITION_ADJACENT));
            panel.write_to_config(&mut config);
            assert_eq!(config.new_tab_position(), expected, "id={id}");
            assert!(
                config.window.new_tab_position.is_some(),
                "id={id}: 既定側でもキーを消してはいけない"
            );
        }
    }

    /// #1350: オフへ戻した設定は `Some(false)` として書き出す。キーごと消すと旧 `true` が
    /// 生き残り、設定で切ったのにドライブの記憶が働き続ける（`panel_display.rs` の
    /// `panel_navigation.rs` の `write_navigation` と同じ形）。
    #[test]
    fn turning_the_remember_drive_dirs_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            navigation: Some(crate::domain::config::NavigationConfig {
                blank_double_click_go_up: None,
                remember_drive_dirs: Some(true),
                double_click: None,
                remember_cursor_positions: None,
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
}
