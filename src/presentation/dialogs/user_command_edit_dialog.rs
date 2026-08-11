//! ユーザー定義外部コマンド 1 件の追加・編集ダイアログ（#867）。
//!
//! 設定ダイアログの「ユーザーコマンド」パネル（[`panel_user_commands`]）から開く。編集する
//! のは 5 つの値——表示名・エイリアス（#1344）・実行ファイル・引数テンプレート・
//! 作業ディレクトリ。
//!
//! 使えるマクロの一覧は [`CommandMacro::ALL`] から組み立てる。ここに手で書き写すと、
//! マクロを足したときにダイアログの説明だけが古いまま残る（利用者にとっては「効かない
//! マクロが書いてある」状態になる）。
//!
//! [`panel_user_commands`]: crate::presentation::dialogs::settings_dialog::category::panel_user_commands

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW,
    SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::UserCommandConfig;
use crate::domain::user_command::CommandMacro;
use crate::presentation::command_registry::user_entries;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;

const ID_NAME_LABEL: i32 = 101;
const ID_NAME_EDIT: i32 = 102;
const ID_ALIAS_LABEL: i32 = 111;
const ID_ALIAS_EDIT: i32 = 112;
const ID_PROGRAM_LABEL: i32 = 103;
const ID_PROGRAM_EDIT: i32 = 104;
const ID_PROGRAM_BROWSE: i32 = 105;
const ID_ARGS_LABEL: i32 = 106;
const ID_ARGS_EDIT: i32 = 107;
const ID_WORKDIR_LABEL: i32 = 108;
const ID_WORKDIR_EDIT: i32 = 109;
const ID_MACRO_LEGEND: i32 = 110;
const ID_OK_BTN: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

/// 引数テンプレートとマクロ凡例を並べるので、標準の 400 では狭い。
const DIALOG_WIDTH: i32 = 480;
const MARGIN: i32 = 20;
const FIELD_X: i32 = MARGIN;
const FIELD_W: i32 = DIALOG_WIDTH - MARGIN * 2;
const EDIT_H: i32 = 22;
const LABEL_H: i32 = 18;
const LABEL_EDIT_GAP: i32 = 4;
const FIELD_GAP: i32 = 12;
const BROWSE_W: i32 = 88;
/// 実行ファイル欄だけは右隣に「参照…」ボタンを置くぶん狭い。
const PROGRAM_EDIT_W: i32 = FIELD_W - BROWSE_W - 8;

const NAME_LABEL_Y: i32 = 12;
const NAME_EDIT_Y: i32 = NAME_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const ALIAS_LABEL_Y: i32 = NAME_EDIT_Y + EDIT_H + FIELD_GAP;
const ALIAS_EDIT_Y: i32 = ALIAS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const PROGRAM_LABEL_Y: i32 = ALIAS_EDIT_Y + EDIT_H + FIELD_GAP;
const PROGRAM_EDIT_Y: i32 = PROGRAM_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const ARGS_LABEL_Y: i32 = PROGRAM_EDIT_Y + EDIT_H + FIELD_GAP;
const ARGS_EDIT_Y: i32 = ARGS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const WORKDIR_LABEL_Y: i32 = ARGS_EDIT_Y + EDIT_H + FIELD_GAP;
const WORKDIR_EDIT_Y: i32 = WORKDIR_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const LEGEND_Y: i32 = WORKDIR_EDIT_Y + EDIT_H + FIELD_GAP;
/// 凡例は「見出し 1 行 + マクロ 1 行ずつ」。行数から高さを出すので、マクロを足しても
/// 切れない（定数で持つと足した分だけ静かに隠れる）。
///
/// 行の高さは**実測**（ダイアログフォントで 144dpi 実測 30px ＝ 96dpi 換算 20px）。
/// ラベル 1 行分の [`LABEL_H`] を流用して 16〜18 に置くと、最後の 1 行が枠の下へ落ちて
/// 静かに切れる——実際 16 では `$O` の行が出なかった（#867 の実機検証で発見）。
const LEGEND_LINE_H: i32 = 20;
const LEGEND_H: i32 = LEGEND_LINE_H * (CommandMacro::ALL.len() as i32 + 1);
const BUTTON_Y: i32 = LEGEND_Y + LEGEND_H + FIELD_GAP + BUTTON_AREA_TOP_MARGIN;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

const ALL_CONTROL_IDS: [i32; 14] = [
    ID_NAME_LABEL,
    ID_NAME_EDIT,
    ID_ALIAS_LABEL,
    ID_ALIAS_EDIT,
    ID_PROGRAM_LABEL,
    ID_PROGRAM_EDIT,
    ID_PROGRAM_BROWSE,
    ID_ARGS_LABEL,
    ID_ARGS_EDIT,
    ID_WORKDIR_LABEL,
    ID_WORKDIR_EDIT,
    ID_MACRO_LEGEND,
    ID_OK_BTN,
    ID_CANCEL_BTN,
];

/// (id, x, y, w, h) の 96 DPI 基準レイアウト。生成と DPI 変更時の再配置で共有する
/// （別々に書くと、片方だけ直して「DPI を変えるとレイアウトが崩れる」になる）。
const FIELD_LAYOUT: &[(i32, i32, i32, i32, i32)] = &[
    (ID_NAME_LABEL, FIELD_X, NAME_LABEL_Y, FIELD_W, LABEL_H),
    (ID_NAME_EDIT, FIELD_X, NAME_EDIT_Y, FIELD_W, EDIT_H),
    (ID_ALIAS_LABEL, FIELD_X, ALIAS_LABEL_Y, FIELD_W, LABEL_H),
    (ID_ALIAS_EDIT, FIELD_X, ALIAS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_PROGRAM_LABEL, FIELD_X, PROGRAM_LABEL_Y, FIELD_W, LABEL_H),
    (
        ID_PROGRAM_EDIT,
        FIELD_X,
        PROGRAM_EDIT_Y,
        PROGRAM_EDIT_W,
        EDIT_H,
    ),
    (
        ID_PROGRAM_BROWSE,
        FIELD_X + PROGRAM_EDIT_W + 8,
        PROGRAM_EDIT_Y,
        BROWSE_W,
        EDIT_H,
    ),
    (ID_ARGS_LABEL, FIELD_X, ARGS_LABEL_Y, FIELD_W, LABEL_H),
    (ID_ARGS_EDIT, FIELD_X, ARGS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_WORKDIR_LABEL, FIELD_X, WORKDIR_LABEL_Y, FIELD_W, LABEL_H),
    (ID_WORKDIR_EDIT, FIELD_X, WORKDIR_EDIT_Y, FIELD_W, EDIT_H),
    (ID_MACRO_LEGEND, FIELD_X, LEGEND_Y, FIELD_W, LEGEND_H),
];

/// 使えるマクロの一覧（1 行 1 マクロ）。[`CommandMacro::ALL`] から組み立てる。
fn macro_legend() -> String {
    let mut legend = crate::fl!("user-command-edit-macro-legend");
    for command_macro in CommandMacro::ALL {
        legend.push_str("\r\n");
        legend.push_str(command_macro.spelling());
        legend.push_str(" — ");
        legend.push_str(&crate::infrastructure::i18n::tr(
            command_macro.description_key(),
        ));
    }
    legend
}

struct DialogState {
    result: Option<UserCommandConfig>,
    initial: UserCommandConfig,
    /// 編集前の**全**登録（#1344）。エイリアスの検証で「保存したらこうなる」を組むのに使う。
    ///
    /// 他の行のエイリアスだけを集めた形では足りない——実行できない行を数えてしまうし、
    /// 重複の先頭を編集したときに自分が負ける（[`user_entries::validate_in_context`] の
    /// ドキュメント参照）。
    siblings: Vec<UserCommandConfig>,
    /// 編集中の行の位置。追加なら `None`。
    editing: Option<usize>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL が無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（#985）。
        // 長いパスと引数を扱うのでどの欄にも要る。
        let edit_style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32);

        for &(ctrl_id, x, y, w, h) in FIELD_LAYOUT {
            let text = match ctrl_id {
                ID_NAME_LABEL => crate::fl!("user-command-edit-label-name"),
                ID_ALIAS_LABEL => crate::fl!("user-command-edit-label-alias"),
                ID_PROGRAM_LABEL => crate::fl!("user-command-edit-label-program"),
                ID_PROGRAM_BROWSE => crate::fl!("settings-viewer-browse"),
                ID_ARGS_LABEL => crate::fl!("user-command-edit-label-args"),
                ID_WORKDIR_LABEL => crate::fl!("user-command-edit-label-workdir"),
                ID_MACRO_LEGEND => macro_legend(),
                _ => String::new(),
            };
            let mut builder = ControlBuilder::new(window, dpi)
                .text(&text)
                .rect(x, y, w, h)
                .id(ctrl_id);
            builder = match ctrl_id {
                ID_NAME_EDIT | ID_ALIAS_EDIT | ID_PROGRAM_EDIT | ID_ARGS_EDIT | ID_WORKDIR_EDIT => {
                    builder
                        .class(w!("EDIT"))
                        .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                        .style(edit_style)
                }
                ID_PROGRAM_BROWSE => builder
                    .class(w!("BUTTON"))
                    .style(WS_CHILD | WS_VISIBLE | WS_TABSTOP),
                _ => builder,
            };
            builder.build()?;
        }

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-ok"))
            .style(WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(btn_xs[0], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_OK_BTN)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            .style(WS_CHILD | WS_VISIBLE | WS_TABSTOP)
            .rect_raw(btn_xs[1], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CANCEL_BTN)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);
        Ok(())
    }

    fn set_text(window: HWND, ctrl_id: i32, text: &str) {
        let encoded: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(encoded.as_ptr()));
            }
        }
    }

    fn get_text(window: HWND, ctrl_id: i32) -> String {
        unsafe {
            let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
                return String::new();
            };
            let len = GetWindowTextLengthW(ctrl);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            GetWindowTextW(ctrl, &mut buf);
            String::from_utf16_lossy(&buf[..len as usize])
        }
    }

    /// 入力を検証して 1 件の登録へまとめる。表示名と実行ファイルは必須。
    ///
    /// 必須欄が空のまま通すと、その登録はランチャーに出てこない（`user_commands()` が落とす）
    /// ——「保存したのに出ない」を作らないよう、ここで理由を示して止める。
    ///
    /// エイリアス（#1344）は省略可だが、書いたなら**使える形か**をここで確かめる。語形が
    /// 規約外・内蔵コマンドと衝突・他の登録と重複・帯の上限超えのいずれかなら
    /// `user_entries::resolve` が黙って落とすので、保存できてしまうと「パレットにもキーにも
    /// 出てこない」理由が画面から分からない。判定は候補を差し込んだ全体を `resolve` へ通す
    /// [`user_entries::validate_in_context`] に任せる（自前で組み立て直すと実効列とずれる）。
    fn validate_and_collect(&self, window: HWND) -> Option<UserCommandConfig> {
        let name = Self::get_text(window, ID_NAME_EDIT).trim().to_string();
        let program = Self::get_text(window, ID_PROGRAM_EDIT).trim().to_string();

        for (value, ctrl_id) in [(&name, ID_NAME_EDIT), (&program, ID_PROGRAM_EDIT)] {
            if value.is_empty() {
                self.reject(
                    window,
                    ctrl_id,
                    &crate::fl!("user-command-edit-error-required"),
                );
                return None;
            }
        }

        // 引数は「間の空白が区切り」なので前後だけ落とす。空欄は `None` にして
        // config へ書かない（既定と同じ意味なので、無い状態を保つ）。
        let alias = Self::get_text(window, ID_ALIAS_EDIT).trim().to_string();
        let args = Self::get_text(window, ID_ARGS_EDIT).trim().to_string();
        let working_dir = Self::get_text(window, ID_WORKDIR_EDIT).trim().to_string();

        let candidate = UserCommandConfig {
            name: Some(name),
            alias: (!alias.is_empty()).then_some(alias),
            program: Some(program),
            args: (!args.is_empty()).then_some(args),
            working_dir: (!working_dir.is_empty()).then_some(working_dir),
        };

        if let Some(problem) =
            user_entries::validate_in_context(&self.siblings, self.editing, &candidate)
        {
            self.reject(
                window,
                ID_ALIAS_EDIT,
                &crate::infrastructure::i18n::tr(problem.message_key()),
            );
            return None;
        }
        Some(candidate)
    }

    /// 入力を拒み、理由を出して当該の欄へフォーカスを戻す。
    fn reject(&self, window: HWND, ctrl_id: i32, message: &str) {
        DialogHelper::show_error_message(
            window,
            &crate::fl!("user-command-edit-title-edit"),
            message,
        );
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("UserCommandEditDialog: failed to create controls: {e}");
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        let initial = self.initial.clone();
        Self::set_text(window, ID_NAME_EDIT, initial.name.as_deref().unwrap_or(""));
        Self::set_text(
            window,
            ID_ALIAS_EDIT,
            initial.alias.as_deref().unwrap_or(""),
        );
        Self::set_text(
            window,
            ID_PROGRAM_EDIT,
            initial.program.as_deref().unwrap_or(""),
        );
        Self::set_text(window, ID_ARGS_EDIT, initial.args.as_deref().unwrap_or(""));
        Self::set_text(
            window,
            ID_WORKDIR_EDIT,
            initial.working_dir.as_deref().unwrap_or(""),
        );
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_NAME_EDIT) {
                let _ = SetFocus(Some(ctrl));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        match id {
            ID_OK_BTN => {
                if let Some(result) = self.validate_and_collect(window) {
                    self.result = Some(result);
                    DialogHelper::restore_parent_and_close(window);
                }
            }
            ID_CANCEL_BTN => DialogHelper::restore_parent_and_close(window),
            ID_PROGRAM_BROWSE => {
                if let Some(path) = browse_executable(window) {
                    // 引用は起動側（`user_command_launch`）が行うので、選んだパスは
                    // そのまま入れる（ここで囲むと二重引用になる）。
                    Self::set_text(window, ID_PROGRAM_EDIT, &path);
                }
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );

            for &(ctrl_id, x, y, w, h) in FIELD_LAYOUT {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, new_dpi),
                        s(y, new_dpi),
                        s(w, new_dpi),
                        s(h, new_dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }

            let btn_xs =
                DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, new_dpi), 2, new_dpi);
            for (ctrl_id, x) in [(ID_OK_BTN, btn_xs[0]), (ID_CANCEL_BTN, btn_xs[1])] {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, new_dpi),
                        s(96, new_dpi),
                        s(30, new_dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }
}

/// 実行ファイルを選ぶファイルオープンダイアログ。キャンセルは `None`。
///
/// フィルターに `.bat` / `.cmd` を載せないのはビューア（#855）と同じ理由——`CreateProcessW`
/// が実行を契約として保証するのは実行イメージだけで、バッチが `lpApplicationName = None`
/// 経由で動くのは文書化されていないフォールバックにすぎない。手で書くこと自体は妨げない。
fn browse_executable(parent: HWND) -> Option<String> {
    use windows::Win32::Foundation::S_OK;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};

    // `SetFileTypes` は文字列を借用するだけなので、`Show` を抜けるまで生存させる。
    let exe_label: Vec<u16> = crate::fl!("settings-viewer-browse-filter-exe")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let all_label: Vec<u16> = crate::fl!("settings-viewer-browse-filter-all")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = crate::fl!("user-command-edit-browse-title")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let filters = [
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

pub struct UserCommandEditDialog;

impl UserCommandEditDialog {
    /// 1 件の登録を追加・編集するモーダルダイアログを表示する。
    ///
    /// `initial` が `Some` なら編集モード（値を初期表示）。OK なら入力内容、キャンセルなら
    /// `None` を返す。
    /// `siblings` には**編集前の全登録**を、`editing` には編集中の行の位置（追加なら `None`）
    /// を渡す（#1344）。エイリアスの検証で「保存したらこうなる」を組むのに使う。
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial: Option<&UserCommandConfig>,
        siblings: Vec<UserCommandConfig>,
        editing: Option<usize>,
    ) -> Option<UserCommandConfig> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let title = if initial.is_some() {
            crate::fl!("user-command-edit-title-edit")
        } else {
            crate::fl!("user-command-edit-title-add")
        };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            initial: initial.cloned().unwrap_or_default(),
            siblings,
            editing,
            h_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerUserCommandEditDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                DialogHelper::run_modal_loop(parent, hwnd);
                let state = unsafe { Rc::from_raw(state_ptr) };
                state.borrow_mut().result.take()
            }
            Err(e) => {
                log::error!("UserCommandEditDialog: failed to create window: {e}");
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 凡例はマクロ表から組み立てる（手書きの写しを置かない）。
    ///
    /// マクロを足したときにここが追随しないと、「効かないマクロが説明に載っている」あるいは
    /// 「使えるのに説明に無い」状態になる。行数と綴りの両方を見る。
    #[test]
    fn the_legend_lists_every_macro() {
        static INIT_I18N: std::sync::Once = std::sync::Once::new();
        INIT_I18N.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });

        let legend = macro_legend();
        for command_macro in CommandMacro::ALL {
            assert!(
                legend.contains(command_macro.spelling()),
                "{} が凡例に無い: {legend}",
                command_macro.spelling()
            );
            let description = crate::infrastructure::i18n::tr(command_macro.description_key());
            assert_ne!(
                description,
                command_macro.description_key(),
                "{} の説明が i18n に無い（キーがそのまま返っている）",
                command_macro.spelling()
            );
            assert!(legend.contains(&description), "{description} が凡例に無い");
        }
        assert_eq!(
            legend.lines().count(),
            CommandMacro::ALL.len() + 1,
            "見出し 1 行 + マクロ 1 行ずつ"
        );
    }

    /// 凡例の高さは行数から出す（マクロを足すと自動で伸びる）。
    ///
    /// 定数で持つと、足したマクロの行が枠の外に落ちて**静かに見えなくなる**。
    ///
    /// **1 行あたりの高さが足りているかはここでは分からない**（実フォントの行送りに依存する）。
    /// [`LEGEND_LINE_H`] が 16 だったときこのテストは緑のまま `$O` の行が切れていた——
    /// そちらは実機の描画でしか確かめられない（#867 の検証で実測して 20 にした）。
    #[test]
    fn the_legend_area_grows_with_the_macro_count() {
        assert_eq!(
            LEGEND_H,
            LEGEND_LINE_H * (CommandMacro::ALL.len() as i32 + 1)
        );
        const { assert!(BUTTON_Y > LEGEND_Y + LEGEND_H, "ボタンが凡例に重なっている") };
        const {
            assert!(
                DIALOG_CLIENT_HEIGHT > BUTTON_Y + 30,
                "ボタンがダイアログの外に出ている"
            )
        };
    }
}
