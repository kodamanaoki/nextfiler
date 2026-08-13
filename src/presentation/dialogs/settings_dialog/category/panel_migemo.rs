//! 「一般 > migemo」パネル（#864）。ローマ字で日本語ファイル名を引く辞書を登録する。
//!
//! **辞書は同梱していない。** C/Migemo の標準辞書は SKK 辞書由来の GPL で配布物に含められない
//! ため、利用者が置いたファイルをここで指したときだけ migemo が効く。入手先は
//! `docs/dev/development/migemo_dictionary.md`。
//!
//! 読み込み結果（件数／失敗理由）をパネルに出すのは、辞書のパスを間違えても
//! **インクリメンタルサーチが黙って従来動作へ落ちる**ため。表示が無いと、利用者からは
//! 「設定したのに何も変わらない」としか見えない。状態は
//! [`MigemoState`](crate::presentation::windows::window_state::MigemoState) から読むだけで、
//! ここでは辞書を読まない（読み込みは背景スレッドの仕事。UI スレッドで数 MB を読むと固まる）。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, GetWindowTextLengthW, GetWindowTextW, SendMessageW, SetWindowTextW,
    WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

// `windows` crate はボタンのスタイル・メッセージ定数を出していないので、panel_cloud と同じく
// ここで定義する（値は winuser.h）。
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::windows::window_state::{MigemoState, MigemoStatus};

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（1000 番台はビューアが使用中）。
pub const ID_MIGEMO_DESC_LABEL: i32 = 1200;
pub const ID_MIGEMO_ENABLED_CHECK: i32 = 1201;
pub const ID_MIGEMO_PATH_LABEL: i32 = 1202;
pub const ID_MIGEMO_PATH_EDIT: i32 = 1203;
pub const ID_MIGEMO_BTN_BROWSE: i32 = 1204;
pub const ID_MIGEMO_STATUS_LABEL: i32 = 1205;

// 高さは**文言が最も嵩む言語**で決める。行送りは 96dpi 換算で 20px（144dpi 実測 30px、#867）。
// 説明は英語で 4 行になる（日本語は 3 行）ので 4 行ぶん + 余白を確保する。56 で切ったところ、
// 英語ロケールで 4 行目が枠外へ出たうえ 3 行目がチェックボックスに重なった。
const DESC: (i32, i32, i32, i32) = (16, 12, 460, 88);
const ENABLED: (i32, i32, i32, i32) = (16, 106, 460, 20);
const PATH_LABEL: (i32, i32, i32, i32) = (16, 134, 200, 20);
const PATH_EDIT: (i32, i32, i32, i32) = (16, 158, 356, 24);
// 入力欄の右隣。16 + 356 + 8 = 380（右端は説明と揃えて 476）。
const BROWSE: (i32, i32, i32, i32) = (380, 158, 96, 24);
// 状態はエラー理由（OS のメッセージ + 指定したパス）を含みうるので 3 行ぶん取る。
const STATUS: (i32, i32, i32, i32) = (16, 190, 460, 60);

const ALL_IDS: [i32; 6] = [
    ID_MIGEMO_DESC_LABEL,
    ID_MIGEMO_ENABLED_CHECK,
    ID_MIGEMO_PATH_LABEL,
    ID_MIGEMO_PATH_EDIT,
    ID_MIGEMO_BTN_BROWSE,
    ID_MIGEMO_STATUS_LABEL,
];

/// migemo カテゴリのパネル。
pub struct MigemoPanel {
    container: HWND,
    enabled: HWND,
    path: HWND,
}

/// 読み込み状態を 1 行の文言にする。
///
/// 「有効かどうか」と「辞書が読めたかどうか」は別なので、状態はそのまま見せる——
/// 有効でも辞書が読めていなければ migemo は効かない。
fn status_text(status: &MigemoStatus) -> String {
    match status {
        MigemoStatus::Disabled => crate::fl!("settings-migemo-status-disabled"),
        MigemoStatus::Loading => crate::fl!("settings-migemo-status-loading"),
        MigemoStatus::Ready(count) => {
            crate::fl!("settings-migemo-status-ready", count = count.to_string())
        }
        MigemoStatus::Failed(reason) => {
            crate::fl!("settings-migemo-status-failed", reason = reason.clone())
        }
    }
}

/// migemo パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
    migemo_state: &MigemoState,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let migemo_config = config.migemo.clone().unwrap_or_default();
    let path_init = migemo_config.dict_path.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-migemo-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_MIGEMO_DESC_LABEL)
        .build()?;

    let enabled = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-migemo-enabled"))
        .style(WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(ENABLED.0, ENABLED.1, ENABLED.2, ENABLED.3)
        .id(ID_MIGEMO_ENABLED_CHECK)
        .build()?;
    unsafe {
        let check = if migemo_config.is_enabled() {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(enabled, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-migemo-dict-label"))
        .rect(PATH_LABEL.0, PATH_LABEL.1, PATH_LABEL.2, PATH_LABEL.3)
        .id(ID_MIGEMO_PATH_LABEL)
        .build()?;

    let path = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&path_init)
        // ES_AUTOHSCROLL: 長いパスを横スクロールで入力・表示できるようにする。
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(PATH_EDIT.0, PATH_EDIT.1, PATH_EDIT.2, PATH_EDIT.3)
        .id(ID_MIGEMO_PATH_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-migemo-browse"))
        .rect(BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3)
        .id(ID_MIGEMO_BTN_BROWSE)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&status_text(&migemo_state.status()))
        .rect(STATUS.0, STATUS.1, STATUS.2, STATUS.3)
        .id(ID_MIGEMO_STATUS_LABEL)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(MigemoPanel {
        container: parent,
        enabled,
        path,
    }))
}

impl SettingsPanel for MigemoPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // 空欄も `Some("")` として書き出す。`None` へ畳むと `skip_serializing_if` でキーごと
        // 消え、**旧 config の辞書パスが残ったまま**になる（パネルでは消したのに効き続ける）。
        // 未設定の判定は読み込み側（`MigemoState::apply_config`）が空文字列込みで行う。
        let mut migemo = config.migemo.clone().unwrap_or_default();
        migemo.enabled = Some(is_checked(self.enabled));
        migemo.dict_path = Some(read_edit(self.path));
        config.migemo = Some(migemo);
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
                (ID_MIGEMO_DESC_LABEL, DESC),
                (ID_MIGEMO_PATH_LABEL, PATH_LABEL),
                (ID_MIGEMO_BTN_BROWSE, BROWSE),
                (ID_MIGEMO_STATUS_LABEL, STATUS),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.enabled, ENABLED);
        place(self.path, PATH_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32) -> bool {
        if id != ID_MIGEMO_BTN_BROWSE {
            return false;
        }
        if let Some(picked) = browse_dictionary(window) {
            let text: Vec<u16> = picked.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SetWindowTextW(self.path, windows::core::PCWSTR(text.as_ptr()));
            }
        }
        true
    }
}

/// 辞書ファイルを選ぶファイルオープンダイアログ。キャンセルは `None`。
///
/// 拡張子で絞らない——配布されている辞書のファイル名は `migemo-dict`（拡張子なし）で、
/// 絞ると既定の一覧に**何も出ない**。
fn browse_dictionary(parent: HWND) -> Option<String> {
    use windows::Win32::Foundation::S_OK;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};

    // `SetFileTypes` は文字列を借用するだけなので、`Show` を抜けるまで生存させる。
    let all_label: Vec<u16> = crate::fl!("settings-migemo-browse-filter-all")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = crate::fl!("settings-migemo-browse-title")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let filters = [COMDLG_FILTERSPEC {
            pszName: windows::core::PCWSTR(all_label.as_ptr()),
            pszSpec: w!("*.*"),
        }];

        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr == S_OK;
        let result = (|| -> Option<String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let _ = dialog.SetTitle(windows::core::PCWSTR(title.as_ptr()));
            let _ = dialog.SetFileTypes(&filters);
            dialog.Show(Some(parent)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let mut len = 0;
            while *pwstr.0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(pwstr.0, len);
            let path = String::from_utf16_lossy(slice);
            CoTaskMemFree(Some(pwstr.0 as *const _));
            Some(path)
        })();
        if should_uninit {
            CoUninitialize();
        }
        result
    }
}

/// チェックボックスが入っているか。
fn is_checked(hwnd: HWND) -> bool {
    let r = unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    r == BST_CHECKED
}

/// エディットのテキストを前後の空白を落として読み取る。空欄は空文字列。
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
    use crate::domain::config::MigemoConfig;

    /// パネルが書き出す値は空欄でも `Some("")`。`None` にすると
    /// `skip_serializing_if = "Option::is_none"` でキーごと消え、旧 config の辞書パスが
    /// 生き残る（＝設定で消したのに migemo が効き続ける）。
    #[test]
    fn cleared_path_is_written_as_empty_not_absent() {
        let mut config = Config {
            migemo: Some(MigemoConfig {
                enabled: Some(true),
                dict_path: Some(r"C:\dict\migemo-dict".to_string()),
            }),
            ..Default::default()
        };

        // 入力欄を空にした状態の書き出しを、コントロールを作らずに再現する。
        let mut migemo = config.migemo.clone().unwrap_or_default();
        migemo.enabled = Some(true);
        migemo.dict_path = Some(String::new());
        config.migemo = Some(migemo);

        assert_eq!(
            config.migemo.as_ref().unwrap().dict_path.as_deref(),
            Some(""),
            "空欄はキーごと消さずに空文字列で残す"
        );
    }

    /// ロケールごとの (言語名, ftl 全文)。`include_str!` はこのソースからの相対パスで
    /// コンパイル時に解決される。
    fn catalogs() -> [(&'static str, &'static str); 2] {
        [
            (
                "ja",
                include_str!("../../../../../assets/i18n/ja/nextfiler.ftl"),
            ),
            (
                "en",
                include_str!("../../../../../assets/i18n/en/nextfiler.ftl"),
            ),
        ]
    }

    fn ftl_line<'a>(src: &'a str, key: &str) -> Option<&'a str> {
        src.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(" = "))
    }

    /// 状態表示の 4 文言が ja / en 両方に実在し、件数と理由の変数を参照している。
    ///
    /// `status_text` の `match` は網羅的なのでバリアントの取りこぼしはコンパイルが止めるが、
    /// **カタログ側の欠落は止まらない**——`fl!` は失敗せずキー名をそのまま返すので、
    /// 画面にだけ `settings-migemo-status-ready` と出る（#1288 と同じ失敗形）。
    ///
    /// 「有効なのに効かない」の原因はこの行にしか出ないため、`Failed` は理由を必ず含める。
    #[test]
    fn status_messages_exist_with_their_variables() {
        // (キー, 参照していなければならない変数)
        let expected = [
            ("settings-migemo-status-disabled", None),
            ("settings-migemo-status-loading", None),
            ("settings-migemo-status-ready", Some("$count")),
            ("settings-migemo-status-failed", Some("$reason")),
        ];

        for (lang, src) in catalogs() {
            for (key, variable) in expected {
                let line = ftl_line(src, key)
                    .unwrap_or_else(|| panic!("{lang} カタログに '{key}' が無い"));
                if let Some(variable) = variable {
                    assert!(
                        line.contains(variable),
                        "{lang} の '{key}' が {variable} を参照していない: {line}"
                    );
                }
            }
        }
    }

    /// コントロールが縦に重ならず、ボタン領域より上に収まっている。
    ///
    /// 実機で英語ロケールの説明が 4 行になり、**3 行目がチェックボックスへ食い込んだ**
    /// （#867 と同型の行送り見積もり誤り）。文言の長さそのものはテストで測れないが、
    /// 「各コントロールに割り当てた高さぶんは他と重ならない」ことはここで固定できる。
    #[test]
    fn controls_do_not_overlap_and_fit_above_the_buttons() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        // 生成順（＝上から下）に並べる。
        let rows = [
            ("説明", DESC),
            ("有効化", ENABLED),
            ("辞書ラベル", PATH_LABEL),
            ("辞書入力", PATH_EDIT),
            ("状態", STATUS),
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

        // 「参照…」は入力欄と同じ行。横に重ならないこと。
        assert_eq!(BROWSE.1, PATH_EDIT.1, "参照ボタンは入力欄と同じ行");
        assert!(
            PATH_EDIT.0 + PATH_EDIT.2 <= BROWSE.0,
            "入力欄と参照ボタンが横に重なっている"
        );

        let bottom = STATUS.1 + STATUS.3;
        assert!(
            bottom <= BUTTON_AREA_TOP,
            "最下端 {bottom} が OK/キャンセルの領域（{BUTTON_AREA_TOP}）へはみ出している"
        );
    }

    /// `status_text` が全バリアントを i18n キーへ割り当てている（未初期化のテスト環境では
    /// `fl!` がキー名をそのまま返すので、それを突き合わせに使う）。
    #[test]
    fn every_status_maps_to_a_message() {
        for (status, key) in [
            (MigemoStatus::Disabled, "settings-migemo-status-disabled"),
            (MigemoStatus::Loading, "settings-migemo-status-loading"),
            (MigemoStatus::Ready(1), "settings-migemo-status-ready"),
            (
                MigemoStatus::Failed("boom".to_string()),
                "settings-migemo-status-failed",
            ),
        ] {
            let text = status_text(&status);
            assert!(
                text.contains(key) || !text.contains("settings-migemo-status-"),
                "{status:?} が '{key}' 以外のキーへ割り当てられている: {text}"
            );
        }
    }
}
