//! ユーザー定義外部コマンド 1 件の追加・編集ダイアログ（#867）。
//!
//! 設定ダイアログの「ユーザーコマンド」パネル（[`panel_user_commands`]）から開く。編集する
//! のは登録 1 件の中身すべて——表示名・エイリアス（#1344）・実行ファイル・引数テンプレート・
//! 作業ディレクトリ・掲載を絞るファイル名パターン（#1358）・チェック項目ごとの繰り返し実行
//! （#1345）・右クリックメニューのスコープ（#1440 / #1735）。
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
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, GetDlgItem,
    GetWindowTextLengthW, GetWindowTextW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::UserCommandConfig;
use crate::domain::user_command::{CommandMacro, ContextMenuScope};
use crate::presentation::command_registry::user_entries;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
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
/// 凡例の見出し（1 行・全幅）。マクロの行は下の 2 列へ分けて置く（#1537）。
const ID_MACRO_LEGEND: i32 = 110;
/// 凡例の左列・右列。スコープのチェックボックス（120〜）とぶつからない位置に置く。
const ID_MACRO_LEGEND_LEFT: i32 = 130;
const ID_MACRO_LEGEND_RIGHT: i32 = 131;
/// 内蔵コマンドの列（#1536）。実行ファイルの代わりに書く。
const ID_STEPS_LABEL: i32 = 132;
const ID_STEPS_EDIT: i32 = 133;
const ID_PATTERNS_LABEL: i32 = 114;
const ID_PATTERNS_EDIT: i32 = 115;
const ID_WHEN_LABEL: i32 = 117;
const ID_WHEN_EDIT: i32 = 118;
const ID_PER_ITEM_CHECK: i32 = 116;
const ID_SCOPE_LABEL: i32 = 113;
/// 右クリックメニューのスコープ（#1440）のチェックボックス id の先頭。
///
/// [`ContextMenuScope::ALL`] の並び順 index を足して振る。スコープを足しても id を手で
/// 増やさずに済む（既存の欄の id とぶつからないよう、上の連番から離した位置に置く）。
const ID_SCOPE_CHECK_FIRST: i32 = 120;
const ID_OK_BTN: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

/// 引数テンプレートとマクロ凡例を並べるので、標準の 400 では狭い。凡例を 2 列にした
/// （#1537）ので、1 列あたりに「綴り — 説明」が折り返さず収まる幅として 600 にしてある。
const DIALOG_WIDTH: i32 = 600;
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
const STEPS_LABEL_Y: i32 = PROGRAM_EDIT_Y + EDIT_H + FIELD_GAP;
const STEPS_EDIT_Y: i32 = STEPS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const ARGS_LABEL_Y: i32 = STEPS_EDIT_Y + EDIT_H + FIELD_GAP;
const ARGS_EDIT_Y: i32 = ARGS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const WORKDIR_LABEL_Y: i32 = ARGS_EDIT_Y + EDIT_H + FIELD_GAP;
const WORKDIR_EDIT_Y: i32 = WORKDIR_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const PATTERNS_LABEL_Y: i32 = WORKDIR_EDIT_Y + EDIT_H + FIELD_GAP;
const PATTERNS_EDIT_Y: i32 = PATTERNS_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const WHEN_LABEL_Y: i32 = PATTERNS_EDIT_Y + EDIT_H + FIELD_GAP;
const WHEN_EDIT_Y: i32 = WHEN_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
const PER_ITEM_CHECK_Y: i32 = WHEN_EDIT_Y + EDIT_H + FIELD_GAP;
const SCOPE_LABEL_Y: i32 = PER_ITEM_CHECK_Y + CHECK_H + FIELD_GAP;
const SCOPE_FIRST_Y: i32 = SCOPE_LABEL_Y + LABEL_H + LABEL_EDIT_GAP;
/// チェックボックス 1 行の高さ。
const CHECK_H: i32 = 20;
/// チェックボックスは見出しより少し内側へ寄せて、どの見出しに属するかを見せる。
const CHECK_INDENT: i32 = 12;
/// スコープのチェックボックスは**縦に**並べる。横並びにするとスコープを足したときに幅が
/// 足りなくなり、凡例（[`LEGEND_H`]）と同じ「足した分が静かに切れる」形になる。
const SCOPE_BLOCK_H: i32 = CHECK_H * ContextMenuScope::ALL.len() as i32;
const LEGEND_Y: i32 = SCOPE_FIRST_Y + SCOPE_BLOCK_H + FIELD_GAP;
/// 凡例に並べる項目の数（マクロ全部 + 環境変数の 1 行, #1537）。
const LEGEND_ENTRY_COUNT: usize = CommandMacro::ALL.len() + 1;
/// 凡例の 1 列あたりの行数。項目を左列から先に詰め、左列が多い側になる。
const LEGEND_ROWS: i32 = LEGEND_ENTRY_COUNT.div_ceil(2) as i32;
const LEGEND_COLUMN_GAP: i32 = 16;
const LEGEND_COLUMN_W: i32 = (FIELD_W - LEGEND_COLUMN_GAP) / 2;
const LEGEND_BODY_Y: i32 = LEGEND_Y + LEGEND_LINE_H;
/// 凡例は「見出し 1 行 + 2 列に分けたマクロの行」。行数から高さを出すので、マクロを足しても
/// 切れない（定数で持つと足した分だけ静かに隠れる）。
///
/// 1 列だった頃は 1 マクロ 1 行で、#1537 でマクロが 11 個になると主モニター（150%）の
/// 作業領域に収まらない高さになったため 2 列にした。
///
/// 行の高さは**実測**（ダイアログフォントで 144dpi 実測 30px ＝ 96dpi 換算 20px）。
/// ラベル 1 行分の [`LABEL_H`] を流用して 16〜18 に置くと、最後の 1 行が枠の下へ落ちて
/// 静かに切れる——実際 16 では `$O` の行が出なかった（#867 の実機検証で発見）。
const LEGEND_LINE_H: i32 = 20;
const LEGEND_H: i32 = LEGEND_LINE_H * (LEGEND_ROWS + 1);
const BUTTON_Y: i32 = LEGEND_Y + LEGEND_H + FIELD_GAP + BUTTON_AREA_TOP_MARGIN;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

/// フォントを適用するコントロール。**レイアウトから導出する**ので、スコープの
/// チェックボックス（#1440）を足しても書き足す必要がない（漏れるとその行だけ
/// システムフォントで描かれる）。
fn all_control_ids() -> Vec<i32> {
    field_layout()
        .into_iter()
        .map(|(id, ..)| id)
        .chain([ID_OK_BTN, ID_CANCEL_BTN])
        .collect()
}

/// 固定欄に続けてスコープのチェックボックス（#1440）を並べた完全なレイアウト。
///
/// チェックボックスの行は [`ContextMenuScope::ALL`] から作る。ここへ手で書き写すと、
/// スコープを足したときに「設定には書けるのにダイアログに出ない」ものができる。
fn field_layout() -> Vec<(i32, i32, i32, i32, i32)> {
    let mut layout = FIELD_LAYOUT.to_vec();
    for index in 0..ContextMenuScope::ALL.len() {
        layout.push((
            ID_SCOPE_CHECK_FIRST + index as i32,
            FIELD_X + CHECK_INDENT,
            SCOPE_FIRST_Y + CHECK_H * index as i32,
            FIELD_W - CHECK_INDENT,
            CHECK_H,
        ));
    }
    layout
}

/// (id, x, y, w, h) の 96 DPI 基準レイアウト。生成と DPI 変更時の再配置で共有する
/// （別々に書くと、片方だけ直して「DPI を変えるとレイアウトが崩れる」になる）。
///
/// スコープのチェックボックスは件数が [`ContextMenuScope::ALL`] 次第なので、ここではなく
/// [`field_layout`] が足す。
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
    (ID_STEPS_LABEL, FIELD_X, STEPS_LABEL_Y, FIELD_W, LABEL_H),
    (ID_STEPS_EDIT, FIELD_X, STEPS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_ARGS_LABEL, FIELD_X, ARGS_LABEL_Y, FIELD_W, LABEL_H),
    (ID_ARGS_EDIT, FIELD_X, ARGS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_WORKDIR_LABEL, FIELD_X, WORKDIR_LABEL_Y, FIELD_W, LABEL_H),
    (ID_WORKDIR_EDIT, FIELD_X, WORKDIR_EDIT_Y, FIELD_W, EDIT_H),
    (
        ID_PATTERNS_LABEL,
        FIELD_X,
        PATTERNS_LABEL_Y,
        FIELD_W,
        LABEL_H,
    ),
    (ID_PATTERNS_EDIT, FIELD_X, PATTERNS_EDIT_Y, FIELD_W, EDIT_H),
    (ID_WHEN_LABEL, FIELD_X, WHEN_LABEL_Y, FIELD_W, LABEL_H),
    (ID_WHEN_EDIT, FIELD_X, WHEN_EDIT_Y, FIELD_W, EDIT_H),
    // 反復実行（#1345）は見出しを持たない単独の選択肢なので、スコープのチェックボックス
    // （見出しの下へぶら下がる）と違って字下げしない。
    (
        ID_PER_ITEM_CHECK,
        FIELD_X,
        PER_ITEM_CHECK_Y,
        FIELD_W,
        CHECK_H,
    ),
    (ID_SCOPE_LABEL, FIELD_X, SCOPE_LABEL_Y, FIELD_W, LABEL_H),
    (ID_MACRO_LEGEND, FIELD_X, LEGEND_Y, FIELD_W, LEGEND_LINE_H),
    (
        ID_MACRO_LEGEND_LEFT,
        FIELD_X,
        LEGEND_BODY_Y,
        LEGEND_COLUMN_W,
        LEGEND_LINE_H * LEGEND_ROWS,
    ),
    (
        ID_MACRO_LEGEND_RIGHT,
        FIELD_X + LEGEND_COLUMN_W + LEGEND_COLUMN_GAP,
        LEGEND_BODY_Y,
        LEGEND_COLUMN_W,
        LEGEND_LINE_H * LEGEND_ROWS,
    ),
];

/// コントロール id がスコープのチェックボックス（#1440）なら、そのスコープを返す。
///
/// 生成・初期表示・収集がここ 1 か所を通ることで、id とスコープの対応が 3 か所へ割れない。
fn scope_at(ctrl_id: i32) -> Option<ContextMenuScope> {
    let index = usize::try_from(ctrl_id - ID_SCOPE_CHECK_FIRST).ok()?;
    ContextMenuScope::ALL.get(index).copied()
}

/// 凡例の項目（1 項目 1 行）。[`CommandMacro::ALL`] の宣言順に並べ、最後に環境変数
/// （`%NAME%`, #1537）の行を足す。
fn legend_entries() -> Vec<String> {
    CommandMacro::ALL
        .iter()
        .map(|command_macro| {
            format!(
                "{} — {}",
                command_macro.spelling(),
                crate::infrastructure::i18n::tr(command_macro.description_key())
            )
        })
        .chain([crate::fl!("user-command-edit-macro-legend-env")])
        .collect()
}

/// 凡例の左列・右列の本文。左列へ [`LEGEND_ROWS`] 件を先に詰め、残りを右列へ置く。
fn legend_columns() -> (String, String) {
    let entries = legend_entries();
    let split = (LEGEND_ROWS as usize).min(entries.len());
    let (left, right) = entries.split_at(split);
    (left.join("\r\n"), right.join("\r\n"))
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
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);

        for (ctrl_id, x, y, w, h) in field_layout() {
            let text = match ctrl_id {
                ID_NAME_LABEL => crate::fl!("user-command-edit-label-name"),
                ID_ALIAS_LABEL => crate::fl!("user-command-edit-label-alias"),
                ID_PROGRAM_LABEL => crate::fl!("user-command-edit-label-program"),
                ID_PROGRAM_BROWSE => crate::fl!("settings-viewer-browse"),
                ID_STEPS_LABEL => crate::fl!("user-command-edit-label-steps"),
                ID_ARGS_LABEL => crate::fl!("user-command-edit-label-args"),
                ID_WORKDIR_LABEL => crate::fl!("user-command-edit-label-workdir"),
                ID_PATTERNS_LABEL => crate::fl!("user-command-edit-label-patterns"),
                ID_WHEN_LABEL => crate::fl!("user-command-edit-label-when"),
                ID_PER_ITEM_CHECK => crate::fl!("user-command-edit-label-per-item"),
                ID_SCOPE_LABEL => crate::fl!("user-command-edit-label-context-menus"),
                ID_MACRO_LEGEND => crate::fl!("user-command-edit-macro-legend"),
                ID_MACRO_LEGEND_LEFT => legend_columns().0,
                ID_MACRO_LEGEND_RIGHT => legend_columns().1,
                _ => scope_at(ctrl_id)
                    .map(|scope| crate::infrastructure::i18n::tr(scope.label_key()))
                    .unwrap_or_default(),
            };
            let mut builder = ControlBuilder::new(window, dpi)
                .text(&text)
                .rect(x, y, w, h)
                .id(ctrl_id);
            builder = match ctrl_id {
                ID_NAME_EDIT | ID_ALIAS_EDIT | ID_PROGRAM_EDIT | ID_STEPS_EDIT | ID_ARGS_EDIT
                | ID_WORKDIR_EDIT | ID_PATTERNS_EDIT | ID_WHEN_EDIT => builder
                    .class(w!("EDIT"))
                    .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                    .style(edit_style),
                ID_PROGRAM_BROWSE => builder.class(w!("BUTTON")).style(WS_CHILD | WS_VISIBLE),
                // スコープのチェックボックス（#1440）。互いに独立なので**ラジオ群にしない**
                // ——`ControlBuilder` の既定（1 コントロール 1 群）のまま、Tab で 1 つずつ
                // 止まり、どれでも単独で入り切りできる。
                // 反復実行（#1345）も同じく互いに独立なチェックボックス。
                ID_PER_ITEM_CHECK => builder
                    .class(w!("BUTTON"))
                    .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32)),
                _ if scope_at(ctrl_id).is_some() => builder
                    .class(w!("BUTTON"))
                    .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32)),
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

    /// スコープのチェック状態を設定する（#1440）。
    fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                SendMessageW(
                    ctrl,
                    BM_SETCHECK,
                    Some(WPARAM(usize::from(checked))),
                    Some(LPARAM(0)),
                );
            }
        }
    }

    /// スコープのチェック状態を読む（#1440）。
    fn is_checked(window: HWND, ctrl_id: i32) -> bool {
        unsafe {
            GetDlgItem(Some(window), ctrl_id)
                .is_ok_and(|ctrl| SendMessageW(ctrl, BM_GETCHECK, None, None).0 != 0)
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

    /// 入力を検証して 1 件の登録へまとめる。表示名は必須で、実行ファイルと手順（#1536）はちょうど一方。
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

        if name.is_empty() {
            self.reject(
                window,
                ID_NAME_EDIT,
                &crate::fl!("user-command-edit-error-required"),
            );
            return None;
        }

        // 実行ファイルと手順（#1536）はちょうど一方。両方空は何も起こさない登録、両方ありは
        // どちらを実行するか決まらない登録になる（`is_runnable` と同じ規則）。
        let steps = parse_steps_input(&Self::get_text(window, ID_STEPS_EDIT));
        if program.is_empty() == steps.is_none() {
            self.reject(
                window,
                ID_PROGRAM_EDIT,
                &crate::fl!("user-command-edit-error-program-or-steps"),
            );
            return None;
        }
        if let Some(names) = &steps {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            if let Err(problem) = user_entries::resolve_steps(&names) {
                self.reject(
                    window,
                    ID_STEPS_EDIT,
                    &crate::infrastructure::i18n::tr_args(
                        problem.message_key(),
                        &[("name", problem.name().to_string())],
                    ),
                );
                return None;
            }
        }

        // 引数は「間の空白が区切り」なので前後だけ落とす。空欄は `None` にして
        // config へ書かない（既定と同じ意味なので、無い状態を保つ）。
        let alias = Self::get_text(window, ID_ALIAS_EDIT).trim().to_string();
        let args = Self::get_text(window, ID_ARGS_EDIT).trim().to_string();
        let working_dir = Self::get_text(window, ID_WORKDIR_EDIT).trim().to_string();
        // 手順（#1536）の登録は外部プロセスを起こさないので、引数・作業ディレクトリ・項目ごとの
        // 実行は使われない。黙って保存すると、利用者は効いていると思い込む。
        if steps.is_some()
            && (!args.is_empty()
                || !working_dir.is_empty()
                || Self::is_checked(window, ID_PER_ITEM_CHECK))
        {
            self.reject(
                window,
                ID_STEPS_EDIT,
                &crate::fl!("user-command-edit-error-steps-with-launch-options"),
            );
            return None;
        }
        // 掲載を絞るパターン（#1358）。空欄は `None` にして config へ書かない（未設定＝
        // 常に掲載、と同じ意味なので無い状態を保つ）。**読めるかどうかはここで拒まない**
        // ——照合できない綴りでも絞り込みなしとして扱う側に倒してあり（`matches_target`）、
        // ここで止めると規約の解釈が入力側と実行側の 2 か所に割れる。
        let patterns = Self::get_text(window, ID_PATTERNS_EDIT).trim().to_string();

        // 掲載を絞る条件（#1736）。空欄は `None` にして config へ書かない（未設定＝
        // 常に掲載、と同じ意味なので無い状態を保つ）。落とすトークンの確認は末尾で行う。
        let when = Self::get_text(window, ID_WHEN_EDIT).trim().to_string();

        // 右クリックメニューのスコープ（#1440）。1 つも選ばれていなければ `None` にして
        // config へ書かない（未設定＝どこにも出さない、と同じ意味なので無い状態を保つ）。
        let context_menus: Vec<String> = ContextMenuScope::ALL
            .iter()
            .enumerate()
            .filter(|(index, _)| Self::is_checked(window, ID_SCOPE_CHECK_FIRST + *index as i32))
            .map(|(_, scope)| scope.config_key().to_string())
            .collect();

        let candidate = UserCommandConfig {
            name: Some(name),
            alias: (!alias.is_empty()).then_some(alias),
            program: (!program.is_empty()).then_some(program),
            args: (!args.is_empty()).then_some(args),
            working_dir: (!working_dir.is_empty()).then_some(working_dir),
            patterns: (!patterns.is_empty()).then_some(patterns),
            when: (!when.is_empty()).then_some(when),
            context_menus: (!context_menus.is_empty()).then_some(context_menus),
            // 外していれば `None`（＝未設定）にして config へ書かない。`Some(false)` を
            // 書くと、既定と同じ意味の行が全登録へ増えるだけになる。
            per_item: Self::is_checked(window, ID_PER_ITEM_CHECK).then_some(true),
            steps,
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

        // `when`（#1736）の検査は**拒否する検証を全部通してから**行う——確認を先に出すと
        // 「はい」の直後に別の理由で弾かれる。
        //
        // 保存する値は利用者が入力した文字列そのもの（落としたトークンを取り除いて
        // 書き戻さない。掲載時の判定が同じ `parse` を通すので書き戻しは不要で、
        // 利用者の記述を勝手に書き換えない）。
        match check_when(candidate.when()) {
            WhenCheck::Ok => {}
            WhenCheck::Unreadable(tokens) => {
                self.reject(
                    window,
                    ID_WHEN_EDIT,
                    &crate::fl!("user-command-edit-unreadable-tokens", tokens = tokens),
                );
                return None;
            }
            WhenCheck::Dropped(tokens) => {
                if !DialogHelper::confirm_yes_no(
                    window,
                    &crate::fl!("user-command-edit-title-edit"),
                    &crate::fl!("user-command-edit-dropped-tokens", tokens = tokens),
                ) {
                    Self::focus(window, ID_WHEN_EDIT);
                    return None;
                }
            }
        }
        Some(candidate)
    }

    /// 当該の欄へフォーカスを戻す。
    fn focus(window: HWND, ctrl_id: i32) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }

    /// 入力を拒み、理由を出して当該の欄へフォーカスを戻す。
    fn reject(&self, window: HWND, ctrl_id: i32, message: &str) {
        DialogHelper::show_error_message(
            window,
            &crate::fl!("user-command-edit-title-edit"),
            message,
        );
        Self::focus(window, ctrl_id);
    }
}

/// 手順欄（#1536）の入力を内蔵コマンド名の列へ分ける。空白区切りで、空なら `None`
/// （＝config へ書かない。未設定と同じ意味なので無い状態を保つ）。
fn parse_steps_input(text: &str) -> Option<Vec<String>> {
    let names: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    (!names.is_empty()).then_some(names)
}

/// 手順欄の初期表示。[`parse_steps_input`] の逆（空白 1 個で連結）。
fn steps_input_text(entry: &UserCommandConfig) -> String {
    entry.steps().join(" ")
}

/// `when` 欄（#1736）の保存前検査の結果。
#[derive(Debug, PartialEq, Eq)]
enum WhenCheck {
    /// そのまま保存してよい（空欄を含む）。
    Ok,
    /// 値を読めないトークン（`size:big` / `after:tomorrow` / 空の `type:` など）。
    /// 検索トークンのパーサーは読めない値を**黙って捨てる**ので、保存すると利用者の意図より
    /// 広い条件で掲載される。拒否して直してもらう（条件付き転送 #1451 と同じ網）。
    Unreadable(String),
    /// 掲載判定では使えないので落とすトークン（`content:` / `empty:` / `tag:` / `in:` /
    /// `exclude:`）。値は読めているので、確認のうえで保存は許す（タグ自動付与ルールと同じ）。
    Dropped(String),
}

/// `when` 欄の文字列を検査する。読めない値を先に見る——読めない値は条件として残らないので
/// `dropped` にも載らず、後段だけでは素通りする（PR#2239 再レビューと同じ理由）。
fn check_when(when: Option<&str>) -> WhenCheck {
    let Some(when) = when else {
        return WhenCheck::Ok;
    };
    let unreadable = crate::domain::virtual_path::SearchQuery::unreadable_condition_tokens(when);
    if !unreadable.is_empty() {
        return WhenCheck::Unreadable(unreadable.join(" "));
    }
    // メタデータ条件（`width:` 等）は一覧が走査済みの値で評価するので落とさない（#2578）。
    let parsed = crate::application::item_condition::ItemCondition::parse_for_listing(when);
    if !parsed.dropped.is_empty() {
        return WhenCheck::Dropped(
            parsed
                .dropped
                .iter()
                .map(|k| format!("{k}:"))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    WhenCheck::Ok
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
        Self::set_text(window, ID_STEPS_EDIT, &steps_input_text(&initial));
        Self::set_text(window, ID_ARGS_EDIT, initial.args.as_deref().unwrap_or(""));
        Self::set_text(
            window,
            ID_PATTERNS_EDIT,
            initial.patterns.as_deref().unwrap_or(""),
        );
        Self::set_text(window, ID_WHEN_EDIT, initial.when.as_deref().unwrap_or(""));
        Self::set_text(
            window,
            ID_WORKDIR_EDIT,
            initial.working_dir.as_deref().unwrap_or(""),
        );
        // 初期表示は**設定を読み替えた結果**（`context_menus()`）から引く。生の文字列列を
        // 見ると、綴りを間違えた値が入ったままチェックが付かず、保存で消えたことに
        // 気付けない——読み替えを通しておけば「効いていない値は最初から外れて見える」。
        Self::set_checked(window, ID_PER_ITEM_CHECK, initial.per_item());
        let scopes = initial.context_menus();
        for (index, scope) in ContextMenuScope::ALL.iter().enumerate() {
            Self::set_checked(
                window,
                ID_SCOPE_CHECK_FIRST + index as i32,
                scopes.contains(scope),
            );
        }
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_NAME_EDIT) {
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

            for (ctrl_id, x, y, w, h) in field_layout() {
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
/// フィルターに `.bat` / `.cmd` を載せないのはビューアー（#855）と同じ理由——`CreateProcessW`
/// が実行を契約として保証するのは実行イメージだけで、バッチが `lpApplicationName = None`
/// 経由で動くのは文書化されていないフォールバックにすぎない。手で書くこと自体は妨げない。
fn browse_executable(parent: HWND) -> Option<String> {
    use crate::infrastructure::com_scope::ComScope;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};

    // `SetFileTypes` は文字列を借用するだけなので、`Show` を抜けるまで生存させる。
    let exe_label: Vec<u16> = crate::fl!("settings-executable-browse-filter-exe")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let all_label: Vec<u16> = crate::fl!("settings-executable-browse-filter-all")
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

        let _com = ComScope::new();
        (|| -> Option<String> {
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
        })()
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

    /// 手順欄（#1536）は空白区切りで分け、空要素を作らず、空なら `None`。
    #[test]
    fn parse_steps_input_splits_on_whitespace_and_drops_empty() {
        assert_eq!(
            parse_steps_input("  select-all   clipboard-copy "),
            Some(vec!["select-all".to_string(), "clipboard-copy".to_string()])
        );
        assert_eq!(parse_steps_input("   "), None);
        assert_eq!(parse_steps_input(""), None);
    }

    /// 初期表示の文字列を解釈し直すと元の列に戻る（編集して OK しただけで列が変わらない）。
    #[test]
    fn steps_input_text_round_trips_through_parse() {
        let entry = UserCommandConfig {
            name: Some("copy all".to_string()),
            steps: Some(vec!["select-all".to_string(), "clipboard-copy".to_string()]),
            ..Default::default()
        };
        let text = steps_input_text(&entry);
        assert_eq!(text, "select-all clipboard-copy");
        assert_eq!(parse_steps_input(&text), entry.steps.clone(),);
        assert_eq!(steps_input_text(&UserCommandConfig::default()), "");
    }

    /// `when` 欄（#1736）の保存前検査。読めない値は拒否、落とすトークンは確認、それ以外は通す。
    ///
    /// `unreadable_condition_tokens` を外すと `size:big type:image` が `Ok` になり、保存した
    /// 条件が黙って `type:image` だけに広がる。順を逆にすると `size:big content:x` が
    /// 「確認」止まりになる。
    #[test]
    fn check_when_rejects_unreadable_values_and_confirms_dropped_tokens() {
        assert_eq!(check_when(None), WhenCheck::Ok);
        assert_eq!(check_when(Some("type:image size:<10MB")), WhenCheck::Ok);
        assert_eq!(
            check_when(Some("size:big type:image")),
            WhenCheck::Unreadable("size:big".to_string())
        );
        assert_eq!(
            check_when(Some("size:big content:x")),
            WhenCheck::Unreadable("size:big".to_string())
        );
        assert_eq!(
            check_when(Some("type:image content:x tag:a")),
            WhenCheck::Dropped("content: tag:".to_string())
        );
    }

    /// メタデータ条件（`width:` 等）は走査済みの値で評価するので、保存時に「無視される」確認を
    /// 出さない（#2578）。落ちる条件: `check_when` が `ItemCondition::parse` のまま `width:` を
    /// `Dropped` へ載せる。
    #[test]
    fn check_when_accepts_metadata() {
        assert_eq!(check_when(Some("width:>1000 type:image")), WhenCheck::Ok);
        assert_eq!(
            check_when(Some("artist:foo content:x")),
            WhenCheck::Dropped("content:".to_string())
        );
    }

    /// 凡例はマクロ表から組み立てる（手書きの写しを置かない）。
    ///
    /// マクロを足したときにここが追随しないと、「効かないマクロが説明に載っている」あるいは
    /// 「使えるのに説明に無い」状態になる。行数と綴りの両方を見る。
    #[test]
    fn the_legend_lists_every_macro() {
        crate::tests::i18n::init_i18n();

        // 左列・右列を宣言順に連結すると、マクロ全部 + 環境変数の行がこの順に並ぶ。
        let (left, right) = legend_columns();
        let lines: Vec<&str> = left.lines().chain(right.lines()).collect();
        assert_eq!(
            lines.len(),
            LEGEND_ENTRY_COUNT,
            "マクロ 1 行ずつ + 環境変数の 1 行: {lines:#?}"
        );
        assert_eq!(
            left.lines().count(),
            LEGEND_ROWS as usize,
            "左列は確保した行数ちょうど"
        );
        assert!(
            right.lines().count() <= LEGEND_ROWS as usize,
            "右列が確保した行数を超えている"
        );

        // 欠けた i18n キーは ID そのままではなく `No localization for id: "..."` で返る
        // （`i18n::tr` の doc）。以前はキーとの不一致だけを見ていて、説明の欠落を素通りしていた。
        let untranslated = |text: &str| text.contains("No localization");
        for (command_macro, line) in CommandMacro::ALL.iter().zip(&lines) {
            // `$O` と `$OF` のように綴りが接頭辞で重なるので、`contains` ではなく行頭で見る。
            let prefix = format!("{} — ", command_macro.spelling());
            assert!(
                line.starts_with(&prefix),
                "{} の行が宣言順の位置に無い: {line}",
                command_macro.spelling()
            );
            assert!(
                !untranslated(line),
                "{} の説明が i18n に無い: {line}",
                command_macro.spelling()
            );
        }
        let env_line = lines.last().expect("環境変数の行");
        assert!(env_line.contains('%'), "最後は環境変数の行: {env_line}");
        assert!(!untranslated(env_line), "環境変数の行が i18n に無い");
        assert!(!untranslated(&crate::fl!("user-command-edit-macro-legend")));
    }

    /// スコープのチェックボックスは [`ContextMenuScope::ALL`] から作る（#1440）。
    ///
    /// レイアウト・id・ラベルの 3 つが 1 つの表から出ていることを、**id からスコープを
    /// 引き直す往復**で見る。手で書き写す形に戻すと、スコープを足したときに「設定には
    /// 書けるのにダイアログで選べない」ものができる。
    #[test]
    fn every_scope_gets_a_checkbox() {
        crate::tests::i18n::init_i18n();

        let layout = field_layout();
        for (index, scope) in ContextMenuScope::ALL.iter().enumerate() {
            let ctrl_id = ID_SCOPE_CHECK_FIRST + index as i32;
            assert_eq!(
                scope_at(ctrl_id),
                Some(*scope),
                "id {ctrl_id} が別のスコープを指している"
            );
            let row = layout
                .iter()
                .find(|(id, ..)| *id == ctrl_id)
                .unwrap_or_else(|| panic!("{} の行がレイアウトに無い", scope.config_key()));
            assert!(
                row.2 >= SCOPE_FIRST_Y && row.2 + row.4 <= LEGEND_Y,
                "{} の行が見出しと凡例のあいだに収まっていない",
                scope.config_key()
            );
            let label = crate::infrastructure::i18n::tr(scope.label_key());
            assert_ne!(
                label,
                scope.label_key(),
                "{} のラベルが i18n に無い（キーがそのまま返っている）",
                scope.config_key()
            );
        }
        // 帯の外の id を拾わない（`scope_at` を無条件の `Some` にしていない）。
        assert_eq!(scope_at(ID_SCOPE_CHECK_FIRST - 1), None);
        assert_eq!(
            scope_at(ID_SCOPE_CHECK_FIRST + ContextMenuScope::ALL.len() as i32),
            None
        );
        // 固定欄の id とぶつからない（ぶつかると片方が作られない）。
        for &(id, ..) in FIELD_LAYOUT {
            assert_eq!(scope_at(id), None, "固定欄 {id} がスコープ帯に入っている");
        }
    }

    /// `when` 欄（#1736）と反復実行のチェックボックス（#1345）は、パターン欄と
    /// スコープ見出しのあいだに、重ならず順番に並ぶ。
    ///
    /// 欄を 1 つ挟むと**それより下の全部が動く**（`SCOPE_LABEL_Y` 以降は加算で導出している）。
    /// 位置を定数で書き直したり、挟む場所を間違えたりすると、隣の欄と重なって片方が
    /// 押せなくなる——96 DPI では 1〜2px の重なりが見えないので目視では気付けない。
    #[test]
    fn the_when_field_sits_between_the_patterns_field_and_the_per_item_checkbox() {
        let row = |wanted: i32| {
            *field_layout()
                .iter()
                .find(|(id, ..)| *id == wanted)
                .unwrap_or_else(|| panic!("id {wanted} の行がレイアウトに無い"))
        };

        let (_, _, patterns_y, _, patterns_h) = row(ID_PATTERNS_EDIT);
        let (_, _, when_label_y, _, when_label_h) = row(ID_WHEN_LABEL);
        let (_, _, when_edit_y, _, when_edit_h) = row(ID_WHEN_EDIT);
        let (_, _, per_item_y, _, per_item_h) = row(ID_PER_ITEM_CHECK);
        let (_, _, scope_label_y, ..) = row(ID_SCOPE_LABEL);
        assert!(
            patterns_y + patterns_h <= when_label_y,
            "when 見出しがパターン欄と重なっている"
        );
        assert!(
            when_label_y + when_label_h <= when_edit_y,
            "when 欄が見出しと重なっている"
        );
        assert!(
            when_edit_y + when_edit_h <= per_item_y,
            "反復実行のチェックが when 欄と重なっている"
        );
        assert!(
            per_item_y + per_item_h <= scope_label_y,
            "スコープ見出しと重なっている"
        );
        assert!(
            scope_label_y < SCOPE_FIRST_Y,
            "スコープのチェックが見出しより上へ来ている"
        );
    }

    /// レイアウトの id は重複しない。
    ///
    /// 同じ id を 2 行が持つと、`GetDlgItem` が先に作られたほうだけを返し、**後の行は
    /// 生成されるのに触れないコントロール**になる（フォント適用も片方だけ）。欄を足す
    /// たびに手で確かめる代わりに、ここで数える。
    #[test]
    fn every_control_id_in_the_layout_is_unique() {
        let ids: Vec<i32> = field_layout().into_iter().map(|(id, ..)| id).collect();
        let unique: std::collections::BTreeSet<i32> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len(), "レイアウトに重複した id がある");
        // ボタン帯とも衝突しない。
        for button in [ID_OK_BTN, ID_CANCEL_BTN] {
            assert!(
                !unique.contains(&button),
                "id {button} がボタンと衝突している"
            );
        }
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
        assert_eq!(LEGEND_ENTRY_COUNT, CommandMacro::ALL.len() + 1);
        assert_eq!(
            LEGEND_H,
            LEGEND_LINE_H * ((CommandMacro::ALL.len() as i32 + 2) / 2 + 1)
        );
        // 2 列のどちらも確保した行数に収まる（左列へ多い側を詰める）。
        const { assert!(LEGEND_ROWS * 2 >= LEGEND_ENTRY_COUNT as i32) };
        // 列どうしが重ならず、右列がダイアログの内側に収まる。
        const { assert!(LEGEND_COLUMN_W * 2 + LEGEND_COLUMN_GAP <= FIELD_W) };
        // 主モニター（2560x1440 @150% ＝ 960 DIP、タスクバーを除く作業領域は約 912）に
        // タイトルバーごと収まる高さ。1 列のまま #1537 のマクロを足すと 876 になり、
        // タイトルバー込みで作業領域をはみ出していた。
        const {
            assert!(
                DIALOG_CLIENT_HEIGHT <= 820,
                "主モニターの作業領域に収まらない"
            )
        };
        const { assert!(BUTTON_Y > LEGEND_Y + LEGEND_H, "ボタンが凡例に重なっている") };
        const {
            assert!(
                DIALOG_CLIENT_HEIGHT > BUTTON_Y + 30,
                "ボタンがダイアログの外に出ている"
            )
        };
    }
}
