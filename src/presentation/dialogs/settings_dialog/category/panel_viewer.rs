//! 「一般 > ビューア」パネル（#855）。`V` で開く閲覧専用アプリを登録する。
//!
//! 保持するのは実行ファイルのパスではなく**コマンドラインの前置き**。引数付きの登録
//! （`"C:\…\notepad++.exe" -multiInst`）をそのまま通すためで、対象ファイルのパスは起動時に
//! 末尾へ追加される（[`viewer_launch`](crate::infrastructure::viewer_launch)）。

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, GetWindowTextLengthW, GetWindowTextW, SetWindowTextW, WINDOW_STYLE, WS_BORDER,
    WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（900 番台はクラウドが使用中）。
// 各コントロールは自パネルのコンテナの子なので `GetDlgItem` は帯が重なっても引けるが、
// **`WM_COMMAND` をダイアログ本体へ転送するパネル**では id がダイアログ全体で一意でないと、
// `DialogState::on_command` のパネル走査が別パネルの id を掴みうる。
pub const ID_VIEWER_DESC_LABEL: i32 = 1000;
pub const ID_VIEWER_COMMAND_LABEL: i32 = 1001;
pub const ID_VIEWER_COMMAND_EDIT: i32 = 1002;
pub const ID_VIEWER_BTN_BROWSE: i32 = 1003;

const DESC: (i32, i32, i32, i32) = (16, 12, 460, 56);
const LABEL: (i32, i32, i32, i32) = (16, 80, 200, 20);
const EDIT: (i32, i32, i32, i32) = (16, 104, 356, 24);
// 入力欄の右隣。16 + 356 + 8 = 380（右端は入力欄と揃えて 476）。
const BROWSE: (i32, i32, i32, i32) = (380, 104, 96, 24);

const ALL_IDS: [i32; 4] = [
    ID_VIEWER_DESC_LABEL,
    ID_VIEWER_COMMAND_LABEL,
    ID_VIEWER_COMMAND_EDIT,
    ID_VIEWER_BTN_BROWSE,
];

/// ビューアカテゴリのパネル。
pub struct ViewerPanel {
    container: HWND,
    command: HWND,
}

/// ビューアパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let command_init = config.viewer_command().unwrap_or_default().to_string();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-viewer-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_VIEWER_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-viewer-command-label"))
        .rect(LABEL.0, LABEL.1, LABEL.2, LABEL.3)
        .id(ID_VIEWER_COMMAND_LABEL)
        .build()?;

    let command = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&command_init)
        // ES_AUTOHSCROLL: 長いパス + 引数を横スクロールで入力・表示できるようにする。
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(EDIT.0, EDIT.1, EDIT.2, EDIT.3)
        .id(ID_VIEWER_COMMAND_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-viewer-browse"))
        .rect(BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3)
        .id(ID_VIEWER_BTN_BROWSE)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(ViewerPanel {
        container: parent,
        command,
    }))
}

impl SettingsPanel for ViewerPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // 空欄も `Some("")` として書き出す。`None` へ畳むと serde の
        // `skip_serializing_if` でキーごと消え、**旧 config の値が残ったまま**になる
        // （「登録を消したのに V でまだ開く」）。未登録の判定は
        // `AppConfig::viewer_command` が空白トリムで一元的に行う。
        let mut viewer = config.viewer.clone().unwrap_or_default();
        viewer.command = Some(read_edit(self.command));
        config.viewer = Some(viewer);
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
                (ID_VIEWER_DESC_LABEL, DESC),
                (ID_VIEWER_COMMAND_LABEL, LABEL),
                (ID_VIEWER_BTN_BROWSE, BROWSE),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.command, EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32) -> bool {
        if id != ID_VIEWER_BTN_BROWSE {
            return false;
        }
        if let Some(path) = browse_viewer_executable(window) {
            let text: Vec<u16> = quote_if_needed(&path)
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = SetWindowTextW(self.command, windows::core::PCWSTR(text.as_ptr()));
            }
        }
        true
    }
}

/// 「参照…」で選んだパスを入力欄へ差し込む形にする。
///
/// 前置きは起動時に**そのまま**コマンドラインの先頭へ置かれる（引数付きの登録を通すため）
/// ので、空白を含むパスは引用符で囲んでおかないと実行ファイル名が途中で切れる。既に引用済み
/// のものを二重に囲まないよう、`"` で始まる値はそのまま返す。
fn quote_if_needed(path: &str) -> String {
    if path.starts_with('"') || !path.contains(' ') {
        path.to_string()
    } else {
        format!("\"{path}\"")
    }
}

/// ビューアの実行ファイルを選ぶファイルオープンダイアログ。キャンセルは `None`。
fn browse_viewer_executable(parent: HWND) -> Option<String> {
    use windows::Win32::Foundation::S_OK;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};

    // フィルターの表示名は i18n、パターンはリテラル。`SetFileTypes` は文字列を借用するだけ
    // なので、`Show` を抜けるまで生存させる必要がある（先に落ちると表示が壊れる）。
    let exe_label: Vec<u16> = crate::fl!("settings-viewer-browse-filter-exe")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let all_label: Vec<u16> = crate::fl!("settings-viewer-browse-filter-all")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = crate::fl!("settings-viewer-browse-title")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let filters = [
            // 載せるのは `CreateProcessW` が契約として実行を保証する実行イメージだけ
            // （`.bat` / `.cmd` を含めない理由は `viewer_launch` のモジュールドキュメント）。
            COMDLG_FILTERSPEC {
                pszName: windows::core::PCWSTR(exe_label.as_ptr()),
                pszSpec: w!("*.exe;*.com"),
            },
            COMDLG_FILTERSPEC {
                pszName: windows::core::PCWSTR(all_label.as_ptr()),
                pszSpec: w!("*.*"),
            },
        ];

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

/// エディットのテキストを前後の空白を落として読み取る。空欄は空文字列。
///
/// 間の空白は引数の区切りなので残す。空欄を `None` ではなく空文字列で返すのは、
/// 呼び出し側が「消した」ことを config へ明示的に書き出せるようにするため。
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
    use crate::domain::config::ViewerConfig;

    /// 「参照…」で選んだパスは、必要なときだけ引用符で囲む。
    ///
    /// 囲まないと空白を含むパスの実行ファイル名が途中で切れ、二重に囲むと今度は
    /// `""C:\…""` になって解決できない。既に囲まれている値はそのまま返す。
    #[test]
    fn browsed_paths_are_quoted_only_when_needed() {
        // (説明, 選んだ値, 入力欄へ入る値)
        let cases = [
            (
                "空白を含むパスは囲む",
                r"C:\Program Files\Viewer\viewer.exe",
                r#""C:\Program Files\Viewer\viewer.exe""#,
            ),
            (
                "空白が無ければそのまま",
                r"C:\tools\viewer.exe",
                r"C:\tools\viewer.exe",
            ),
            (
                "既に囲まれていれば二重にしない",
                r#""C:\Program Files\Viewer\viewer.exe""#,
                r#""C:\Program Files\Viewer\viewer.exe""#,
            ),
        ];

        for (desc, picked, expected) in cases {
            assert_eq!(quote_if_needed(picked), expected, "{desc}");
        }
    }

    /// パネルが書き出す値は空欄でも `Some("")`。`None` にすると
    /// `skip_serializing_if = "Option::is_none"` でキーごと消え、旧 config の登録が
    /// 生き残る（＝設定で消したのに `V` でまだ開く）。
    #[test]
    fn cleared_command_is_written_as_empty_not_absent() {
        let mut config = Config {
            viewer: Some(ViewerConfig {
                command: Some("notepad.exe".to_string()),
            }),
            ..Default::default()
        };

        // 入力欄を空にした状態の書き出しを、コントロールを作らずに再現する。
        let mut viewer = config.viewer.clone().unwrap_or_default();
        viewer.command = Some(String::new());
        config.viewer = Some(viewer);

        assert_eq!(config.viewer.as_ref().unwrap().command.as_deref(), Some(""));
        assert_eq!(
            config.viewer_command(),
            None,
            "空文字列は未登録として解決されるべき"
        );
    }
}
