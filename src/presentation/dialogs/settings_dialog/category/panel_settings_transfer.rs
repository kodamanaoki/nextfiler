//! 「書き出しと読み込み」パネル（#1504）。設定一式をアーカイブへ書き出し / から読み込む。
//!
//! 値を編集するパネルではなく**その場で実行する操作**を 2 つ置く。したがって
//! [`SettingsPanel::write_to_config`] は何もしない——ここでの操作はボタンを押した時点で
//! ファイルへ効く。
//!
//! # 読み込んだらダイアログを閉じる
//!
//! 各パネルはダイアログを開いた時点の値をコントロールに持っており、OK は
//! 「設定を読み直す → 全パネルの `write_to_config` を走らせる → 保存」の順で動く。
//! 読み込みの後にそのまま OK を押されると、**読み込む前の値が上から書き戻る**
//! （テーマもフォントも言語もクラウドも、パネルが持っているのは古い側）。
//! 読み込みが成功したらその場でダイアログを閉じ、OK を押せる状態を残さない。
//!
//! # 書き出すのはディスクにある設定
//!
//! 書き出しは `config.toml` / `tags.toml` をそのまま読む。したがって、このダイアログで
//! 変更してまだ OK していない内容は入らない。説明文でそう書いてある。
//!
//! 操作そのもの（ファイル選択・確認・結果表示）は
//! [`settings_transfer`](crate::presentation::dialogs::settings_transfer) に置いてある——
//! メニュー / コマンドパレットからのコマンドと同じ流れを共有するため。

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_READONLY, GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::infrastructure::app_paths;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;
use crate::presentation::dialogs::settings_transfer;

// コントロール id はパネルごとに 100 番台の帯を分ける（1200 番台は migemo が使用中）。
pub const ID_ST_DESC_LABEL: i32 = 1300;
pub const ID_ST_BTN_EXPORT: i32 = 1301;
pub const ID_ST_BTN_IMPORT: i32 = 1302;
pub const ID_ST_LOCATION_LABEL: i32 = 1303;
pub const ID_ST_LOCATION_EDIT: i32 = 1304;

// 高さは**文言が最も嵩む言語**で決める。行送りは 96dpi 換算で 20px（#867 / #864 と同じ）。
// 説明は日本語で 5 行になるので 5 行ぶん + 余白を確保する。
const DESC: (i32, i32, i32, i32) = (16, 12, 476, 108);
const BTN_EXPORT: (i32, i32, i32, i32) = (16, 128, 140, 30);
const BTN_IMPORT: (i32, i32, i32, i32) = (164, 128, 140, 30);
const LOCATION_LABEL: (i32, i32, i32, i32) = (16, 172, 476, 20);
const LOCATION_EDIT: (i32, i32, i32, i32) = (16, 196, 476, 24);

const ALL_IDS: [i32; 5] = [
    ID_ST_DESC_LABEL,
    ID_ST_BTN_EXPORT,
    ID_ST_BTN_IMPORT,
    ID_ST_LOCATION_LABEL,
    ID_ST_LOCATION_EDIT,
];

/// 「書き出しと読み込み」カテゴリのパネル。
pub struct SettingsTransferPanel {
    container: HWND,
    /// 読み込み後に [`AppMessage::SettingsImported`] を投げる先＝メインウィンドウ。
    ///
    /// [`crate::presentation::dialogs::settings_dialog`] の OK が
    /// `AppMessage::SettingsChanged` を投げるのと同じ相手。
    parent_hwnd: HWND,
}

/// パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    parent_hwnd: HWND,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-transfer-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_ST_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-transfer-export-button"))
        .rect(BTN_EXPORT.0, BTN_EXPORT.1, BTN_EXPORT.2, BTN_EXPORT.3)
        .id(ID_ST_BTN_EXPORT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-transfer-import-button"))
        // 帯の 2 個目。矢印キーで隣のボタンへ移れる Win32 の作法を残す（#1697）。
        .group_member(GroupMember::Button)
        .rect(BTN_IMPORT.0, BTN_IMPORT.1, BTN_IMPORT.2, BTN_IMPORT.3)
        .id(ID_ST_BTN_IMPORT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-transfer-location-label"))
        .rect(
            LOCATION_LABEL.0,
            LOCATION_LABEL.1,
            LOCATION_LABEL.2,
            LOCATION_LABEL.3,
        )
        .id(ID_ST_LOCATION_LABEL)
        .build()?;

    // 置き場所は読み取り専用の EDIT で出す。STATIC だと選択もコピーもできず、
    // 「エクスプローラーで開きたい」利用者がパスを手で写すことになる。
    ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&app_paths::data_dir().display().to_string())
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32)
                | WINDOW_STYLE(ES_READONLY as u32),
        )
        .rect(
            LOCATION_EDIT.0,
            LOCATION_EDIT.1,
            LOCATION_EDIT.2,
            LOCATION_EDIT.3,
        )
        .id(ID_ST_LOCATION_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(SettingsTransferPanel {
        container: parent,
        parent_hwnd,
    }))
}

impl SettingsPanel for SettingsTransferPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn reposition(&self, dpi: u32) {
        for (id, r) in [
            (ID_ST_DESC_LABEL, DESC),
            (ID_ST_BTN_EXPORT, BTN_EXPORT),
            (ID_ST_BTN_IMPORT, BTN_IMPORT),
            (ID_ST_LOCATION_LABEL, LOCATION_LABEL),
            (ID_ST_LOCATION_EDIT, LOCATION_EDIT),
        ] {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(self.container), id) } {
                unsafe {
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
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        match id {
            ID_ST_BTN_EXPORT => {
                settings_transfer::run_export(window);
                true
            }
            ID_ST_BTN_IMPORT => {
                if settings_transfer::run_import(window) {
                    // 読み込めたらここで閉じる。OK を押せる状態を残すと、パネルが持っている
                    // 古い値が読み込んだ設定の上へ書き戻る（モジュールドキュメント参照）。
                    DialogHelper::restore_parent_and_close(window);
                    // 反映はダイアログを閉じてから。ツリーの組み直しやペイン構成の切り替えを
                    // 含むので、モーダルが出ている最中には走らせない。
                    crate::presentation::windows::main_window::app_message::post_app_message(
                        self.parent_hwnd,
                        crate::presentation::windows::main_window::app_message::AppMessage::SettingsImported,
                    );
                }
                true
            }
            _ => false,
        }
    }
}
