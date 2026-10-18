//! 「一般 > ファイル操作 > 仮想ごみ箱」パネル（#1434 / #2715）。ごみ箱の無い保存先で削除した
//! 項目の保持日数と、1 回の削除で退避できるサイズの上限を決める。
//!
//! [`panel_file_operations`](super::panel_file_operations) と**同じ `[file_operations]`
//! セクション**を触るので、書き戻しは clone-modify-write（[`SettingsPanel::write_to_config`]
//! の規約）で、自分が持つ 2 キーだけを書き換える。
//!
//! 数値欄は `ES_NUMBER` で数字以外を弾き、保存前に [`Config::virtual_trash_days`] /
//! [`Config::virtual_trash_max_bytes`] と同じ範囲へクランプする——**保存値と実際に効く値を
//! ずらさない**。空欄と、数字以外を含む入力は `None`（キーを書かない＝既定）。数字だけの桁あふれは上限へ飽和させる。
//! 日数の `0` は「使わない」という別の選択なので `Some(0)` として書く。

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_NUMBER, GetWindowTextLengthW, GetWindowTextW, WINDOW_STYLE, WS_BORDER,
    WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, DEFAULT_VIRTUAL_TRASH_DAYS, DEFAULT_VIRTUAL_TRASH_MAX_MB,
    MAX_VIRTUAL_TRASH_DAYS, MAX_VIRTUAL_TRASH_MAX_MB,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（3400 番台は注意喚起）。
pub const ID_VTRASH_DESC: i32 = 3500;
pub const ID_VTRASH_DAYS_LABEL: i32 = 3501;
pub const ID_VTRASH_DAYS_EDIT: i32 = 3502;
pub const ID_VTRASH_DAYS_DESC: i32 = 3503;
pub const ID_VTRASH_MAX_LABEL: i32 = 3504;
pub const ID_VTRASH_MAX_EDIT: i32 = 3505;
pub const ID_VTRASH_MAX_DESC: i32 = 3506;

// 行送りは 96dpi 換算で 20px。較正は `panel_unattended.rs` の実測（幅 460・en 507 文字が
// 8 行）で、**en 1 行あたりおよそ 63 文字**。**ja だけ見て決めない**——同じ文面でも en の
// ほうが先に溢れる（#1448 で 2 度踏んだ形）。OK/キャンセルの領域（446）の手前で止める。
//
// ページ説明: en 約 270 文字＝約 5 行。枠は 100px（5 行）。
const DESC: (i32, i32, i32, i32) = (16, 12, 460, 100);
const DAYS_LABEL: (i32, i32, i32, i32) = (16, 120, 460, 20);
const DAYS_EDIT: (i32, i32, i32, i32) = (16, 142, 120, 24);
// 日数の説明: en 約 290 文字＝約 5 行。枠は 100px（5 行）。
const DAYS_DESC: (i32, i32, i32, i32) = (16, 172, 460, 100);
const MAX_LABEL: (i32, i32, i32, i32) = (16, 280, 460, 20);
const MAX_EDIT: (i32, i32, i32, i32) = (16, 302, 120, 24);
// 上限の説明: en 約 200 文字＝約 4 行。枠は 100px（5 行）で下端 432。**どの説明も文面を
// 伸ばさないこと**——下に 14px しか残っていない。
const MAX_DESC: (i32, i32, i32, i32) = (16, 332, 460, 100);

const ALL_IDS: [i32; 7] = [
    ID_VTRASH_DESC,
    ID_VTRASH_DAYS_LABEL,
    ID_VTRASH_DAYS_EDIT,
    ID_VTRASH_DAYS_DESC,
    ID_VTRASH_MAX_LABEL,
    ID_VTRASH_MAX_EDIT,
    ID_VTRASH_MAX_DESC,
];

/// 仮想ごみ箱カテゴリのパネル。
pub struct VirtualTrashPanel {
    container: HWND,
    days: HWND,
    max_mb: HWND,
}

/// 数値入力欄に出す初期値。`None`（既定のまま）は空欄。
fn number_text<T: ToString>(value: Option<T>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// 入力された保持日数を保存する形にする。`0` は「使わない」として残す。
fn clamp_days(typed: Option<u32>) -> Option<u32> {
    typed.map(|days| days.min(MAX_VIRTUAL_TRASH_DAYS))
}

/// 入力された上限（MB）を保存する形にする。`AppConfig::virtual_trash_max_bytes` と同じ範囲。
fn clamp_max_mb(typed: Option<u64>) -> Option<u64> {
    typed.map(|mb| mb.clamp(1, MAX_VIRTUAL_TRASH_MAX_MB))
}

/// 入力欄の文字列を数値にする。空欄と、数字以外を含む入力（貼り付け）は `None`。
///
/// **数字だけの桁あふれは `saturated` へ飽和させる**。`None`（＝既定）へ倒すと、上限より大きい
/// 値を打った利用者が 1 桁多いだけで黙って既定の 7 日に戻され、入力の大小と効く値が単調で
/// なくなる。飽和させれば後段のクランプで上限になる。
fn parse_number<T: std::str::FromStr>(text: &str, saturated: T) -> Option<T> {
    if text.is_empty() {
        return None;
    }
    match text.parse::<T>() {
        Ok(v) => Some(v),
        Err(_) if text.bytes().all(|b| b.is_ascii_digit()) => Some(saturated),
        Err(_) => None,
    }
}

/// 数値入力欄を読む。規則は [`parse_number`]。
fn read_number<T: std::str::FromStr>(hwnd: HWND, saturated: T) -> Option<T> {
    parse_number(&read_edit(hwnd), saturated)
}

/// EDIT の内容を取り出す（前後の空白は落とす）。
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

/// 仮想ごみ箱パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    let label = |text: String, r: (i32, i32, i32, i32), id: i32| -> anyhow::Result<HWND> {
        ControlBuilder::new(parent, dpi)
            .text(&text)
            .rect(r.0, r.1, r.2, r.3)
            .id(id)
            .build()
    };
    let edit = |text: String, r: (i32, i32, i32, i32), id: i32| -> anyhow::Result<HWND> {
        ControlBuilder::new(parent, dpi)
            .class(w!("EDIT"))
            .text(&text)
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WINDOW_STYLE(ES_NUMBER as u32)
                    | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            )
            .rect(r.0, r.1, r.2, r.3)
            .id(id)
            .build()
    };

    label(
        crate::fl!("settings-virtual-trash-description"),
        DESC,
        ID_VTRASH_DESC,
    )?;
    label(
        crate::fl!("settings-virtual-trash-days-label"),
        DAYS_LABEL,
        ID_VTRASH_DAYS_LABEL,
    )?;
    let days = edit(
        number_text(file_operations.virtual_trash_days),
        DAYS_EDIT,
        ID_VTRASH_DAYS_EDIT,
    )?;
    label(
        crate::fl!(
            "settings-virtual-trash-days-description",
            default = DEFAULT_VIRTUAL_TRASH_DAYS.to_string(),
            max = MAX_VIRTUAL_TRASH_DAYS.to_string()
        ),
        DAYS_DESC,
        ID_VTRASH_DAYS_DESC,
    )?;
    label(
        crate::fl!("settings-virtual-trash-max-label"),
        MAX_LABEL,
        ID_VTRASH_MAX_LABEL,
    )?;
    let max_mb = edit(
        number_text(file_operations.virtual_trash_max_mb),
        MAX_EDIT,
        ID_VTRASH_MAX_EDIT,
    )?;
    label(
        crate::fl!(
            "settings-virtual-trash-max-description",
            default = DEFAULT_VIRTUAL_TRASH_MAX_MB.to_string(),
            max = MAX_VIRTUAL_TRASH_MAX_MB.to_string()
        ),
        MAX_DESC,
        ID_VTRASH_MAX_DESC,
    )?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(VirtualTrashPanel {
        container: parent,
        days,
        max_mb,
    }))
}

impl SettingsPanel for VirtualTrashPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。他のキーは触らない。
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        file_operations.virtual_trash_days = clamp_days(read_number(self.days, u32::MAX));
        file_operations.virtual_trash_max_mb = clamp_max_mb(read_number(self.max_mb, u64::MAX));
        config.file_operations = Some(file_operations);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        unsafe {
            for (id, r) in [
                (ID_VTRASH_DESC, DESC),
                (ID_VTRASH_DAYS_LABEL, DAYS_LABEL),
                (ID_VTRASH_DAYS_EDIT, DAYS_EDIT),
                (ID_VTRASH_DAYS_DESC, DAYS_DESC),
                (ID_VTRASH_MAX_LABEL, MAX_LABEL),
                (ID_VTRASH_MAX_EDIT, MAX_EDIT),
                (ID_VTRASH_MAX_DESC, MAX_DESC),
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
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::FileOperationsConfig;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowTextW;

    fn with_days(days: Option<u32>) -> Config {
        Config {
            file_operations: Some(FileOperationsConfig {
                virtual_trash_days: days,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn with_mb(mb: Option<u64>) -> Config {
        Config {
            file_operations: Some(FileOperationsConfig {
                virtual_trash_max_mb: mb,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// 空欄は「キーを書かない」＝既定 7 日。`0` は**書く**——「使わない」は既定とは別の選択
    /// なので、同じ `None` へ畳むと利用者が選べなくなる。
    #[test]
    fn an_empty_field_is_absent_but_zero_days_is_saved() {
        assert_eq!(clamp_days(None), None);
        assert_eq!(clamp_days(Some(0)), Some(0));
        assert_eq!(with_days(clamp_days(None)).virtual_trash_days(), 7);
        assert_eq!(with_days(clamp_days(Some(0))).virtual_trash_days(), 0);
    }

    /// 保存値を読み側（`AppConfig::virtual_trash_*`）で解釈した結果が、打った値をそのまま
    /// 解釈した結果と一致し、保存値自体が範囲内であること。ずれると設定ファイルを見ても
    /// 挙動が説明できない。
    #[test]
    fn the_saved_value_resolves_like_the_typed_one() {
        for v in [0u32, 1, 7, 3650, 3651, u32::MAX] {
            let saved = clamp_days(Some(v)).unwrap();
            assert!(saved <= MAX_VIRTUAL_TRASH_DAYS, "days {v} -> {saved}");
            assert_eq!(
                with_days(Some(saved)).virtual_trash_days(),
                with_days(Some(v)).virtual_trash_days(),
                "days {v}"
            );
        }
        for v in [0u64, 1, 1024, 1_048_576, 1_048_577, u64::MAX] {
            let saved = clamp_max_mb(Some(v)).unwrap();
            assert!(
                (1..=MAX_VIRTUAL_TRASH_MAX_MB).contains(&saved),
                "mb {v} -> {saved}"
            );
            assert_eq!(
                with_mb(Some(saved)).virtual_trash_max_bytes(),
                with_mb(Some(v)).virtual_trash_max_bytes(),
                "mb {v}"
            );
        }
    }

    /// 初期表示は保存値そのまま。空欄と `0` を見分けられないと、開いて閉じるだけで
    /// 「使わない」が既定へ戻る。
    #[test]
    fn the_field_shows_the_saved_value_verbatim() {
        assert_eq!(number_text::<u32>(None), "");
        assert_eq!(number_text(Some(0u32)), "0");
        assert_eq!(number_text(Some(3650u32)), "3650");
        assert_eq!(number_text(Some(1_048_576u64)), "1048576");
    }

    /// 自分の 2 キーだけを書き、他のキーを残す。数字だけの桁あふれは上限へ飽和する。
    #[test]
    fn write_to_config_touches_only_its_own_keys() {
        let host = PanelHost::visible();
        let mut config = Config {
            file_operations: Some(FileOperationsConfig {
                copy_acl: Some("preserve".to_string()),
                virtual_trash_days: Some(0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let panel = create(host.container(), HFONT::default(), 96, &config)
            .expect("仮想ごみ箱のパネルを作れない");

        let days = host.control(ID_VTRASH_DAYS_EDIT);
        let max = host.control(ID_VTRASH_MAX_EDIT);
        assert_eq!(read_edit(days), "0");
        assert_eq!(read_edit(max), "");

        unsafe {
            let _ = SetWindowTextW(days, w!("30"));
            let _ = SetWindowTextW(max, w!("99999999999999999999"));
        }
        panel.write_to_config(&mut config);

        let saved = config.file_operations.expect("file_operations が消えた");
        assert_eq!(saved.virtual_trash_days, Some(30));
        assert_eq!(saved.virtual_trash_max_mb, Some(MAX_VIRTUAL_TRASH_MAX_MB));
        assert_eq!(saved.copy_acl.as_deref(), Some("preserve"));
    }

    /// 数字だけの桁あふれは飽和値、数字以外を含む入力と空欄は `None`。桁あふれを `None` へ
    /// 倒すと、上限を 1 桁超えて打っただけで黙って既定（7 日）に戻る。
    #[test]
    fn digit_overflow_saturates_instead_of_falling_back_to_the_default() {
        assert_eq!(parse_number("", u32::MAX), None);
        assert_eq!(parse_number("12a", u32::MAX), None);
        assert_eq!(parse_number("30", u32::MAX), Some(30));
        assert_eq!(parse_number("42949672950", u32::MAX), Some(u32::MAX));
        assert_eq!(
            clamp_days(parse_number("42949672950", u32::MAX)),
            Some(MAX_VIRTUAL_TRASH_DAYS)
        );
        assert_eq!(
            clamp_max_mb(parse_number("99999999999999999999", u64::MAX)),
            Some(MAX_VIRTUAL_TRASH_MAX_MB)
        );
    }
}
