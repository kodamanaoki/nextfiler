//! 「一般 > 起動」パネル（#1472）。起動時にどこを開くかを選ぶ。
//!
//! 3 択（前回のセッションを復元 / 指定したフォルダー / ホーム）のラジオと、固定フォルダーの
//! 入力欄・「参照…」ボタンを持つ。値の意味と既定の倒し方は
//! [`AppConfig::startup_location`](crate::domain::config::AppConfig::startup_location) が
//! 単独で持ち、ここは綴りを書き出すだけの窓口である。

use windows::Win32::Foundation::HWND;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, ES_AUTOHSCROLL, GetWindowTextLengthW, GetWindowTextW, SendMessageW,
    SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, STARTUP_LOCATION_FOLDER, STARTUP_LOCATION_HOME, STARTUP_LOCATION_RESTORE,
    StartupLocation,
};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（1600 番台まで使用中）。
// **`WM_COMMAND` をダイアログ本体へ転送するパネル**なので、id がダイアログ全体で一意でないと
// `DialogState::on_command` のパネル走査が別パネルの id を掴む。
pub const ID_STARTUP_LABEL: i32 = 1700;
pub const ID_STARTUP_RADIO_RESTORE: i32 = 1701;
pub const ID_STARTUP_RADIO_FOLDER: i32 = 1702;
pub const ID_STARTUP_RADIO_HOME: i32 = 1703;
pub const ID_STARTUP_FOLDER_EDIT: i32 = 1704;
pub const ID_STARTUP_BTN_BROWSE: i32 = 1705;

// 行の矩形（96dpi 換算・`(x, y, width, height)`）。**`create` と `reposition` はこの表だけを
// 見る**（`panel_display.rs` / `panel_theme.rs` と同じ流儀。座標を両方へ書くと、行を足した人が
// 片方だけ直して DPI 変更でパネルが崩れる）。
const ROW_LABEL: (i32, i32, i32, i32) = (16, 16, 440, 20);
const ROW_RESTORE: (i32, i32, i32, i32) = (16, 40, 440, 24);
const ROW_FOLDER: (i32, i32, i32, i32) = (16, 68, 440, 24);
const ROW_HOME: (i32, i32, i32, i32) = (16, 96, 440, 24);
// 固定フォルダーの入力欄は、どのラジオに属するかが分かるよう 1 段下げる。右端（476）は
// ビューアーパネルの入力欄と揃えてある。
const ROW_FOLDER_EDIT: (i32, i32, i32, i32) = (36, 128, 336, 24);
const ROW_BROWSE: (i32, i32, i32, i32) = (380, 128, 96, 24);

/// 生成順に並べた行の矩形。`reposition` が [`StartupPanel::controls_in_row_order`] と
/// **同じ長さの配列**として対にするので、片方だけ増やすとコンパイルが通らない。
const ROWS: [(i32, i32, i32, i32); 6] = [
    ROW_LABEL,
    ROW_RESTORE,
    ROW_FOLDER,
    ROW_HOME,
    ROW_FOLDER_EDIT,
    ROW_BROWSE,
];

/// フォント適用の対象。ラベルも含める（含めないとダイアログのフォントが当たらず、
/// システム既定の見た目のまま残る）。件数は `ROWS` と突き合わせる。
const STARTUP_IDS: [i32; 6] = [
    ID_STARTUP_LABEL,
    ID_STARTUP_RADIO_RESTORE,
    ID_STARTUP_RADIO_FOLDER,
    ID_STARTUP_RADIO_HOME,
    ID_STARTUP_FOLDER_EDIT,
    ID_STARTUP_BTN_BROWSE,
];

const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// 起動カテゴリのパネル。
pub struct StartupPanel {
    container: HWND,
    label: HWND,
    restore: HWND,
    folder: HWND,
    home: HWND,
    folder_edit: HWND,
    browse: HWND,
}

/// 起動パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let radio_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON);

    let label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-startup-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(ROW_LABEL.0, ROW_LABEL.1, ROW_LABEL.2, ROW_LABEL.3)
        .id(ID_STARTUP_LABEL)
        .build()?;

    // ラジオ 3 つは**z オーダー上で連続**していなければならない（`GetNextDlgGroupItem` は
    // z オーダーを歩く）。入力欄を途中へ挟むと群がそこで切れ、矢印キーが「ホーム」へ届かない。
    let restore = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-startup-restore"))
        .style(radio_style)
        .rect(ROW_RESTORE.0, ROW_RESTORE.1, ROW_RESTORE.2, ROW_RESTORE.3)
        .id(ID_STARTUP_RADIO_RESTORE)
        .build()?;

    let folder = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-startup-folder"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(ROW_FOLDER.0, ROW_FOLDER.1, ROW_FOLDER.2, ROW_FOLDER.3)
        .id(ID_STARTUP_RADIO_FOLDER)
        .build()?;

    let home = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-startup-home"))
        .group_member(GroupMember::Radio)
        .style(radio_style)
        .rect(ROW_HOME.0, ROW_HOME.1, ROW_HOME.2, ROW_HOME.3)
        .id(ID_STARTUP_RADIO_HOME)
        .build()?;

    // ラジオの群はここで閉じる——`ControlBuilder` が既定で `WS_GROUP` を付けるので、
    // 閉じるために書くことは無い（#1697）。
    let folder_edit = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(config.window.startup_folder.as_deref().unwrap_or_default())
        // ES_AUTOHSCROLL: 長いパスを横スクロールで入力・表示できるようにする。
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(
            ROW_FOLDER_EDIT.0,
            ROW_FOLDER_EDIT.1,
            ROW_FOLDER_EDIT.2,
            ROW_FOLDER_EDIT.3,
        )
        .id(ID_STARTUP_FOLDER_EDIT)
        .build()?;

    let browse = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-startup-browse"))
        .rect(ROW_BROWSE.0, ROW_BROWSE.1, ROW_BROWSE.2, ROW_BROWSE.3)
        .id(ID_STARTUP_BTN_BROWSE)
        .build()?;

    // 初期選択は `startup_location()` から引く。**未設定・未知の値・行き先の無い
    // `"folder"` はすべて「復元」側**で、その倒し方はアクセサ 1 か所が持つ。
    let selected = match config.startup_location() {
        StartupLocation::Restore => ID_STARTUP_RADIO_RESTORE,
        StartupLocation::Folder(_) => ID_STARTUP_RADIO_FOLDER,
        StartupLocation::Home => ID_STARTUP_RADIO_HOME,
    };
    unsafe {
        for (hwnd, id) in [
            (restore, ID_STARTUP_RADIO_RESTORE),
            (folder, ID_STARTUP_RADIO_FOLDER),
            (home, ID_STARTUP_RADIO_HOME),
        ] {
            let check = if id == selected {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            };
            SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
        }
    }
    set_folder_controls_enabled(folder_edit, browse, selected == ID_STARTUP_RADIO_FOLDER);

    DialogHelper::apply_font_to_controls(parent, &STARTUP_IDS, h_font);

    Ok(Box::new(StartupPanel {
        container: parent,
        label,
        restore,
        folder,
        home,
        folder_edit,
        browse,
    }))
}

impl StartupPanel {
    /// `ROWS` と 1:1 で対応する、生成順のコントロール。
    ///
    /// 長さを `ROWS` と同じに固定してあるので、行を足して片方だけ直すとコンパイルが
    /// 通らない（`zip` で組むと末尾が黙って落ちる）。
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.label,
            self.restore,
            self.folder,
            self.home,
            self.folder_edit,
            self.browse,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for StartupPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // **既定側（復元）も明示的に書き出す。** 書かないと、固定フォルダーから戻したときに
        // 旧値が残り、切り替えたつもりが効かない（#1261 / #1712 と同じ理由）。
        config.window.startup_location = Some(
            if Self::is_checked(self.home) {
                STARTUP_LOCATION_HOME
            } else if Self::is_checked(self.folder) {
                STARTUP_LOCATION_FOLDER
            } else {
                STARTUP_LOCATION_RESTORE
            }
            .to_string(),
        );
        // 入力欄は**モードに関わらず**書き出す。復元やホームへ切り替えたときに消してしまうと、
        // 固定フォルダーへ戻すたびに指定し直しになる（`startup_location()` はモードが
        // `"folder"` でなければこの値を見ないので、残っていても効かない）。
        config.window.startup_folder = Some(read_edit(self.folder_edit));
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
        DialogHelper::apply_font_to_controls(self.container, &STARTUP_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        match id {
            ID_STARTUP_BTN_BROWSE => {
                if let Some(path) = DialogHelper::browse_for_folder(window) {
                    let text: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
                    unsafe {
                        let _ =
                            SetWindowTextW(self.folder_edit, windows::core::PCWSTR(text.as_ptr()));
                    }
                }
                true
            }
            // ラジオを押すたびに引き直す。押されたラジオの id で決め打ちにすると、
            // キーボードで群を移った場合（`WM_COMMAND` は来るが押下の意味が違う）に
            // 実際のチェック状態とずれる。
            ID_STARTUP_RADIO_RESTORE | ID_STARTUP_RADIO_FOLDER | ID_STARTUP_RADIO_HOME => {
                set_folder_controls_enabled(
                    self.folder_edit,
                    self.browse,
                    Self::is_checked(self.folder),
                );
                true
            }
            _ => false,
        }
    }
}

/// 固定フォルダーの入力欄と「参照…」の有効/無効を、そのモードが選ばれているかに揃える。
///
/// `create` と `on_command` の両方から呼ぶ。片方だけにすると「開いた直後だけ噛み合っていない」
/// （あるいはその逆）になる。
fn set_folder_controls_enabled(folder_edit: HWND, browse: HWND, enabled: bool) {
    unsafe {
        let _ = EnableWindow(folder_edit, enabled);
        let _ = EnableWindow(browse, enabled);
    }
}

/// 入力欄の現在値（前後の空白を落とす）。
fn read_edit(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
            .trim()
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::WindowConfig;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows::Win32::UI::WindowsAndMessaging::BN_CLICKED;

    fn config_with(startup_location: Option<&str>, startup_folder: Option<&str>) -> Config {
        Config {
            window: WindowConfig {
                startup_location: startup_location.map(str::to_string),
                startup_folder: startup_folder.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// 行が重ならず、生成順どおりに上から下へ積まれ、パネルの中に収まること（#1505 と同型）。
    ///
    /// 生成順はそのまま Tab 順（メインループに `IsDialogMessage` が無く、順序は z オーダー）
    /// なので、**y が単調増加でないと Tab が画面を上下に飛ぶ**。件数を `STARTUP_IDS` と
    /// 突き合わせるので、コントロールを足して `ROWS` へ載せ忘れても落ちる。
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        assert_eq!(
            ROWS.len(),
            STARTUP_IDS.len(),
            "行の表とフォント適用の対象が食い違っている（コントロールを足して片方へ載せ忘れた）"
        );

        let mut previous_bottom = 0;
        for (index, &(x, y, width, height)) in ROWS.iter().enumerate() {
            assert!(x >= 16, "行 {index}: 左端がパネルの余白より内側");
            assert!(width > 0 && height > 0, "行 {index}: 大きさが 0");
            // 入力欄と「参照…」は同じ行に並ぶので、下端が同じ行だけ重なりを許す。
            assert!(
                y >= previous_bottom || y + height == previous_bottom,
                "行 {index}: y={y} が直前の行の下端 {previous_bottom} と重なる（生成順＝Tab 順\
                 なので、差し込んだら以降を下げること）"
            );
            previous_bottom = previous_bottom.max(y + height);
        }
        assert!(
            previous_bottom <= BUTTON_AREA_TOP,
            "最下端 {previous_bottom} がパネルの高さ {BUTTON_AREA_TOP} を超えている"
        );
    }

    /// 入力欄と「参照…」が横に並び、重ならないこと（`ROWS` の縦の検査だけでは見えない）。
    #[test]
    fn the_folder_edit_and_browse_button_sit_side_by_side() {
        assert_eq!(ROW_FOLDER_EDIT.1, ROW_BROWSE.1, "同じ行に並ぶ");
        assert!(
            ROW_FOLDER_EDIT.0 + ROW_FOLDER_EDIT.2 <= ROW_BROWSE.0,
            "入力欄がボタンへ食い込んでいる"
        );
    }

    /// #1681 / #1697: ラジオが 1 つの群を作り、Tab は群をまたいで次のコントロールへ進む。
    ///
    /// 測るのは `IsDialogMessageW` が Tab / 矢印キーの行き先を決めるのに使うのと同じ 2 関数。
    /// **入力欄をラジオの間へ挟むと群が切れる**ので、「ホーム」まで矢印で辿れることを見る。
    #[test]
    fn the_startup_radios_form_one_group_reachable_by_tab() {
        let host = PanelHost::visible();
        // 固定フォルダーで開く（入力欄が有効でないと `GetNextDlgTabItem` が飛ばす）。
        create(
            host.container(),
            HFONT::default(),
            96,
            &config_with(Some(STARTUP_LOCATION_FOLDER), Some("D:\\work")),
        )
        .expect("起動パネルを作れない");

        let restore = host.control(ID_STARTUP_RADIO_RESTORE);
        let folder = host.control(ID_STARTUP_RADIO_FOLDER);
        let home = host.control(ID_STARTUP_RADIO_HOME);
        let edit = host.control(ID_STARTUP_FOLDER_EDIT);

        // Tab が止まるのは**選ばれているラジオ**。`BM_SETCHECK` は自動ラジオの `WS_TABSTOP`
        // を選択側へ移すので、群の先頭（復元）ではなく現在の選択（固定フォルダー）へ届く。
        assert_eq!(
            host.next_tab_item(host.start()),
            folder,
            "パネルのラジオ群へ Tab が届かない"
        );
        assert_eq!(
            host.next_tab_item(folder),
            edit,
            "Tab はラジオ群をまたいで入力欄へ進む（群の残りは飛ばす）"
        );

        assert_eq!(
            host.next_group_item(restore),
            folder,
            "矢印で 2 つ目へ移らない"
        );
        assert_eq!(
            host.next_group_item(folder),
            home,
            "矢印で 3 つ目へ移らない（入力欄が群を切っている）"
        );
        assert_eq!(
            host.next_group_item(home),
            restore,
            "群の末尾から先頭へ折り返さない（入力欄まで伸びている）"
        );
    }

    /// 復元・ホームで開いたときは、無効化した入力欄と「参照…」を Tab が飛ばす
    /// （`GetNextDlgTabItem` は無効なコントロールに止まらない）。効かない欄でキャレットが
    /// 止まらないので、無効化はキーボード操作の側でも正しく働く。
    #[test]
    fn tab_skips_the_folder_controls_while_they_are_disabled() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("起動パネルを作れない");

        let next = host.next_tab_item(host.control(ID_STARTUP_RADIO_RESTORE));
        assert_ne!(next, host.control(ID_STARTUP_FOLDER_EDIT));
        assert_ne!(next, host.control(ID_STARTUP_BTN_BROWSE));
    }

    /// 未設定の config は「前回のセッションを復元」で開き、固定フォルダーの入力欄は無効。
    #[test]
    fn an_unset_config_opens_on_restore_with_the_folder_controls_disabled() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("起動パネルを作れない");

        assert!(StartupPanel::is_checked(
            host.control(ID_STARTUP_RADIO_RESTORE)
        ));
        assert!(!StartupPanel::is_checked(
            host.control(ID_STARTUP_RADIO_FOLDER)
        ));
        assert!(!StartupPanel::is_checked(
            host.control(ID_STARTUP_RADIO_HOME)
        ));
        assert!(
            !unsafe { IsWindowEnabled(host.control(ID_STARTUP_FOLDER_EDIT)) }.as_bool(),
            "復元モードで固定フォルダーの入力欄が有効になっている"
        );
        assert!(!unsafe { IsWindowEnabled(host.control(ID_STARTUP_BTN_BROWSE)) }.as_bool());
    }

    /// 保存済みのモードでラジオの初期選択が決まり、固定フォルダーのときだけ入力欄が有効。
    #[test]
    fn the_saved_mode_decides_the_initial_selection() {
        let cases = [
            (STARTUP_LOCATION_RESTORE, ID_STARTUP_RADIO_RESTORE, false),
            (STARTUP_LOCATION_FOLDER, ID_STARTUP_RADIO_FOLDER, true),
            (STARTUP_LOCATION_HOME, ID_STARTUP_RADIO_HOME, false),
        ];
        for (location, expected, folder_enabled) in cases {
            let host = PanelHost::visible();
            create(
                host.container(),
                HFONT::default(),
                96,
                &config_with(Some(location), Some("D:\\work")),
            )
            .expect("起動パネルを作れない");

            for id in [
                ID_STARTUP_RADIO_RESTORE,
                ID_STARTUP_RADIO_FOLDER,
                ID_STARTUP_RADIO_HOME,
            ] {
                assert_eq!(
                    StartupPanel::is_checked(host.control(id)),
                    id == expected,
                    "{location}: id={id} の選択状態"
                );
            }
            assert_eq!(
                unsafe { IsWindowEnabled(host.control(ID_STARTUP_FOLDER_EDIT)) }.as_bool(),
                folder_enabled,
                "{location}: 入力欄の有効状態"
            );
        }
    }

    /// 「固定フォルダー」なのに行き先が空の config は、**復元側**を選んで開く。
    /// アクセサ（`startup_location()`）の倒し方と画面が食い違わないことを見る。
    #[test]
    fn a_folder_mode_without_a_destination_opens_on_restore() {
        let host = PanelHost::visible();
        create(
            host.container(),
            HFONT::default(),
            96,
            &config_with(Some(STARTUP_LOCATION_FOLDER), Some("   ")),
        )
        .expect("起動パネルを作れない");

        assert!(StartupPanel::is_checked(
            host.control(ID_STARTUP_RADIO_RESTORE)
        ));
        assert!(!StartupPanel::is_checked(
            host.control(ID_STARTUP_RADIO_FOLDER)
        ));
    }

    /// ラジオを押すと入力欄の有効/無効が追随する（`on_command` の配線）。
    #[test]
    fn switching_the_mode_toggles_the_folder_controls() {
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("起動パネルを作れない");

        let folder = host.control(ID_STARTUP_RADIO_FOLDER);
        let restore = host.control(ID_STARTUP_RADIO_RESTORE);
        let edit = host.control(ID_STARTUP_FOLDER_EDIT);

        // `BS_AUTORADIOBUTTON` の自動選択はユーザー入力でしか起きないので、押下と同じ状態を
        // 直接作ってから通知だけを流す。
        unsafe {
            SendMessageW(
                folder,
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED)),
                Some(LPARAM(0)),
            );
            SendMessageW(
                restore,
                BM_SETCHECK,
                Some(WPARAM(BST_UNCHECKED)),
                Some(LPARAM(0)),
            );
        }
        assert!(panel.on_command(host.container(), ID_STARTUP_RADIO_FOLDER, BN_CLICKED));
        assert!(
            unsafe { IsWindowEnabled(edit) }.as_bool(),
            "固定フォルダーを選んでも入力欄が無効のまま"
        );

        unsafe {
            SendMessageW(
                folder,
                BM_SETCHECK,
                Some(WPARAM(BST_UNCHECKED)),
                Some(LPARAM(0)),
            );
            SendMessageW(
                restore,
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED)),
                Some(LPARAM(0)),
            );
        }
        assert!(panel.on_command(host.container(), ID_STARTUP_RADIO_RESTORE, BN_CLICKED));
        assert!(
            !unsafe { IsWindowEnabled(edit) }.as_bool(),
            "復元へ戻しても入力欄が有効のまま"
        );
    }

    /// OK 時は**選んだモードを必ず書き出す**。既定側を書かないと、固定フォルダーから
    /// 復元へ戻したときに旧値が残って切り替えが効かない（#1261 / #1712 と同じ形）。
    #[test]
    fn writing_back_always_records_the_selected_mode() {
        let host = PanelHost::visible();
        let panel = create(
            host.container(),
            HFONT::default(),
            96,
            &config_with(Some(STARTUP_LOCATION_FOLDER), Some("D:\\work")),
        )
        .expect("起動パネルを作れない");

        // 固定フォルダーのまま書き出す。
        let mut config = Config::default();
        panel.write_to_config(&mut config);
        assert_eq!(
            config.startup_location(),
            StartupLocation::Folder("D:\\work")
        );

        // 復元へ戻すと、綴りも「復元」に置き換わる（キーが消えるのではない）。
        unsafe {
            SendMessageW(
                host.control(ID_STARTUP_RADIO_FOLDER),
                BM_SETCHECK,
                Some(WPARAM(BST_UNCHECKED)),
                Some(LPARAM(0)),
            );
            SendMessageW(
                host.control(ID_STARTUP_RADIO_RESTORE),
                BM_SETCHECK,
                Some(WPARAM(BST_CHECKED)),
                Some(LPARAM(0)),
            );
        }
        let mut config = config_with(Some(STARTUP_LOCATION_FOLDER), Some("D:\\work"));
        panel.write_to_config(&mut config);
        assert_eq!(
            config.window.startup_location.as_deref(),
            Some(STARTUP_LOCATION_RESTORE)
        );
        assert_eq!(config.startup_location(), StartupLocation::Restore);
        // 行き先は消さない。復元・ホームへ寄り道しても、戻したときに指定し直しにならない。
        assert_eq!(config.window.startup_folder.as_deref(), Some("D:\\work"));
    }
}
