//! 起動の振り分け 1 件の追加・編集ダイアログ（#1384 / #1358）。
//!
//! 設定ダイアログの「ビューアー」パネル（[`panel_viewer`]）と「開くアプリ」パネル
//! （[`panel_open`]）から開く。編集するのは 2 つの値——対象のファイル名パターンと、起動する
//! コマンドラインの前置き。
//!
//! **どちらから開いても文言は同じ**にしてある。ここは「この名前をこのアプリで開く」という
//! 1 行だけを扱い、それがどのコマンド（`V` か `X` か）の表なのかはパネル側の見出しが言う。
//! 文言をコマンドごとに分けると、同じ入力欄に別の規約があるかのように読める。
//!
//! 「参照…」で選んだパスの引用と入力欄の読み取りは
//! [`executable_prefix`](crate::presentation::dialogs::settings_dialog::category::executable_prefix)
//! を借りる。ここで自前の写しを持つと、**同じ書き方がフォールバックの欄では動くのに振り分けの
//! 行では動かない**という利用者に説明の付かない差が生まれる（#855 / #1490 と同じ規約）。
//!
//! [`panel_viewer`]: crate::presentation::dialogs::settings_dialog::category::panel_viewer
//! [`panel_open`]: crate::presentation::dialogs::settings_dialog::category::panel_open

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{EM_SCROLLCARET, EM_SETSEL};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_MULTILINE, ES_WANTRETURN, GetDlgItem, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::w;

use crate::domain::config::LaunchRuleConfig;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{BUTTON_AREA_TOP_MARGIN, LABEL_LINE_H};
use crate::presentation::dialogs::settings_dialog::category::executable_prefix::{
    browse_executable, quote_if_needed, read_edit,
};

const ID_PATTERNS_LABEL: i32 = 101;
const ID_PATTERNS_EDIT: i32 = 102;
const ID_COMMAND_LABEL: i32 = 103;
const ID_COMMAND_EDIT: i32 = 104;
const ID_COMMAND_BROWSE: i32 = 105;
const ID_HINT: i32 = 106;
const ID_OK_BTN: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

/// 前置きは「実行ファイルのパス + 引数」なので、標準の 400 では狭い。
const DIALOG_WIDTH: i32 = 480;
const MARGIN: i32 = 20;
const FIELD_X: i32 = MARGIN;
const FIELD_W: i32 = DIALOG_WIDTH - MARGIN * 2;
const EDIT_H: i32 = 22;
const LABEL_H: i32 = 18;
const LABEL_EDIT_GAP: i32 = 4;
const FIELD_GAP: i32 = 12;
const BROWSE_W: i32 = 88;
/// 前置きの欄だけは右隣に「参照…」ボタンを置くぶん狭い。
const COMMAND_EDIT_W: i32 = FIELD_W - BROWSE_W - 8;
/// 前置きの欄に見えている行数（#1919）。
///
/// 1 行に 1 つの前置きを書き、2 つ以上書くと開くときに選択メニューが出る。**1 行しか見えない
/// と「複数書ける」ことが画面から分からない**ので、既定で数行ぶんの高さを取る。
const COMMAND_EDIT_LINES: i32 = 4;
const COMMAND_EDIT_H: i32 = EDIT_H * COMMAND_EDIT_LINES;

const PATTERNS_LABEL_Y: i32 = 12;
const PATTERNS_EDIT_Y: i32 = PATTERNS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const COMMAND_LABEL_Y: i32 = PATTERNS_EDIT_Y + EDIT_H + FIELD_GAP;
const COMMAND_EDIT_Y: i32 = COMMAND_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const HINT_Y: i32 = COMMAND_EDIT_Y + COMMAND_EDIT_H + FIELD_GAP;
/// ヒントの論理行数。[`hint_text`] が `\r\n` で連結する本数と**同じ数**にする。
const HINT_LINES: i32 = 4;
/// 論理 1 行が折り返して占めうる最大の行数。
///
/// **明示的な改行の数を数えるだけでは足りない。** 1 本が [`FIELD_W`] に収まらなければ
/// 折り返して 2 行を占め、予約が足りなければ下端が枠の外へ静かに切れる（#867 の凡例は
/// 1 本が短かったので偶然成立していただけ）。実際に ja / en とも 2 行になる本があるので
/// 2 を取り、収まっていることは `the_hint_fits_the_reserved_height_in_both_languages` が
/// [`estimated_label_rows`] で縛る。
const HINT_MAX_ROWS_PER_LINE: i32 = 2;
const HINT_H: i32 = LABEL_LINE_H * HINT_LINES * HINT_MAX_ROWS_PER_LINE;
const BUTTON_Y: i32 = HINT_Y + HINT_H + FIELD_GAP + BUTTON_AREA_TOP_MARGIN;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

/// (id, x, y, w, h) の 96 DPI 基準レイアウト。生成と DPI 変更時の再配置で共有する
/// （別々に書くと、片方だけ直して「DPI を変えるとレイアウトが崩れる」になる）。
const FIELD_LAYOUT: &[(i32, i32, i32, i32, i32)] = &[
    (
        ID_PATTERNS_LABEL,
        FIELD_X,
        PATTERNS_LABEL_Y,
        FIELD_W,
        LABEL_H,
    ),
    (ID_PATTERNS_EDIT, FIELD_X, PATTERNS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_COMMAND_LABEL, FIELD_X, COMMAND_LABEL_Y, FIELD_W, LABEL_H),
    (
        ID_COMMAND_EDIT,
        FIELD_X,
        COMMAND_EDIT_Y,
        COMMAND_EDIT_W,
        COMMAND_EDIT_H,
    ),
    (
        ID_COMMAND_BROWSE,
        FIELD_X + COMMAND_EDIT_W + 8,
        COMMAND_EDIT_Y,
        BROWSE_W,
        EDIT_H,
    ),
    (ID_HINT, FIELD_X, HINT_Y, FIELD_W, HINT_H),
];

fn all_control_ids() -> Vec<i32> {
    FIELD_LAYOUT
        .iter()
        .map(|(id, ..)| *id)
        .chain([ID_OK_BTN, ID_CANCEL_BTN])
        .collect()
}

/// ヒントを構成する i18n キー（[`HINT_LINES`] 本）。
///
/// 読み方は即時フィルター（`/`）と同一なので、ここで独自の説明を書かず「同じ書き方」と
/// 伝える。高さの見積もりを縛るテストが同じ表を引けるよう、並びをここに置く。
const HINT_KEYS: [&str; HINT_LINES as usize] = [
    "launch-rule-edit-hint-example",
    "launch-rule-edit-hint-mask",
    "launch-rule-edit-hint-substring",
    "launch-rule-edit-hint-multiple",
];

/// パターンの書き方の説明（[`HINT_LINES`] 本を改行で連結）。
fn hint_text() -> String {
    HINT_KEYS
        .iter()
        .map(|key| crate::infrastructure::i18n::tr(key))
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// 前置きの欄のテキストを 1 行 1 件の並びへ割る（#1919）。空行と空白のみの行は落とす。
///
/// 読み方は自動更新の除外・アイコンの拡張子指定（`panel_watch` / `panel_icons`）と同じ規約に
/// 揃えてある——**複数行の欄は「1 行 1 件、空行は無視」**。ここだけ別の割り方にすると、同じ
/// 見た目の欄が場所によって違う意味を持つ。
fn commands_from_text(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// 振り分け 1 件を前置きの欄へ出す文字列にする（#1919）。[`commands_from_text`] の逆。
///
/// EDIT へ渡すので改行は `\r\n`。`\n` だけを渡すと 1 行に潰れて表示される。
fn text_from_commands(rule: &LaunchRuleConfig) -> String {
    rule.commands().join("\r\n")
}

/// 入力欄の 2 つの値から 1 件の振り分けを組む。組めなければ**足りない欄の id** を返す。
///
/// 両方の欄が必須。片方でも欠けたまま保存すると、その行は `AppConfig::viewer_rules()` が
/// 実行時に落とすので**振り分けが効かない**——「保存できたのに効かない」を作らないよう、
/// ここで止めて理由を出す。前置きの欄は**使える行が 1 つも無ければ**空欄と同じ扱い。
///
/// **空白のみは「空」として扱い、保存する値も trim する。** 値はここへ来る前に
/// [`read_edit`] が trim しているが、その保証を別モジュールに預けたままにすると、あちらが
/// trim をやめた瞬間にここが黙って空白だけの行を保存し始める（=上の「効かない行」が復活する）。
/// 判定と保存する値をこの 1 か所で揃えておけば、`read_edit` の実装に関わらず成立する。
/// 間の空白は引数の区切りなので残す。
///
/// 2 行目以降は `commands` へ入れる（#1919）。**1 行しか書かなかったときは `commands` を
/// `None` にする**——`Some(vec![])` を書くと、1 件しか登録していない行の TOML が #1358 の
/// ときと変わってしまう。
///
/// コントロールを作らずに検証できるよう、`HWND` を受け取らない純粋な関数にしてある。
fn rule_from_inputs(patterns: &str, commands_text: &str) -> Result<LaunchRuleConfig, i32> {
    if patterns.trim().is_empty() {
        return Err(ID_PATTERNS_EDIT);
    }
    let mut commands = commands_from_text(commands_text).into_iter();
    let Some(first) = commands.next() else {
        return Err(ID_COMMAND_EDIT);
    };
    let rest: Vec<String> = commands.collect();
    Ok(LaunchRuleConfig {
        patterns: Some(patterns.trim().to_string()),
        command: Some(first),
        commands: (!rest.is_empty()).then_some(rest),
    })
}

struct DialogState {
    result: Option<LaunchRuleConfig>,
    initial: LaunchRuleConfig,
    /// この窓のタイトル（追加 / 編集）。入力を拒むときのモーダルにも**同じもの**を使う。
    ///
    /// `show()` が出し分けた値をここへ持たせるのは、`reject()` が片方のキーを決め打ちすると
    /// 追加中に「振り分けの編集」というタイトルのエラーが出るため（実機で確認済み）。
    title: String,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL が無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（#985）。
        // 長いパスと引数を扱うのでどちらの欄にも要る。
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        // 前置きの欄は 1 行 1 件の複数行（#1919）。**ES_WANTRETURN が無いと Enter が既定
        // ボタン（OK）へ行き、改行を入れられない**（`panel_icons` の拡張子欄と同じ）。
        let command_edit_style = edit_style
            | WS_VSCROLL
            | WINDOW_STYLE(ES_MULTILINE as u32)
            | WINDOW_STYLE(ES_WANTRETURN as u32);

        for (ctrl_id, x, y, w, h) in FIELD_LAYOUT.iter().copied() {
            let text = match ctrl_id {
                ID_PATTERNS_LABEL => crate::fl!("launch-rule-edit-label-patterns"),
                ID_COMMAND_LABEL => crate::fl!("launch-rule-edit-label-command"),
                ID_COMMAND_BROWSE => crate::fl!("settings-viewer-browse"),
                ID_HINT => hint_text(),
                _ => String::new(),
            };
            let mut builder = ControlBuilder::new(window, dpi)
                .text(&text)
                .rect(x, y, w, h)
                .id(ctrl_id);
            builder = match ctrl_id {
                ID_PATTERNS_EDIT => builder
                    .class(w!("EDIT"))
                    .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                    .style(edit_style),
                ID_COMMAND_EDIT => builder
                    .class(w!("EDIT"))
                    .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                    .style(command_edit_style),
                ID_COMMAND_BROWSE => builder.class(w!("BUTTON")).style(WS_CHILD | WS_VISIBLE),
                _ => builder,
            };
            builder.build()?;
        }

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-ok"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(btn_xs[0], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_OK_BTN)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            // ボタン帯の 2 個目。矢印キーで隣のボタンへ移れる Win32 の作法を残す（#1697）。
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(btn_xs[1], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CANCEL_BTN)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &all_control_ids(), h_font);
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

    /// 複数行の欄の**末尾が見える位置**までスクロールする（#1919）。
    ///
    /// `SetWindowTextW` はスクロール位置を先頭へ戻すので、[`COMMAND_EDIT_LINES`] 行を超えた
    /// 状態で「参照…」を押すと、足した行が枠の外に隠れて**何も起きていないように見える**。
    /// キャレットを末尾へ置いてから見える位置まで送る。
    fn scroll_to_end(window: HWND, ctrl_id: i32) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                // `EM_SETSEL` の (-1, -1) は「選択なしで末尾へ」。
                let _ = SendMessageW(ctrl, EM_SETSEL, Some(WPARAM(usize::MAX)), Some(LPARAM(-1)));
                let _ = SendMessageW(ctrl, EM_SCROLLCARET, None, None);
            }
        }
    }

    fn get_text(window: HWND, ctrl_id: i32) -> String {
        unsafe {
            GetDlgItem(Some(window), ctrl_id)
                .map(read_edit)
                .unwrap_or_default()
        }
    }

    /// 入力を検証して 1 件の振り分けへまとめる。両方の欄が必須。
    ///
    /// 判定の本体は [`rule_from_inputs`]（コントロールを作らずに検証できる形）。
    fn validate_and_collect(&self, window: HWND) -> Option<LaunchRuleConfig> {
        let patterns = Self::get_text(window, ID_PATTERNS_EDIT);
        let command = Self::get_text(window, ID_COMMAND_EDIT);

        match rule_from_inputs(&patterns, &command) {
            Ok(rule) => Some(rule),
            Err(ctrl_id) => {
                self.reject(window, ctrl_id);
                None
            }
        }
    }

    /// 入力を拒み、理由を出して当該の欄へフォーカスを戻す。
    fn reject(&self, window: HWND, ctrl_id: i32) {
        DialogHelper::show_error_message(
            window,
            &self.title,
            &crate::fl!("launch-rule-edit-error-required"),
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
            log::error!("LaunchRuleEditDialog: failed to create controls: {e}");
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        let initial = self.initial.clone();
        Self::set_text(
            window,
            ID_PATTERNS_EDIT,
            initial.patterns.as_deref().unwrap_or(""),
        );
        // 前置きは 1 行 1 件で出す（#1919）。`command` だけを出すと、2 件目以降を持つ行を
        // 開いて OK した瞬間にそれが消える。
        Self::set_text(window, ID_COMMAND_EDIT, &text_from_commands(&initial));
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_PATTERNS_EDIT) {
                let _ = SetFocus(Some(ctrl));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_OK_BTN => {
                if let Some(result) = self.validate_and_collect(window) {
                    self.result = Some(result);
                    DialogHelper::restore_parent_and_close(window);
                }
            }
            ID_CANCEL_BTN => DialogHelper::restore_parent_and_close(window),
            ID_COMMAND_BROWSE => {
                if let Some(path) =
                    browse_executable(window, &crate::fl!("launch-rule-edit-browse-title"))
                {
                    // 前置きは起動時にそのまま先頭へ置かれるので、空白を含むパスは
                    // ここで囲んでおく（フォールバックの欄と同じ扱い）。
                    //
                    // **既にある行は消さず、末尾へ 1 行足す**（#1919）。欄ごと置き換えると、
                    // 2 つ目のアプリを選ぶつもりで押した「参照…」が 1 つ目を消す。空欄なら
                    // 足した 1 行がそのまま全体になるので、1 件だけ登録する使い方は変わらない。
                    let mut commands = commands_from_text(&Self::get_text(window, ID_COMMAND_EDIT));
                    commands.push(quote_if_needed(&path));
                    Self::set_text(window, ID_COMMAND_EDIT, &commands.join("\r\n"));
                    Self::scroll_to_end(window, ID_COMMAND_EDIT);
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
            DialogHelper::apply_font_to_controls(window, &all_control_ids(), new_font);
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

            for (ctrl_id, x, y, w, h) in FIELD_LAYOUT.iter().copied() {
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
}

pub struct LaunchRuleEditDialog;

impl LaunchRuleEditDialog {
    /// 振り分け 1 件を追加・編集するモーダルダイアログを表示する。
    ///
    /// `initial` が `Some` なら編集モード（値を初期表示）。OK なら入力内容、キャンセルなら
    /// `None` を返す。
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial: Option<&LaunchRuleConfig>,
    ) -> Option<LaunchRuleConfig> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let title = if initial.is_some() {
            crate::fl!("launch-rule-edit-title-edit")
        } else {
            crate::fl!("launch-rule-edit-title-add")
        };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            initial: initial.cloned().unwrap_or_default(),
            title: title.clone(),
            h_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerLaunchRuleEditDialog"),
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
                log::error!("LaunchRuleEditDialog: failed to create window: {e}");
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

    fn init_i18n() {
        static INIT_I18N: std::sync::Once = std::sync::Once::new();
        INIT_I18N.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });
    }

    /// ヒントの論理行数は [`HINT_LINES`] と一致し、文言はすべて i18n から出る。
    #[test]
    fn the_hint_is_built_from_every_key_it_declares() {
        init_i18n();

        let hint = hint_text();
        assert_eq!(
            hint.lines().count(),
            HINT_LINES as usize,
            "ヒントの論理行数と宣言がずれている: {hint}"
        );
        for key in HINT_KEYS {
            let text = crate::infrastructure::i18n::tr(key);
            assert_ne!(
                text, key,
                "{key} が i18n に無い（キーがそのまま返っている）"
            );
            assert!(hint.contains(&text), "{key} の文言がヒントに無い: {hint}");
        }
    }

    /// ヒントは**折り返しを含めて**予約した高さに収まる（ja / en の両方で）。
    ///
    /// 明示的な改行の数だけを数えても意味がない——1 本が [`FIELD_W`] を超えれば折り返して
    /// 2 行を占め、予約が足りなければ下端が枠の外へ静かに切れる。実際に切れて困るのは
    /// 「ワイルドカードを含まない書き方は部分一致」という**いちばん誤解を招く行**なので、
    /// 文言を伸ばしたらここで落ちるようにしておく。
    #[test]
    fn the_hint_fits_the_reserved_height_in_both_languages() {
        use crate::presentation::dialogs::layout_constants::{estimated_label_rows, ftl_message};

        let reserved_rows = HINT_H / LABEL_LINE_H;
        for locale in ["ja", "en"] {
            let mut rows = 0;
            for key in HINT_KEYS {
                let text = ftl_message(locale, key);
                let needed = estimated_label_rows(&text, FIELD_W);
                assert!(
                    needed <= HINT_MAX_ROWS_PER_LINE,
                    "{locale} の {key} が {needed} 行になる（1 本あたり {HINT_MAX_ROWS_PER_LINE} 行まで）: {text}"
                );
                rows += needed;
            }
            assert!(
                rows <= reserved_rows,
                "{locale} のヒントが {rows} 行必要なのに {reserved_rows} 行しか取っていない"
            );
        }
    }

    /// **空白だけの入力は「空」として拒む**（PR #1905 レビュー P2）。
    ///
    /// 通してしまうと、その行は `AppConfig::viewer_rules()` が実行時に落とすので
    /// 「保存できたのに振り分けが効かない」になる——このダイアログが防いでいるものそのもの。
    /// 拒む欄の id まで見るのは、フォーカスを戻す先が違えば利用者はどちらを直せばよいか
    /// 分からないため。
    #[test]
    fn blank_and_whitespace_only_inputs_are_rejected() {
        // (パターン, 前置き, フォーカスを戻す欄, 説明)
        let cases = [
            ("", "v.exe", ID_PATTERNS_EDIT, "パターンが空"),
            ("   ", "v.exe", ID_PATTERNS_EDIT, "パターンが空白のみ"),
            (
                "\t \u{3000}",
                "v.exe",
                ID_PATTERNS_EDIT,
                "全角空白やタブでも空",
            ),
            ("*.log", "", ID_COMMAND_EDIT, "前置きが空"),
            ("*.log", "  ", ID_COMMAND_EDIT, "前置きが空白のみ"),
            // 両方欠けているときは先に見るパターン欄へ戻す。
            ("  ", "  ", ID_PATTERNS_EDIT, "両方が空白のみ"),
        ];

        for (patterns, command, expected_ctrl, desc) in cases {
            assert_eq!(
                rule_from_inputs(patterns, command),
                Err(expected_ctrl),
                "{desc}: 拒否されるべき"
            );
        }
    }

    /// 揃っていれば通り、**前後の空白は落として**保存する（間の空白は引数の区切りなので残す）。
    #[test]
    fn a_complete_rule_is_accepted_with_its_edges_trimmed() {
        assert_eq!(
            rule_from_inputs("  *.log;*.txt  ", r#"  "C:\a b\v.exe" -readonly  "#),
            Ok(LaunchRuleConfig {
                patterns: Some("*.log;*.txt".to_string()),
                command: Some(r#""C:\a b\v.exe" -readonly"#.to_string()),
                commands: None,
            })
        );
    }

    /// 前置きの欄は 1 行 1 件（#1919）。2 行目以降が `commands` へ入る。
    ///
    /// 各行の前後の空白は落とし、空行は飛ばす。**1 行しか書かなければ `commands` は
    /// `None`** ——`Some(vec![])` を書くと、1 件だけ登録している行の TOML が #1358 の
    /// ときと変わってしまう。
    #[test]
    fn several_lines_become_the_second_and_later_commands() {
        assert_eq!(
            rule_from_inputs("*.md", "  md.exe  \r\n\r\n  code.exe\r\nnotepad.exe  "),
            Ok(LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some("md.exe".to_string()),
                commands: Some(vec!["code.exe".to_string(), "notepad.exe".to_string()]),
            })
        );

        assert_eq!(
            rule_from_inputs("*.md", "md.exe"),
            Ok(LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some("md.exe".to_string()),
                commands: None,
            }),
            "1 行だけなら `commands` は書かない"
        );
    }

    /// 空行しか無い前置きの欄は「空欄」と同じ扱い（#1919）。
    ///
    /// 改行があるぶん `trim` では空にならないので、**行へ割ってから数える**必要がある。
    /// ここを取り違えると、改行だけの欄が「1 件書いてある」と通って実行時に落ちる行になる。
    #[test]
    fn a_command_field_of_blank_lines_is_rejected() {
        for text in ["\r\n\r\n", "  \r\n\t\r\n\u{3000}"] {
            assert_eq!(
                rule_from_inputs("*.md", text),
                Err(ID_COMMAND_EDIT),
                "{text:?} は空欄と同じ"
            );
        }
    }

    /// 編集で開いた行は、**2 件目以降を持ったまま**欄へ出て往復する（#1919）。
    ///
    /// `command` だけを出していると、複数登録した行を開いて OK した瞬間に 2 件目以降が
    /// 消える（`rule_from_inputs` は欄に見えているものしか組み立てられない）。
    #[test]
    fn editing_a_multi_command_rule_round_trips_through_the_field() {
        let rule = LaunchRuleConfig {
            patterns: Some("*.md".to_string()),
            command: Some("md.exe".to_string()),
            commands: Some(vec!["code.exe".to_string()]),
        };

        let text = text_from_commands(&rule);
        assert_eq!(text, "md.exe\r\ncode.exe");
        assert_eq!(rule_from_inputs("*.md", &text), Ok(rule));
    }

    /// 「参照…」は欄を置き換えず、末尾へ 1 行足す（#1919）。
    ///
    /// 欄ごと置き換えると、2 つ目のアプリを選ぶつもりで押した「参照…」が 1 つ目を消す。
    /// ここでは足し方の規則だけを押さえる（ファイル選択そのものはモーダルなので実機の領分）。
    #[test]
    fn browsing_appends_a_line_instead_of_replacing_the_field() {
        let mut commands = commands_from_text("md.exe\r\ncode.exe");
        commands.push(quote_if_needed(r"C:\a b\notepad.exe"));

        assert_eq!(
            commands.join("\r\n"),
            "md.exe\r\ncode.exe\r\n\"C:\\a b\\notepad.exe\""
        );

        // 空欄なら足した 1 行がそのまま全体になる（1 件だけ登録する使い方は変わらない）。
        let mut from_empty = commands_from_text("");
        from_empty.push(quote_if_needed(r"C:\tools\v.exe"));
        assert_eq!(from_empty.join("\r\n"), r"C:\tools\v.exe");
    }

    /// ダイアログのコントロール id は互いに重複しない（フォント適用と再配置が id で引くため）。
    #[test]
    fn control_ids_are_unique() {
        let ids = all_control_ids();
        let unique: std::collections::BTreeSet<i32> = ids.iter().copied().collect();
        assert_eq!(ids.len(), unique.len(), "id が重複している: {ids:?}");
    }
}
