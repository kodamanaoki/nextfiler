//! 一括リネームダイアログ（#935、親 #43）。
//!
//! 上段で操作（置換 / 連番 / 桁揃え / 大文字小文字）とそのパラメーターを編集し、下段の ListView に
//! 「対象名 / 新しい名前 / 状態」をリアルタイムでプレビューする。ルールの構築とプランの
//! 算出は [`crate::application::batch_rename`] に委ね、本ダイアログは入力の収集と結果の
//! 描画だけを担う。
//!
//! 衝突（バッチ内重複・既存ファイル・無効名）の行は赤字で描画し、衝突が 1 件でもある間、
//! または変更対象が 0 件の間は実行ボタンを無効化する。OK 時は算出済みの [`RenamePlan`] を
//! そのまま返し、呼び出し側（`FileOperationController`）がジョブ投入と Undo 記録に使う。
//!
//! 操作は**排他**にしている（#937）。連番は元の名前を捨てて `prefix + 番号 + suffix` を
//! 合成するため置換と連鎖させても置換が無意味になり、4 種を同時に並べるとダイアログが
//! 縦に伸びるだけになる。パラメーター行は操作ごとに同じ位置へ重ねて配置し、`ShowWindow`
//! で切り替える。検索モード（固定文字列/ワイルドカード/正規表現、#936）と
//! 「大文字小文字を区別しない」は置換操作のパラメーターなので、置換を選んだときだけ出す。
//! 大文字小文字変換（#938）も同じ枠組みで、変換の種類（大文字/小文字/タイトルケース）を
//! パラメーター 1 行目に出す。拡張子を対象に含めるかは全操作共通のチェックボックスが担う。
//!
//! 不正な正規表現はプレビュー段階でサマリ欄にメッセージを出し、実行を抑止する。

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NEWFONT, CDRF_NOTIFYITEMDRAW,
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, NM_CUSTOMDRAW, NMHDR, NMLVCUSTOMDRAW,
    WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, EN_CHANGE, ES_AUTOHSCROLL,
    ES_NUMBER, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SW_HIDE, SW_SHOW, SendMessageW,
    SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_NOTIFY, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_GROUP, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::batch_rename::{
    CaseMode, ConflictKind, ConvertCase, EntryStatus, ExtensionScope, NumberTarget, PadNumbers,
    RenamePlan, RenameRule, ReplaceSpec, SearchMode, SequenceNumber, auto_pad_width, build_plan,
    build_replace_rule,
};
use crate::domain::FileSystem;
use crate::domain::file_system::NameEquivalence;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, NoTabStop};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// `BS_AUTORADIOBUTTON`。`windows` クレートの `WindowsAndMessaging` に定数が無いため、
/// `panel_theme` と同じく Win32 の値を直接置く。
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BST_CHECKED: usize = 1;

// 操作の選択（全操作で常に表示）
const ID_OP_LABEL: i32 = 100;
const ID_OP_REPLACE: i32 = 101;
const ID_OP_SEQUENCE: i32 = 102;
const ID_OP_PAD: i32 = 103;
const ID_OP_CASE: i32 = 104;

// 置換操作のパラメーター（#935 の検索/置換 + #936 の検索モード・大文字小文字）
const ID_SEARCH_LABEL: i32 = 110;
const ID_SEARCH_EDIT: i32 = 111;
const ID_REPLACE_LABEL: i32 = 112;
const ID_REPLACE_EDIT: i32 = 113;
const ID_MODE_LABEL: i32 = 114;
const ID_MODE_FIXED: i32 = 115;
const ID_MODE_WILDCARD: i32 = 116;
const ID_MODE_REGEX: i32 = 117;
const ID_CASE_CHECK: i32 = 118;

// 連番操作のパラメーター（#937）
const ID_SEQ_PREFIX_LABEL: i32 = 120;
const ID_SEQ_PREFIX_EDIT: i32 = 121;
const ID_SEQ_SUFFIX_LABEL: i32 = 122;
const ID_SEQ_SUFFIX_EDIT: i32 = 123;
const ID_SEQ_START_LABEL: i32 = 124;
const ID_SEQ_START_EDIT: i32 = 125;
const ID_SEQ_STEP_LABEL: i32 = 126;
const ID_SEQ_STEP_EDIT: i32 = 127;
const ID_SEQ_WIDTH_LABEL: i32 = 128;
const ID_SEQ_WIDTH_EDIT: i32 = 129;

// 桁揃え操作のパラメーター（#937）
const ID_PAD_WIDTH_LABEL: i32 = 140;
const ID_PAD_AUTO_CHECK: i32 = 141;
const ID_PAD_WIDTH_EDIT: i32 = 142;
const ID_PAD_TARGET_LABEL: i32 = 143;
const ID_PAD_TARGET_ALL: i32 = 144;
const ID_PAD_TARGET_FIRST: i32 = 145;
const ID_PAD_TARGET_LAST: i32 = 146;
const ID_PAD_TARGET_NTH: i32 = 147;
const ID_PAD_NTH_EDIT: i32 = 148;

// 大文字小文字変換のパラメーター（#938）。`ID_CASE_CHECK`（置換の「大文字小文字を区別しない」）
// とは別物なので、こちらは `CASE_MODE` を接頭辞にして取り違えを防ぐ。
const ID_CASE_MODE_LABEL: i32 = 150;
const ID_CASE_MODE_UPPER: i32 = 151;
const ID_CASE_MODE_LOWER: i32 = 152;
const ID_CASE_MODE_TITLE: i32 = 153;

// 全操作で共通
const ID_EXT_CHECK: i32 = 160;
const ID_LISTVIEW: i32 = 161;
const ID_SUMMARY: i32 = 162;

/// 置換操作のときだけ表示するコントロール。検索モード（#936）と大文字小文字は
/// 置換のパラメーターなので、連番・桁揃えでは出さない。
const REPLACE_IDS: &[i32] = &[
    ID_SEARCH_LABEL,
    ID_SEARCH_EDIT,
    ID_REPLACE_LABEL,
    ID_REPLACE_EDIT,
    ID_MODE_LABEL,
    ID_MODE_FIXED,
    ID_MODE_WILDCARD,
    ID_MODE_REGEX,
    ID_CASE_CHECK,
];

/// 連番操作のときだけ表示するコントロール。
const SEQ_IDS: &[i32] = &[
    ID_SEQ_PREFIX_LABEL,
    ID_SEQ_PREFIX_EDIT,
    ID_SEQ_SUFFIX_LABEL,
    ID_SEQ_SUFFIX_EDIT,
    ID_SEQ_START_LABEL,
    ID_SEQ_START_EDIT,
    ID_SEQ_STEP_LABEL,
    ID_SEQ_STEP_EDIT,
    ID_SEQ_WIDTH_LABEL,
    ID_SEQ_WIDTH_EDIT,
];

/// 桁揃え操作のときだけ表示するコントロール。
const PAD_IDS: &[i32] = &[
    ID_PAD_WIDTH_LABEL,
    ID_PAD_AUTO_CHECK,
    ID_PAD_WIDTH_EDIT,
    ID_PAD_TARGET_LABEL,
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
    ID_PAD_NTH_EDIT,
];

/// 大文字小文字変換のときだけ表示するコントロール（#938）。
const CASE_IDS: &[i32] = &[
    ID_CASE_MODE_LABEL,
    ID_CASE_MODE_UPPER,
    ID_CASE_MODE_LOWER,
    ID_CASE_MODE_TITLE,
];

/// テキスト入力欄。`EN_CHANGE` を拾ってプレビューを更新する対象。
const EDIT_IDS: &[i32] = &[
    ID_SEARCH_EDIT,
    ID_REPLACE_EDIT,
    ID_SEQ_PREFIX_EDIT,
    ID_SEQ_SUFFIX_EDIT,
    ID_SEQ_START_EDIT,
    ID_SEQ_STEP_EDIT,
    ID_SEQ_WIDTH_EDIT,
    ID_PAD_WIDTH_EDIT,
    ID_PAD_NTH_EDIT,
];

/// クリックでプレビューを更新するラジオ/チェックボックス。
const TOGGLE_IDS: &[i32] = &[
    ID_OP_REPLACE,
    ID_OP_SEQUENCE,
    ID_OP_PAD,
    ID_OP_CASE,
    ID_CASE_MODE_UPPER,
    ID_CASE_MODE_LOWER,
    ID_CASE_MODE_TITLE,
    ID_MODE_FIXED,
    ID_MODE_WILDCARD,
    ID_MODE_REGEX,
    ID_CASE_CHECK,
    ID_EXT_CHECK,
    ID_PAD_AUTO_CHECK,
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
];

/// フォント適用の対象。全コントロールをここに載せる（漏れるとその 1 個だけ
/// システムフォントで描かれる）。
const ALL_CONTROL_IDS: &[i32] = &[
    ID_OP_LABEL,
    ID_OP_REPLACE,
    ID_OP_SEQUENCE,
    ID_OP_PAD,
    ID_OP_CASE,
    ID_SEARCH_LABEL,
    ID_SEARCH_EDIT,
    ID_REPLACE_LABEL,
    ID_REPLACE_EDIT,
    ID_MODE_LABEL,
    ID_MODE_FIXED,
    ID_MODE_WILDCARD,
    ID_MODE_REGEX,
    ID_CASE_CHECK,
    ID_SEQ_PREFIX_LABEL,
    ID_SEQ_PREFIX_EDIT,
    ID_SEQ_SUFFIX_LABEL,
    ID_SEQ_SUFFIX_EDIT,
    ID_SEQ_START_LABEL,
    ID_SEQ_START_EDIT,
    ID_SEQ_STEP_LABEL,
    ID_SEQ_STEP_EDIT,
    ID_SEQ_WIDTH_LABEL,
    ID_SEQ_WIDTH_EDIT,
    ID_PAD_WIDTH_LABEL,
    ID_PAD_AUTO_CHECK,
    ID_PAD_WIDTH_EDIT,
    ID_PAD_TARGET_LABEL,
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
    ID_PAD_NTH_EDIT,
    ID_CASE_MODE_LABEL,
    ID_CASE_MODE_UPPER,
    ID_CASE_MODE_LOWER,
    ID_CASE_MODE_TITLE,
    ID_EXT_CHECK,
    ID_LISTVIEW,
    ID_SUMMARY,
    id::ID_OK,
    id::ID_CANCEL,
];

/// クライアント幅。#938 で操作が 4 つになり、560 では操作ラジオ 1 個あたり 108px しか
/// 取れず、日本語の「大文字小文字」（チェックのグリフ込みで約 111px）が入らなくなったため
/// 広げた。行スロットは `FIELD_X` からの相対なので、既存行は触らずに余白が増えるだけ。
///
/// #967 でさらに 600 → 620 へ。[`LABEL_W`] を広げるぶんだけ増やして [`FIELD_W`] を 484 に
/// 保つ（行スロット表はどれも `FIELD_W` を使い切っているため、幅が縮むと全行の詰め直しが要る）。
const DIALOG_CLIENT_WIDTH: i32 = 620;
const MARGIN_H: i32 = 12;
/// 左ラベル列の幅。
///
/// もとは 84 だったが、英語の `Replace with:`（`WIDEST_LABEL_PX` = 96 DPI 実測 79px）に対して
/// 余裕が 5px しかなく、実機（150%・枠 126px / 実測 123px）で折り返して切れていた（#967）。
/// ラベルの STATIC は既定 `SS_LEFT` ＝**ワードラップする**ので、幅を超えると末尾が切れるのではなく
/// 単語ごと 2 行目へ送られ、高さ 20 の枠外に消えて `Replace` だけが残る。しかも STATIC の折り返し
/// 判定は実測幅より厳しい（実機 150% は枠 126px・実測 123px でも折り返した。同条件の
/// `DrawText(DT_WORDBREAK)` 単体では折り返さないので、実測の数 % 差では安全側を判断できない）。
/// `label_column_has_headroom_for_longest_label` で 2 割の余裕を不変条件にしている。
const LABEL_W: i32 = 104;
const FIELD_X: i32 = MARGIN_H + LABEL_W + 8;
const FIELD_W: i32 = DIALOG_CLIENT_WIDTH - FIELD_X - MARGIN_H;
const ROW_H: i32 = 24;
const OP_Y: i32 = 14;
/// 操作ごとのパラメーター 1 行目。操作を跨いで同じ位置に重ねる。
const ROW1_Y: i32 = OP_Y + 32;
/// 操作ごとのパラメーター 2 行目。
const ROW2_Y: i32 = ROW1_Y + 32;
/// 検索モードの行（置換操作専用の 3 行目）。
///
/// **置換のときだけ埋まる行**で、連番・桁揃え・大文字小文字ではここが空白になる（パラメーター行と
/// `CHECK_Y` の間に隙間が見える）。大文字小文字はパラメーターが `ROW1_Y` の 1 行だけなので、
/// `ROW2_Y` と合わせて空白は 2 行になる。いずれもレイアウトのバグではなく、操作を切り替えても
/// 下段のコントロールを動かさない（`MoveWindow` を増やさない）ためのトレードオフ。
const MODE_Y: i32 = ROW2_Y + 32;
const CHECK_Y: i32 = MODE_Y + 28;
const LIST_Y: i32 = CHECK_Y + 30;

/// 行内スロットの `(x オフセット, 幅)`。いずれも `FIELD_X` からの相対。
///
/// 幅はラベル文字列の実描画幅で決まるため、**日本語だけで見て詰めてはいけない**。
/// #936 では 3 列目を 120 にしていたところ、英語の `Regular expression(&E)` が
/// `Regular express` で切れて記憶子ごと消えた。文言を短く保ちつつ、余りは全て列幅へ配る。
/// 収まりと重なりは `added_rows_fit_within_dialog_width` が検証する。
const OP_RADIOS: [(i32, i32); 4] = [(0, 118), (122, 118), (244, 118), (366, 118)];
/// 検索モードのラジオ 3 個（#936）。
const MODE_RADIOS: [(i32, i32); 3] = [(0, 140), (144, 160), (308, 136)];
/// 大文字小文字変換のラジオ 3 個（#938）。文言が「すべて大文字」「タイトルケース」と長めなので、
/// 空いた幅をそのまま列へ配る。
const CASE_MODE_RADIOS: [(i32, i32); 3] = [(0, 156), (160, 156), (320, 164)];
/// 共通チェックボックス（拡張子スコープ / 大文字小文字）2 個。
///
/// 実測（Segoe UI Variable Text / Yu Gothic UI 14px、チェックのグリフ 21px 込み）:
/// 1 列目は `Replace file extension too` の 180px が最長（#937 で追加した連番用の文言。
/// 日本語の「拡張子も置き換える」は 140px）、2 列目は「大文字小文字を区別しない」の 185px が
/// 最長（英語の `Ignore case` は 92px）。もとは 190/248 で 1 列目の余裕が 10px しか無かったため、
/// 余っていた 2 列目から融通して両方に 30px 以上の余裕を持たせている。
const CHECK_COLUMNS: [(i32, i32); 2] = [(0, 224), (230, 214)];
/// 連番 1 行目: 前置き欄 / 後置きラベル / 後置き欄。
const SEQ_ROW1_SLOTS: [(i32, i32); 3] = [(0, 160), (176, 64), (248, 196)];
/// 連番 2 行目: 開始欄 / 増分ラベル / 増分欄 / 桁数ラベル / 桁数欄。
const SEQ_ROW2_SLOTS: [(i32, i32); 5] = [(0, 68), (84, 56), (148, 68), (232, 56), (296, 68)];
/// 桁揃え 1 行目: 自動チェック / 固定桁数欄。
const PAD_ROW1_SLOTS: [(i32, i32); 2] = [(0, 220), (228, 68)];
/// 桁揃え 2 行目: 対象ラジオ 4 個 / 「n 番目」の値の欄。
const PAD_ROW2_SLOTS: [(i32, i32); 5] = [(0, 84), (88, 76), (168, 76), (248, 88), (344, 68)];

const LIST_H: i32 = 220;
const LIST_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_H: i32 = 30;
const BUTTON_Y: i32 = SUMMARY_Y + 20 + 12;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;
const LIST_COL_WIDTHS: [i32; 3] = [200, 200, 140];
/// ListView の幅のうち列に使えない分。枠（`WS_BORDER` の左右 1px）と縦スクロールバー
/// （96dpi の `SM_CXVSCROLL` = 17px）。列幅もこの余白も DPI で同率に伸びるため、論理座標で見ればよい。
///
/// 列幅の合計がこれを食うと、選択件数が表示域を越えて縦スクロールバーが出た瞬間に**横**
/// スクロールバーまで現れ、プレビューが 1 行ぶん潰れる。実行時には使わない（列幅は
/// [`LIST_COL_WIDTHS`] のまま渡す）不変条件なので、`list_columns_leave_room_for_scrollbar`
/// のためだけに置く。
#[cfg(test)]
const LIST_CHROME_W: i32 = 2 + 17;

/// 左ラベル列に置く文言の実測最大幅（96 DPI・Segoe UI Variable Text 14px・
/// `GetTextExtentPoint32W`）。英語の `Replace with:` が 79px で最長、日本語は `前置き:` の 42px。
///
/// [`LABEL_W`] を詰めるときの根拠として残す。文言を足す・変えるときはここも測り直すこと
/// （`label_column_has_headroom_for_longest_label` が [`LABEL_W`] との差を見る）。
#[cfg(test)]
const WIDEST_LABEL_PX: i32 = 79;

/// 連番の開始値・増分の上限。名前が非現実的に長くなるのを防ぐ。
const MAX_SEQ_VALUE: u64 = 999_999_999_999;
/// ゼロ埋め桁数（連番・桁揃えで共通）の上限。application 側にも最終防衛線として
/// [`crate::application::batch_rename::MAX_ZERO_PAD_WIDTH`] があり、こちらはそれより手前で
/// 入力を丸める。
const MAX_DIGIT_WIDTH: u64 = 12;
/// 「n 番目」で指定できる最大の n。
const MAX_NTH: u64 = 99;

const DEFAULT_SEQ_START: u64 = 1;
const DEFAULT_SEQ_STEP: u64 = 1;
const DEFAULT_SEQ_WIDTH: u64 = 3;
const DEFAULT_PAD_WIDTH: u64 = 2;
const DEFAULT_NTH: u64 = 1;

/// 衝突行の文字色（赤）。`COLORREF` は 0x00BBGGRR。
const CONFLICT_COLOR: COLORREF = COLORREF(0x0000_00C0);

/// ダイアログが適用する操作。相互排他で、選ばれた 1 つだけがルールになる。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Operation {
    /// 検索→置換（#935 の既定。パターンの読み方は [`SearchMode`] で切り替える #936）。
    Replace,
    /// 連番付与（#937）。
    Sequence,
    /// 既存数値の桁揃え（#937）。
    Pad,
    /// 大文字小文字変換（#938）。変換の種類は [`CaseMode`] で選ぶ。
    Case,
}

/// 選べる操作の全て。パラメーター行の出し分けと、操作を横断するテストの網羅に使う。
const ALL_OPERATIONS: [Operation; 4] = [
    Operation::Replace,
    Operation::Sequence,
    Operation::Pad,
    Operation::Case,
];

/// 操作ごとの「その操作のときだけ表示するコントロール」の ID 群。
///
/// `match` で引くことで、操作を足したときに ID 群を用意し忘れるとビルドが落ちる。
/// `show_controls(..., op == Operation::X)` を操作の数だけ並べていた形だと、行を書き忘れても
/// コンパイラもテストも気づかず、その操作を選んだときに前の操作のパラメーターが残る。
fn op_control_ids(op: Operation) -> &'static [i32] {
    match op {
        Operation::Replace => REPLACE_IDS,
        Operation::Sequence => SEQ_IDS,
        Operation::Pad => PAD_IDS,
        Operation::Case => CASE_IDS,
    }
}

/// ルール構築に必要な入力値だけを集めたもの。
///
/// HWND やフォントを持たないため単体でテストでき、コントロールの読み取り
/// （[`read_inputs`](DialogState::read_inputs)）とルールの組み立てを分離できる。
#[derive(Debug)]
struct RuleInputs {
    op: Operation,
    search: String,
    replace: String,
    /// 検索文字列の解釈方法（#936）。置換操作でのみ効く。
    mode: SearchMode,
    /// 大文字小文字を区別しない（#936）。置換操作でのみ効く。
    ignore_case: bool,
    seq_prefix: String,
    seq_suffix: String,
    seq_start: u64,
    seq_step: u64,
    seq_width: usize,
    /// 桁揃えの幅を「バッチ内の最大桁」に自動追従させるか。
    pad_auto: bool,
    /// `pad_auto` が false のときに使う固定桁数。
    pad_width: usize,
    pad_target: NumberTarget,
    /// 大文字小文字変換の種類（#938）。変換操作でのみ効く。
    case_mode: CaseMode,
}

impl Default for RuleInputs {
    fn default() -> Self {
        Self {
            op: Operation::Replace,
            search: String::new(),
            replace: String::new(),
            mode: SearchMode::Fixed,
            ignore_case: false,
            seq_prefix: String::new(),
            seq_suffix: String::new(),
            seq_start: DEFAULT_SEQ_START,
            seq_step: DEFAULT_SEQ_STEP,
            seq_width: DEFAULT_SEQ_WIDTH as usize,
            pad_auto: true,
            pad_width: DEFAULT_PAD_WIDTH as usize,
            pad_target: NumberTarget::All,
            case_mode: CaseMode::default(),
        }
    }
}

impl RuleInputs {
    /// 現在の入力から適用するルールを組み立てる。パターンが不正なら表示用メッセージを返す。
    ///
    /// 桁揃えの「自動」はバッチ全体を見ないと幅が決まらないため、ここで [`auto_pad_width`]
    /// を呼んで確定させてから [`PadNumbers`] に渡す（[`RenameRule::apply`] は 1 件ずつしか
    /// 見られない）。
    fn build_rule(
        &self,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
    ) -> Result<Box<dyn RenameRule>, String> {
        match self.op {
            Operation::Replace => build_replace_rule(&ReplaceSpec {
                mode: self.mode,
                search: self.search.clone(),
                replace: self.replace.clone(),
                case_insensitive: self.ignore_case,
            })
            .map_err(|e| e.message),
            Operation::Sequence => Ok(Box::new(SequenceNumber {
                prefix: self.seq_prefix.clone(),
                suffix: self.seq_suffix.clone(),
                start: self.seq_start,
                step: self.seq_step,
                width: self.seq_width,
            })),
            Operation::Pad => {
                let width = if self.pad_auto {
                    auto_pad_width(
                        items.iter().map(|(_, name)| name.as_str()),
                        scope,
                        self.pad_target,
                    )
                } else {
                    self.pad_width
                };
                Ok(Box::new(PadNumbers {
                    target: self.pad_target,
                    width,
                }))
            }
            Operation::Case => Ok(Box::new(ConvertCase {
                mode: self.case_mode,
            })),
        }
    }
}

/// エディットコントロールの現在のテキストを取得する。
fn edit_text(window: HWND, ctrl_id: i32) -> String {
    unsafe {
        let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
            return String::new();
        };
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

/// コントロールの表示テキストを差し替える。
fn set_control_text(window: HWND, ctrl_id: i32, text: &str) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

/// 数値入力欄のテキストを値へ変換する。空欄は `default`、`max` 超えは `max` に丸める。
///
/// 入力途中に欄が空になる・桁が伸びすぎるのは日常的に起きるため、エラーにせず必ず値を返す
/// （プレビューが止まったり、途中でダイアログが出たりしないようにする）。
fn parse_bounded(text: &str, default: u64, max: u64) -> u64 {
    let t = text.trim();
    if t.is_empty() {
        return default;
    }
    match t.parse::<u64>() {
        Ok(v) => v.min(max),
        // 全て数字なら `u64` を超えた入力なので上限へ。そうでなければ想定外なので既定値。
        Err(_) if t.chars().all(|c| c.is_ascii_digit()) => max,
        Err(_) => default,
    }
}

/// 数値入力欄を読んで値にする。
fn edit_number(window: HWND, ctrl_id: i32, default: u64, max: u64) -> u64 {
    parse_bounded(&edit_text(window, ctrl_id), default, max)
}

/// チェックボックス/ラジオが選択状態か。オートチェックボックスは通知が届いた時点で
/// 状態が反転済みなので、内部フラグを反転させるのではなくコントロールの実状態を読む
/// （通知が重複しても結果がずれない）。
fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        GetDlgItem(Some(window), ctrl_id)
            .map(|c| SendMessageW(c, BM_GETCHECK, None, None).0 as usize == BST_CHECKED)
            .unwrap_or(false)
    }
}

/// ボタン（ラジオ/チェック）のチェック状態を設定する。
fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
    unsafe {
        if let Ok(c) = GetDlgItem(Some(window), ctrl_id) {
            SendMessageW(
                c,
                BM_SETCHECK,
                Some(WPARAM(if checked { BST_CHECKED } else { 0 })),
                None,
            );
        }
    }
}

/// 指定 ID 群の表示/非表示を切り替える。
fn show_controls(window: HWND, ids: &[i32], visible: bool) {
    let cmd = if visible { SW_SHOW } else { SW_HIDE };
    for &ctrl_id in ids {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = ShowWindow(ctrl, cmd);
            }
        }
    }
}

/// 指定 ID の有効/無効を切り替える。
fn enable_control(window: HWND, ctrl_id: i32, enabled: bool) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
            let _ = EnableWindow(ctrl, enabled);
        }
    }
}

/// 操作に対応するラジオボタンのコントロール ID。
fn op_ctrl_id(op: Operation) -> i32 {
    match op {
        Operation::Replace => ID_OP_REPLACE,
        Operation::Sequence => ID_OP_SEQUENCE,
        Operation::Pad => ID_OP_PAD,
        Operation::Case => ID_OP_CASE,
    }
}

/// 大文字小文字変換の種類に対応するラジオボタンのコントロール ID（#938）。
fn case_mode_ctrl_id(mode: CaseMode) -> i32 {
    match mode {
        CaseMode::Upper => ID_CASE_MODE_UPPER,
        CaseMode::Lower => ID_CASE_MODE_LOWER,
        CaseMode::Title => ID_CASE_MODE_TITLE,
    }
}

/// 検索モードに対応するラジオボタンのコントロール ID。
fn mode_ctrl_id(mode: SearchMode) -> i32 {
    match mode {
        SearchMode::Fixed => ID_MODE_FIXED,
        SearchMode::Wildcard => ID_MODE_WILDCARD,
        SearchMode::Regex => ID_MODE_REGEX,
    }
}

/// 桁揃えの対象に対応するラジオボタンのコントロール ID。
fn pad_target_ctrl_id(target: NumberTarget) -> i32 {
    match target {
        NumberTarget::All => ID_PAD_TARGET_ALL,
        NumberTarget::First => ID_PAD_TARGET_FIRST,
        NumberTarget::Last => ID_PAD_TARGET_LAST,
        NumberTarget::Nth(_) => ID_PAD_TARGET_NTH,
    }
}

/// 「n 番目」欄に入れる値。対象が `Nth` ならその n、それ以外は既定値。
fn pad_nth_value(target: NumberTarget) -> u64 {
    match target {
        NumberTarget::Nth(n) => n as u64,
        _ => DEFAULT_NTH,
    }
}

/// 選択中の操作をラジオの実状態から読む。どれも立っていなければ既定の置換。
fn read_op(window: HWND) -> Operation {
    ALL_OPERATIONS
        .into_iter()
        .find(|&op| is_checked(window, op_ctrl_id(op)))
        .unwrap_or(Operation::Replace)
}

/// 選択中の変換の種類をラジオの実状態から読む。どれも立っていなければ既定の大文字（#938）。
fn read_case_mode(window: HWND) -> CaseMode {
    [CaseMode::Lower, CaseMode::Title]
        .into_iter()
        .find(|&m| is_checked(window, case_mode_ctrl_id(m)))
        .unwrap_or(CaseMode::Upper)
}

/// 選択中の検索モードをラジオの実状態から読む。どれも立っていなければ既定の固定文字列。
fn read_mode(window: HWND) -> SearchMode {
    [SearchMode::Wildcard, SearchMode::Regex]
        .into_iter()
        .find(|&m| is_checked(window, mode_ctrl_id(m)))
        .unwrap_or(SearchMode::Fixed)
}

/// 桁揃えの対象ラジオ（＋「n 番目」の値）を読み取る。
fn read_pad_target(window: HWND) -> NumberTarget {
    if is_checked(window, ID_PAD_TARGET_FIRST) {
        NumberTarget::First
    } else if is_checked(window, ID_PAD_TARGET_LAST) {
        NumberTarget::Last
    } else if is_checked(window, ID_PAD_TARGET_NTH) {
        NumberTarget::Nth(edit_number(window, ID_PAD_NTH_EDIT, DEFAULT_NTH, MAX_NTH) as usize)
    } else {
        NumberTarget::All
    }
}

/// 対象フォルダーを 1 度だけ列挙し、既存パスの集合（`case` で正規化）を作る。
///
/// 全項目が同一フォルダー配下でなければ `None`（この UI の対象は「カレントフォルダー内の選択
/// ファイル」なので通常は同一だが、そうでない入力を静かに誤判定しないため）。列挙に失敗した
/// 場合も `None` を返し、呼び出し側は `fs.exists` の逐次問い合わせへ落ちる。
///
/// 集合はダイアログを開いた時点のスナップショットで、表示中に外部でファイルが増減しても
/// 追随しない。プレビューの衝突表示が実態とずれ得るが、実行時の `rename` 自体は失敗として
/// 通常のエラー経路に乗るため、取り返しのつかない結果にはならない。
///
/// `case` が [`NameEquivalence::Exact`] のとき、集合は**サーバーが返した実表記の完全一致**で
/// 引かれる（#970）。そのため大小非区別の実体（Windows 上でホストされた WebDAV/FTP 等）を
/// 相手にしても、`readme.txt` しか列挙されなければ `README.TXT` への改名は衝突にならず、
/// 従来どおり実行できる。宣言と実体がずれたときに誤検出が出るのは
/// [`fs.exists`](FileSystem::exists) へ落ちるフォールバック側だけで、そちらはサーバー自身の
/// 大小解釈に従う。
///
/// トレードオフ（判断の記録）: 入力のたびの「選択件数 × `exists`」を、開くとき 1 回の
/// 「フォルダー全列挙」へ移し替えている。巨大フォルダーで少数だけ選んだ場合はこの 1 回が
/// 逆に重くなるが、(1) そのフォルダーは直前に一覧表示で同等の列挙を済ませている、
/// (2) 重い側が 1 回きりで入力操作には乗らない、の 2 点から全列挙で一律に扱う。件数で
/// 経路を切り替える案は分岐が増えるわりに得が小さいため採らない。
fn collect_existing(
    fs: &Arc<dyn FileSystem>,
    items: &[(PathBuf, String)],
    case: NameEquivalence,
) -> Option<HashSet<String>> {
    let parent = items.first()?.0.parent()?.to_path_buf();
    if items
        .iter()
        .any(|(p, _)| p.parent() != Some(parent.as_path()))
    {
        return None;
    }
    let entries = crate::domain::file_system::collect_directory(fs.as_ref(), &parent).ok()?;
    Some(entries.iter().map(|item| case.key(&item.path)).collect())
}

/// プランを実行してよいか。変更対象が 1 件以上あり、かつ衝突が 1 件も無いときだけ実行を許す。
///
/// 衝突を抱えたまま実行して一部だけ改名される状態を作らせないための、実行ボタンの有効条件
/// （#935 受け入れ条件）。
fn plan_can_execute(plan: &RenamePlan) -> bool {
    plan.has_applicable() && !plan.has_conflicts()
}

/// 実行ボタンの有効条件。[`plan_can_execute`] に加え、検索パターン自体が不正な間は
/// 実行させない（#936）。パターンが不正なときはプランを空にしているので実質は重複した
/// 判定だが、「不正なパターンでは実行しない」条件を状態から直接読めるようにしておく。
fn can_execute_state(pattern_error: Option<&String>, plan: &RenamePlan) -> bool {
    pattern_error.is_none() && plan_can_execute(plan)
}

/// 「拡張子も対象にする」チェックの文言。操作で意味が変わるため出し分ける（#937）。
///
/// 置換・桁揃えでは「拡張子も変換対象に含める」だが、連番では元の名前を捨てて合成するため
/// **拡張子が消える**。同じ文言のままだと、生成名としては妥当で衝突検出にも掛からないまま
/// 拡張子を一括で失う導線になるので、連番のときだけ文言を変えて意図を明示する。
fn ext_check_label(op: Operation) -> String {
    match op {
        Operation::Sequence => crate::fl!("batch-rename-replace-extension"),
        _ => crate::fl!("batch-rename-include-extension"),
    }
}

/// プラン 1 項目の状態を表示文字列にする。
fn status_text(status: &EntryStatus) -> String {
    match status {
        EntryStatus::Ok => crate::fl!("batch-rename-status-ok"),
        EntryStatus::Unchanged => crate::fl!("batch-rename-status-unchanged"),
        EntryStatus::Conflict(ConflictKind::DuplicateInBatch) => {
            crate::fl!("batch-rename-status-duplicate")
        }
        EntryStatus::Conflict(ConflictKind::ExistsOnDisk) => {
            crate::fl!("batch-rename-status-exists")
        }
        EntryStatus::Conflict(ConflictKind::Invalid) => crate::fl!("batch-rename-status-invalid"),
    }
}

struct DialogState {
    /// リネーム対象の `(パス, 表示名)`。呼び出し側の選択順（＝一覧のソート順）を保つ。
    /// 連番の採番順はこの並びに従う。
    items: Vec<(PathBuf, String)>,
    /// 既存ファイル衝突の判定に使う FS。[`existing`](Self::existing) を作れなかったときの
    /// フォールバック（1 件ずつ `exists` を問い合わせる）に使う。
    fs: Arc<dyn FileSystem>,
    /// 対象 FS がパスの大小を区別するか（#970）。[`existing`](Self::existing) の集合を作った
    /// ときと同じ値を [`build_plan`] へ渡し、衝突判定のキーを一致させる。
    case: NameEquivalence,
    /// 対象フォルダーの既存パス集合（[`case`](Self::case) で正規化済み）。
    ///
    /// 既存ファイル衝突の判定を**ダイアログを開いた時点の 1 回の列挙**で賄うためのキャッシュ。
    /// 入力 1 文字ごとに選択件数ぶんの `fs.exists` を UI スレッドで叩くと、大量選択や
    /// ネットワーク FS（`sftp://` / `ftp://` / クラウド）で入力が固まるため事前に読む。
    /// 列挙できなかった場合（対象が複数フォルダーにまたがる・列挙失敗）は `None` とし、
    /// 従来どおり `fs.exists` へ落とす。
    existing: Option<HashSet<String>>,
    /// 操作とそのパラメーター。コントロールから毎回読み直す。
    inputs: RuleInputs,
    scope: ExtensionScope,
    /// 直近に表示切替を適用した操作。同じ操作の間は `ShowWindow` を呼ばないためのメモ
    /// （表示が変わるのは操作ラジオを押したときだけで、入力 1 文字ごとには変わらない）。
    shown_op: Option<Operation>,
    /// パターンが不正でルールを構築できなかったときの表示用メッセージ（#936）。
    /// `Some` の間はプランを空にし、サマリ欄へ理由を出して実行を抑止する。
    pattern_error: Option<String>,
    /// 直近に算出したプラン。プレビュー表示と OK 時の戻り値を兼ねる。
    plan: RenamePlan,
    /// OK で確定したプラン。キャンセル時は `None` のまま。
    result: Option<RenamePlan>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        // ラジオの 2 個目以降を除く全コントロールに `WS_GROUP` を付ける。直前がラジオ群の
        // とき、次のコントロールでグループを終端しないと自動ラジオの相互排他が後続の
        // ラジオ/チェックまで及ぶ（#936 の罠）。終端箇所を個別に覚える代わりに
        // 「継続ラジオ以外は必ず付ける」を規則にして漏れを防ぐ。
        let label = |text: &str, x: i32, y: i32, w: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .text(text)
                .style(WS_CHILD | WS_VISIBLE | WS_GROUP)
                .rect(x, y + 4, w, 20)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };
        let edit_style = WINDOW_STYLE(
            WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_GROUP.0 | ES_AUTOHSCROLL as u32,
        );
        let number_style = WINDOW_STYLE(edit_style.0 | ES_NUMBER as u32);
        let edit = |text: &str,
                    slot: (i32, i32),
                    y: i32,
                    ctrl_id: i32,
                    style: WINDOW_STYLE|
         -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("EDIT"))
                .text(text)
                .style(style)
                .rect(FIELD_X + slot.0, y, slot.1, ROW_H)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };
        // ラジオ群の先頭だけ `WS_GROUP`、2 つ目以降は素の自動ラジオにする
        // （矢印キーで群内を移動でき、Tab は群をまたがない Win32 の作法）。
        //
        // スロットとラジオは `zip` で組む。添字引きだと、スロット表を伸ばさずにラジオを足した
        // ときに範囲外で落ちるか、スライスして渡している行（桁揃えの 2 行目は 5 番目が
        // 「n 番目」の EDIT 用）で黙って隣のスロットを食う。長さ不一致は debug ビルドで落とす。
        let radios =
            |y: i32, slots: &[(i32, i32)], entries: &[(i32, String)]| -> anyhow::Result<()> {
                debug_assert_eq!(
                    slots.len(),
                    entries.len(),
                    "ラジオの数とスロット数が一致しない"
                );
                for (i, ((ctrl_id, text), (dx, width))) in entries.iter().zip(slots).enumerate() {
                    let mut style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON);
                    if i == 0 {
                        style |= WS_GROUP;
                    }
                    let builder = ControlBuilder::new(window, dpi)
                        .class(w!("BUTTON"))
                        .text(text)
                        .style(style)
                        .rect(FIELD_X + dx, y + 2, *width, 20)
                        .id(*ctrl_id);
                    let builder = if i == 0 {
                        builder
                    } else {
                        builder.no_tab_stop(NoTabStop::RadioGroupMember)
                    };
                    builder.build()?;
                }
                Ok(())
            };
        let check = |text: &str, slot: (i32, i32), y: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WINDOW_STYLE(
                    WS_CHILD.0 | WS_VISIBLE.0 | WS_GROUP.0 | BS_AUTOCHECKBOX as u32,
                ))
                .rect(FIELD_X + slot.0, y + 2, slot.1, 20)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };

        // ---- 操作の選択（常時表示） ----
        label(
            &crate::fl!("batch-rename-op-label"),
            MARGIN_H,
            OP_Y,
            LABEL_W,
            ID_OP_LABEL,
        )?;
        radios(
            OP_Y,
            &OP_RADIOS,
            &[
                (ID_OP_REPLACE, crate::fl!("batch-rename-op-replace")),
                (ID_OP_SEQUENCE, crate::fl!("batch-rename-op-sequence")),
                (ID_OP_PAD, crate::fl!("batch-rename-op-pad")),
                (ID_OP_CASE, crate::fl!("batch-rename-op-case")),
            ],
        )?;

        // ---- 置換のパラメーター ----
        label(
            &crate::fl!("batch-rename-search-label"),
            MARGIN_H,
            ROW1_Y,
            LABEL_W,
            ID_SEARCH_LABEL,
        )?;
        edit(
            &self.inputs.search,
            (0, FIELD_W),
            ROW1_Y,
            ID_SEARCH_EDIT,
            edit_style,
        )?;
        label(
            &crate::fl!("batch-rename-replace-label"),
            MARGIN_H,
            ROW2_Y,
            LABEL_W,
            ID_REPLACE_LABEL,
        )?;
        edit(
            &self.inputs.replace,
            (0, FIELD_W),
            ROW2_Y,
            ID_REPLACE_EDIT,
            edit_style,
        )?;
        label(
            &crate::fl!("batch-rename-mode-label"),
            MARGIN_H,
            MODE_Y,
            LABEL_W,
            ID_MODE_LABEL,
        )?;
        radios(
            MODE_Y,
            &MODE_RADIOS,
            &[
                (ID_MODE_FIXED, crate::fl!("batch-rename-mode-fixed")),
                (ID_MODE_WILDCARD, crate::fl!("batch-rename-mode-wildcard")),
                (ID_MODE_REGEX, crate::fl!("batch-rename-mode-regex")),
            ],
        )?;

        // ---- 連番のパラメーター ----
        label(
            &crate::fl!("batch-rename-seq-prefix"),
            MARGIN_H,
            ROW1_Y,
            LABEL_W,
            ID_SEQ_PREFIX_LABEL,
        )?;
        edit(
            &self.inputs.seq_prefix,
            SEQ_ROW1_SLOTS[0],
            ROW1_Y,
            ID_SEQ_PREFIX_EDIT,
            edit_style,
        )?;
        label(
            &crate::fl!("batch-rename-seq-suffix"),
            FIELD_X + SEQ_ROW1_SLOTS[1].0,
            ROW1_Y,
            SEQ_ROW1_SLOTS[1].1,
            ID_SEQ_SUFFIX_LABEL,
        )?;
        edit(
            &self.inputs.seq_suffix,
            SEQ_ROW1_SLOTS[2],
            ROW1_Y,
            ID_SEQ_SUFFIX_EDIT,
            edit_style,
        )?;

        label(
            &crate::fl!("batch-rename-seq-start"),
            MARGIN_H,
            ROW2_Y,
            LABEL_W,
            ID_SEQ_START_LABEL,
        )?;
        edit(
            &self.inputs.seq_start.to_string(),
            SEQ_ROW2_SLOTS[0],
            ROW2_Y,
            ID_SEQ_START_EDIT,
            number_style,
        )?;
        label(
            &crate::fl!("batch-rename-seq-step"),
            FIELD_X + SEQ_ROW2_SLOTS[1].0,
            ROW2_Y,
            SEQ_ROW2_SLOTS[1].1,
            ID_SEQ_STEP_LABEL,
        )?;
        edit(
            &self.inputs.seq_step.to_string(),
            SEQ_ROW2_SLOTS[2],
            ROW2_Y,
            ID_SEQ_STEP_EDIT,
            number_style,
        )?;
        label(
            &crate::fl!("batch-rename-seq-width"),
            FIELD_X + SEQ_ROW2_SLOTS[3].0,
            ROW2_Y,
            SEQ_ROW2_SLOTS[3].1,
            ID_SEQ_WIDTH_LABEL,
        )?;
        edit(
            &self.inputs.seq_width.to_string(),
            SEQ_ROW2_SLOTS[4],
            ROW2_Y,
            ID_SEQ_WIDTH_EDIT,
            number_style,
        )?;

        // ---- 桁揃えのパラメーター ----
        label(
            &crate::fl!("batch-rename-pad-width"),
            MARGIN_H,
            ROW1_Y,
            LABEL_W,
            ID_PAD_WIDTH_LABEL,
        )?;
        check(
            &crate::fl!("batch-rename-pad-auto"),
            PAD_ROW1_SLOTS[0],
            ROW1_Y,
            ID_PAD_AUTO_CHECK,
        )?;
        edit(
            &self.inputs.pad_width.to_string(),
            PAD_ROW1_SLOTS[1],
            ROW1_Y,
            ID_PAD_WIDTH_EDIT,
            number_style,
        )?;

        label(
            &crate::fl!("batch-rename-pad-target"),
            MARGIN_H,
            ROW2_Y,
            LABEL_W,
            ID_PAD_TARGET_LABEL,
        )?;
        radios(
            ROW2_Y,
            &PAD_ROW2_SLOTS[..4],
            &[
                (ID_PAD_TARGET_ALL, crate::fl!("batch-rename-pad-target-all")),
                (
                    ID_PAD_TARGET_FIRST,
                    crate::fl!("batch-rename-pad-target-first"),
                ),
                (
                    ID_PAD_TARGET_LAST,
                    crate::fl!("batch-rename-pad-target-last"),
                ),
                (ID_PAD_TARGET_NTH, crate::fl!("batch-rename-pad-target-nth")),
            ],
        )?;
        edit(
            &pad_nth_value(self.inputs.pad_target).to_string(),
            PAD_ROW2_SLOTS[4],
            ROW2_Y,
            ID_PAD_NTH_EDIT,
            number_style,
        )?;

        // ---- 大文字小文字変換のパラメーター（#938） ----
        label(
            &crate::fl!("batch-rename-case-label"),
            MARGIN_H,
            ROW1_Y,
            LABEL_W,
            ID_CASE_MODE_LABEL,
        )?;
        radios(
            ROW1_Y,
            &CASE_MODE_RADIOS,
            &[
                (ID_CASE_MODE_UPPER, crate::fl!("batch-rename-case-upper")),
                (ID_CASE_MODE_LOWER, crate::fl!("batch-rename-case-lower")),
                (ID_CASE_MODE_TITLE, crate::fl!("batch-rename-case-title")),
            ],
        )?;

        // ---- 共通のチェックボックス ----
        check(
            &ext_check_label(self.inputs.op),
            CHECK_COLUMNS[0],
            CHECK_Y,
            ID_EXT_CHECK,
        )?;
        check(
            &crate::fl!("batch-rename-ignore-case"),
            CHECK_COLUMNS[1],
            CHECK_Y,
            ID_CASE_CHECK,
        )?;

        let lv_style =
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_GROUP.0 | LVS_REPORT);
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(lv_style.0 | LVS_SHOWSELALWAYS))
            .rect(MARGIN_H, LIST_Y, LIST_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;

        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("batch-rename-col-old"),
                    crate::fl!("batch-rename-col-new"),
                    crate::fl!("batch-rename-col-status"),
                ];
                for (i, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        cx: s(LIST_COL_WIDTHS[i], dpi),
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    SendMessageW(
                        lv,
                        LVM_INSERTCOLUMNW,
                        Some(WPARAM(i)),
                        Some(LPARAM(&mut col as *mut _ as isize)),
                    );
                }
            }
        }

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WS_GROUP)
            .rect(MARGIN_H, SUMMARY_Y, LIST_W, 20)
            .id(ID_SUMMARY)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let btn_y = s(BUTTON_Y, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("batch-rename-execute"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_GROUP.0 | BS_DEFPUSHBUTTON as u32,
            ))
            .rect_raw(btn_xs[0], btn_y, s(96, dpi), s(BUTTON_H, dpi))
            .id(id::ID_OK)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("batch-rename-cancel"))
            .style(WS_CHILD | WS_VISIBLE | WS_GROUP)
            .rect_raw(btn_xs[1], btn_y, s(96, dpi), s(BUTTON_H, dpi))
            .id(id::ID_CANCEL)
            .build()?;

        // 既定の選択状態をコントロールへ反映する（以後は読み取りのみ）。いずれも
        // [`RuleInputs`] から導出する。ID を直書きすると、既定値を変えても
        // `read_inputs` がコントロール側を読み直すため黙って無視される。
        set_checked(window, op_ctrl_id(self.inputs.op), true);
        set_checked(window, mode_ctrl_id(self.inputs.mode), true);
        set_checked(window, ID_PAD_AUTO_CHECK, self.inputs.pad_auto);
        set_checked(window, pad_target_ctrl_id(self.inputs.pad_target), true);
        set_checked(window, case_mode_ctrl_id(self.inputs.case_mode), true);

        DialogHelper::apply_font_to_controls(window, ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    /// 全コントロールを読み直して [`RuleInputs`] と [`scope`](Self::scope) を更新する。
    ///
    /// 変更されたコントロールだけを見る代わりに毎回まとめて読むのは、通知元ごとの分岐を
    /// 増やさないため。読み取りはローカルなウィンドウテキスト取得だけで I/O を伴わない。
    fn read_inputs(&mut self, window: HWND) {
        self.inputs.op = read_op(window);
        self.inputs.search = edit_text(window, ID_SEARCH_EDIT);
        self.inputs.replace = edit_text(window, ID_REPLACE_EDIT);
        self.inputs.mode = read_mode(window);
        self.inputs.ignore_case = is_checked(window, ID_CASE_CHECK);
        self.inputs.seq_prefix = edit_text(window, ID_SEQ_PREFIX_EDIT);
        self.inputs.seq_suffix = edit_text(window, ID_SEQ_SUFFIX_EDIT);
        self.inputs.seq_start =
            edit_number(window, ID_SEQ_START_EDIT, DEFAULT_SEQ_START, MAX_SEQ_VALUE);
        self.inputs.seq_step =
            edit_number(window, ID_SEQ_STEP_EDIT, DEFAULT_SEQ_STEP, MAX_SEQ_VALUE);
        self.inputs.seq_width = edit_number(
            window,
            ID_SEQ_WIDTH_EDIT,
            DEFAULT_SEQ_WIDTH,
            MAX_DIGIT_WIDTH,
        ) as usize;
        self.inputs.pad_auto = is_checked(window, ID_PAD_AUTO_CHECK);
        self.inputs.pad_width = edit_number(
            window,
            ID_PAD_WIDTH_EDIT,
            DEFAULT_PAD_WIDTH,
            MAX_DIGIT_WIDTH,
        ) as usize;
        self.inputs.pad_target = read_pad_target(window);
        self.inputs.case_mode = read_case_mode(window);
        self.scope = if is_checked(window, ID_EXT_CHECK) {
            ExtensionScope::FullName
        } else {
            ExtensionScope::Stem
        };
    }

    /// 選択中の操作に応じてパラメーター行を出し分け、意味を持たない欄を無効化する。
    ///
    /// `ShowWindow` と文言差し替えは操作が変わったときだけ行う（入力 1 文字ごとに走る
    /// 経路なので、変化が無いのに全コントロールへメッセージを撒かない）。
    fn apply_op_visibility(&mut self, window: HWND) {
        let op = self.inputs.op;
        if self.shown_op != Some(op) {
            for other in ALL_OPERATIONS {
                show_controls(window, op_control_ids(other), other == op);
            }
            set_control_text(window, ID_EXT_CHECK, &ext_check_label(op));
            self.shown_op = Some(op);
        }
        // 自動桁揃えの間は固定桁数を使わない。「n 番目」の値も対象が Nth のときだけ効く。
        enable_control(window, ID_PAD_WIDTH_EDIT, !self.inputs.pad_auto);
        enable_control(
            window,
            ID_PAD_NTH_EDIT,
            matches!(self.inputs.pad_target, NumberTarget::Nth(_)),
        );
    }

    /// 現在の入力からプランを算出し直す。
    ///
    /// 既存ファイル衝突の判定は、可能なら事前列挙した [`existing`](Self::existing) の集合引きで
    /// 済ませ、I/O を伴わないようにする（入力のたびに走るため）。集合を作れなかったときのみ
    /// `fs.exists` へ落とす。
    ///
    /// パターンが不正（正規表現モードで構文エラー）なら、プランを空にして
    /// [`pattern_error`](Self::pattern_error) を立てる。入力途中は不正な状態を通るのが普通なので
    /// ダイアログは出さず、サマリ欄の表示と実行ボタンの無効化だけで知らせる（#936）。
    fn recompute(&mut self) {
        let rule = match self.inputs.build_rule(&self.items, self.scope) {
            Ok(rule) => {
                self.pattern_error = None;
                rule
            }
            Err(message) => {
                self.pattern_error = Some(message);
                self.plan = RenamePlan::default();
                return;
            }
        };
        let case = self.case;
        let plan = match &self.existing {
            Some(set) => build_plan(&self.items, rule.as_ref(), self.scope, case, |p| {
                set.contains(&case.key(p))
            }),
            None => {
                let fs = &self.fs;
                build_plan(&self.items, rule.as_ref(), self.scope, case, |p| {
                    fs.exists(p)
                })
            }
        };
        self.plan = plan;
    }

    fn refresh_list(&self, window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
            for (row, entry) in self.plan.entries.iter().enumerate() {
                let cols = [
                    entry.old_name.clone(),
                    entry.new_name.clone(),
                    status_text(&entry.status),
                ];
                for (col_idx, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row as i32,
                        iSubItem: col_idx as i32,
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        cchTextMax: wide.len() as i32,
                        ..Default::default()
                    };
                    let msg = if col_idx == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        lv,
                        msg,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
        }
    }

    /// 件数サマリ（パターンが不正ならその理由）を更新し、実行ボタンの有効/無効を決める。
    ///
    /// 実行できるのは「パターンが正しく、変更対象が 1 件以上あり、かつ衝突が 1 件も無い」
    /// ときだけ。衝突を抱えたまま実行して一部だけ改名される状態を作らせない（#935 受け入れ条件）。
    fn refresh_summary(&self, window: HWND) {
        let summary = match &self.pattern_error {
            Some(detail) => crate::fl!("batch-rename-invalid-pattern", detail = detail.as_str()),
            None => {
                let changed = self.plan.applicable().count();
                let conflicts = self
                    .plan
                    .entries
                    .iter()
                    .filter(|e| matches!(e.status, EntryStatus::Conflict(_)))
                    .count();
                crate::fl!(
                    "batch-rename-summary",
                    changed = changed,
                    conflicts = conflicts
                )
            }
        };
        set_control_text(window, ID_SUMMARY, &summary);
        unsafe {
            if let Ok(btn) = GetDlgItem(Some(window), id::ID_OK) {
                let _ = EnableWindow(btn, self.can_execute());
            }
        }
    }

    /// 実行可能か（パターンが正しく、変更対象があり衝突が無い）。
    fn can_execute(&self) -> bool {
        can_execute_state(self.pattern_error.as_ref(), &self.plan)
    }

    /// コントロールを読み直し、表示切替とプレビュー再描画までを一括で行う。
    fn refresh_preview(&mut self, window: HWND) {
        self.read_inputs(window);
        self.apply_op_visibility(window);
        self.recompute();
        self.refresh_list(window);
        self.refresh_summary(window);
    }

    /// ListView の行描画で、衝突行の文字色を赤にする（NM_CUSTOMDRAW）。
    fn on_custom_draw(&self, lparam: LPARAM) -> LRESULT {
        let cd = unsafe { &mut *(lparam.0 as *mut NMLVCUSTOMDRAW) };
        match cd.nmcd.dwDrawStage {
            CDDS_PREPAINT => LRESULT(CDRF_NOTIFYITEMDRAW as isize),
            CDDS_ITEMPREPAINT => {
                let row = cd.nmcd.dwItemSpec;
                if let Some(entry) = self.plan.entries.get(row)
                    && matches!(entry.status, EntryStatus::Conflict(_))
                {
                    cd.clrText = CONFLICT_COLOR;
                    return LRESULT(CDRF_NEWFONT as isize);
                }
                LRESULT(CDRF_DODEFAULT as isize)
            }
            _ => LRESULT(CDRF_DODEFAULT as isize),
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("BatchRenameDialog: failed to create controls: {}", e);
            return LRESULT(-1);
        }
        self.refresh_preview(window);
        unsafe {
            if let Ok(edit) = GetDlgItem(Some(window), ID_SEARCH_EDIT) {
                let _ = SetFocus(Some(edit));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id_val: i32) -> LRESULT {
        match id_val {
            // オートラジオ/チェックは通知前に状態が反転済み。実際の状態を読んでから
            // 組み立てるので、通知が重複しても結果は変わらない。
            v if TOGGLE_IDS.contains(&v) => {
                self.refresh_preview(window);
            }
            id::ID_OK => {
                // Enter キーは既定ボタンが無効でも WM_COMMAND(IDOK) を届けうるため、
                // 実行可否をここで必ず再確認する。
                if self.can_execute() {
                    self.result = Some(self.plan.clone());
                    DialogHelper::restore_parent_and_close(window);
                }
            }
            id::ID_CANCEL => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        // 入力のたびにプランを再計算してプレビューを更新する。`dialog_wnd_proc` の
        // `on_command` は通知コードを落として id だけを渡すため、EN_CHANGE はここで拾う。
        if message == WM_COMMAND {
            let ctrl_id = (wparam.0 & 0xFFFF) as i32;
            let notify = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if notify == EN_CHANGE && EDIT_IDS.contains(&ctrl_id) {
                self.refresh_preview(window);
                return Some(LRESULT(0));
            }
            return None;
        }
        if message == WM_NOTIFY {
            let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
            if hdr.idFrom == ID_LISTVIEW as usize && hdr.code == NM_CUSTOMDRAW {
                return Some(self.on_custom_draw(lparam));
            }
            return None;
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_Y - 12, self.dpi))
    }
}

pub struct BatchRenameDialog;

impl BatchRenameDialog {
    /// 一括リネームダイアログをモーダルで表示し、実行が選ばれたらそのプランを返す。
    ///
    /// `items` は `(パス, 表示名)` の列で、`FileOperationController::get_selected_items` の
    /// 戻り値をそのまま渡せる。一覧の表示順で並んでいるため、連番はこの順で採番される。
    /// `fs` は既存ファイル衝突の判定に使う。
    pub fn show(
        parent: HWND,
        items: Vec<(PathBuf, String)>,
        fs: Arc<dyn FileSystem>,
        h_font: HFONT,
    ) -> Option<RenamePlan> {
        if items.is_empty() {
            return None;
        }
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        // 衝突判定のキーは対象 FS の大小区別に従う（#970）。スナップショットの集合も
        // プラン算出も同じ値で正規化しないと、大小違いの既存ファイルを取りこぼす。
        let case = fs.name_equivalence();
        // 既存衝突判定用のスナップショットは、ウィンドウを作る前に 1 度だけ取る。
        let existing = collect_existing(&fs, &items, case);
        let state = Rc::new(RefCell::new(DialogState {
            items,
            fs,
            case,
            existing,
            inputs: RuleInputs::default(),
            scope: ExtensionScope::Stem,
            shown_op: None,
            pattern_error: None,
            plan: RenamePlan::default(),
            result: None,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);
        let title = crate::fl!("batch-rename-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerBatchRenameDialog"),
            title: &title,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                DialogHelper::run_modal_loop(parent, hwnd);
                // モーダルループを抜けた後に `Rc` を回収し、確定したプランを取り出す。
                // 借用ガードを内側ブロックに閉じ込め、`state` の破棄より先に解放する。
                let state = unsafe { Rc::from_raw(state_ptr) };
                {
                    let mut st = state.borrow_mut();
                    st.result.take()
                }
            }
            Err(e) => {
                log::error!("BatchRenameDialog: failed to create window: {}", e);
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
    use crate::application::batch_rename::RenamePlanEntry;

    fn entry(status: EntryStatus) -> RenamePlanEntry {
        RenamePlanEntry {
            old_path: PathBuf::from("C:\\d\\a.txt"),
            old_name: "a.txt".to_string(),
            new_name: "b.txt".to_string(),
            new_path: PathBuf::from("C:\\d\\b.txt"),
            status,
        }
    }

    fn items(names: &[&str]) -> Vec<(PathBuf, String)> {
        names
            .iter()
            .map(|n| (PathBuf::from(format!("C:\\d\\{n}")), n.to_string()))
            .collect()
    }

    /// 状態表示は全バリアントを網羅し、未対応で空文字になる列を作らない。
    #[test]
    fn status_text_covers_all_variants() {
        let variants = [
            EntryStatus::Ok,
            EntryStatus::Unchanged,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch),
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk),
            EntryStatus::Conflict(ConflictKind::Invalid),
        ];
        for v in variants {
            assert!(!status_text(&v).is_empty(), "{v:?} の表示文字列が空");
        }
    }

    /// 実行可否: 変更対象があり衝突が無いときだけ true。
    #[test]
    fn can_execute_requires_applicable_and_no_conflict() {
        let make = |entries: Vec<RenamePlanEntry>| RenamePlan { entries };

        // 変更対象あり・衝突なし → 実行可。
        assert!(plan_can_execute(&make(vec![entry(EntryStatus::Ok)])));

        // 変更対象なし（全件 Unchanged）→ 実行不可。
        assert!(!plan_can_execute(&make(vec![entry(
            EntryStatus::Unchanged
        )])));

        // 衝突が 1 件でもあれば、他に変更対象があっても実行不可。
        assert!(!plan_can_execute(&make(vec![
            entry(EntryStatus::Ok),
            entry(EntryStatus::Conflict(ConflictKind::DuplicateInBatch)),
        ])));

        // 空プラン → 実行不可。
        assert!(!plan_can_execute(&make(vec![])));
    }

    /// パターンが不正な間は、たとえプラン側が実行可能に見えても実行させない（#936）。
    #[test]
    fn can_execute_is_blocked_while_pattern_is_invalid() {
        let plan = RenamePlan {
            entries: vec![entry(EntryStatus::Ok)],
        };
        assert!(can_execute_state(None, &plan));

        let err = "unclosed group".to_string();
        assert!(!can_execute_state(Some(&err), &plan));
    }

    /// 操作・検索モード・桁揃え対象とラジオのコントロール ID が 1 対 1 に対応する。
    /// 対応が崩れると切り替えてもプレビューが変わらない（無言の不一致）。
    #[test]
    fn radio_ctrl_ids_are_distinct_per_variant() {
        let op_ids: Vec<i32> = ALL_OPERATIONS.into_iter().map(op_ctrl_id).collect();
        let mode_ids: Vec<i32> = [SearchMode::Fixed, SearchMode::Wildcard, SearchMode::Regex]
            .into_iter()
            .map(mode_ctrl_id)
            .collect();
        let target_ids: Vec<i32> = [
            NumberTarget::All,
            NumberTarget::First,
            NumberTarget::Last,
            NumberTarget::Nth(1),
        ]
        .into_iter()
        .map(pad_target_ctrl_id)
        .collect();
        let case_ids: Vec<i32> = [CaseMode::Upper, CaseMode::Lower, CaseMode::Title]
            .into_iter()
            .map(case_mode_ctrl_id)
            .collect();
        for ids in [&op_ids, &mode_ids, &target_ids, &case_ids] {
            let unique: HashSet<i32> = ids.iter().copied().collect();
            assert_eq!(unique.len(), ids.len(), "{ids:?} に重複がある");
        }
        // 4 つのラジオ群が互いに混ざらないこと。
        for (a, b) in [
            (&op_ids, &mode_ids),
            (&op_ids, &target_ids),
            (&op_ids, &case_ids),
            (&mode_ids, &target_ids),
            (&mode_ids, &case_ids),
            (&target_ids, &case_ids),
        ] {
            assert!(a.iter().all(|v| !b.contains(v)), "{a:?} と {b:?} が重なる");
        }
        // 置換の「大文字小文字を区別しない」チェックとは別のコントロール（#938）。
        assert!(!case_ids.contains(&ID_CASE_CHECK));
        // `Nth` の n は ID に影響しない（どの n でも同じラジオ）。
        assert_eq!(
            pad_target_ctrl_id(NumberTarget::Nth(1)),
            pad_target_ctrl_id(NumberTarget::Nth(7))
        );
    }

    /// 「n 番目」欄の初期値は対象から導出する（`Nth` 以外は既定値）。
    #[test]
    fn pad_nth_value_follows_target() {
        assert_eq!(pad_nth_value(NumberTarget::Nth(7)), 7);
        assert_eq!(pad_nth_value(NumberTarget::All), DEFAULT_NTH);
        assert_eq!(pad_nth_value(NumberTarget::First), DEFAULT_NTH);
        assert_eq!(pad_nth_value(NumberTarget::Last), DEFAULT_NTH);
    }

    /// コントロール ID の重複が無いこと。`GetDlgItem` は先に作られた方を返すので、
    /// 重複すると別のコントロールを読み書きしてしまい原因が分かりにくい。
    #[test]
    fn control_ids_are_unique() {
        let unique: HashSet<i32> = ALL_CONTROL_IDS.iter().copied().collect();
        assert_eq!(unique.len(), ALL_CONTROL_IDS.len(), "ID が重複している");
    }

    /// 各行の**スロット配置**が、ダイアログ幅に収まり互いに重ならないこと。
    ///
    /// 検証しているのは座標と幅だけで、**ラベル文字列がスロット幅に収まるかは見ていない**
    /// （実描画幅の測定に `HFONT` と DC が要り、ロケールごとに変わるため）。文言を追加・
    /// 変更したときは日本語と英語の両方で実機表示を確認すること。実際、当初この検証を
    /// 通過した状態で英語の `Regular expression(&E)` が切れていた（#936）。
    #[test]
    fn added_rows_fit_within_dialog_width() {
        let rows: [&[(i32, i32)]; 8] = [
            &OP_RADIOS,
            &MODE_RADIOS,
            &CASE_MODE_RADIOS,
            &CHECK_COLUMNS,
            &SEQ_ROW1_SLOTS,
            &SEQ_ROW2_SLOTS,
            &PAD_ROW1_SLOTS,
            &PAD_ROW2_SLOTS,
        ];
        for row in rows {
            for (dx, width) in row {
                assert!(
                    FIELD_X + dx + width <= DIALOG_CLIENT_WIDTH - MARGIN_H,
                    "({dx}, {width}) がダイアログ幅を超える"
                );
            }
            // 同じ行のスロット同士が重ならないこと。
            for w in row.windows(2) {
                assert!(
                    w[0].0 + w[0].1 <= w[1].0,
                    "{:?} と {:?} が重なる",
                    w[0],
                    w[1]
                );
            }
        }
    }

    /// 左ラベル列が最長文言に対して十分な余裕を持つこと（#967）。
    ///
    /// ラベルの STATIC は既定 `SS_LEFT` ＝ ワードラップなので、幅を超えると末尾が切れるのでは
    /// なく単語ごと 2 行目へ送られ、高さ 20 の枠外に消える（`Replace with:` が `Replace` だけに
    /// なる）。しかも折り返し判定は実測幅より厳しく、実機（150%）では枠 126px・実測 123px でも
    /// 折り返した。実測比 2 割の余裕を不変条件にして、次に文言を足すときの安全域を残す。
    #[test]
    fn label_column_has_headroom_for_longest_label() {
        let required = WIDEST_LABEL_PX * 12 / 10;
        assert!(
            LABEL_W >= required,
            "LABEL_W {LABEL_W} が最長ラベル {WIDEST_LABEL_PX}px に対して 2 割の余裕（{required}）を持たない"
        );
    }

    /// ラベル列を広げてもフィールド列の幅は変わらないこと（#967）。
    ///
    /// 行スロット表（[`OP_RADIOS`] など）は `FIELD_X` からの相対で、いずれも [`FIELD_W`] を
    /// 使い切っている。[`LABEL_W`] だけを広げると `FIELD_W` が縮んで全行の詰め直しが要るため、
    /// [`DIALOG_CLIENT_WIDTH`] を同じだけ広げて `FIELD_W` を保つ、という関係を固定する。
    #[test]
    fn widening_the_label_column_keeps_the_field_column_width() {
        assert_eq!(
            FIELD_W, 484,
            "FIELD_W が変わると行スロット表の詰め直しが要る"
        );
        assert_eq!(FIELD_X + FIELD_W, DIALOG_CLIENT_WIDTH - MARGIN_H);
    }

    /// 操作ごとの表示 ID 群は互いに重ならない（表示/非表示が打ち消し合わない）。
    #[test]
    fn operation_control_groups_are_disjoint() {
        for (i, &a) in ALL_OPERATIONS.iter().enumerate() {
            for &b in &ALL_OPERATIONS[i + 1..] {
                assert!(
                    op_control_ids(a)
                        .iter()
                        .all(|v| !op_control_ids(b).contains(v)),
                    "{a:?} と {b:?} の表示 ID 群が重なる"
                );
            }
        }
    }

    /// 全ての操作にパラメーターの表示 ID 群が対応していること。対応が漏れると、その操作を
    /// 選んだときに前の操作のパラメーターが出たままになる。
    #[test]
    fn every_operation_has_a_control_group() {
        for op in ALL_OPERATIONS {
            let ids = op_control_ids(op);
            assert!(!ids.is_empty(), "{op:?} の表示 ID 群が空");
            // 操作ラジオ自体は常時表示なので、パラメーター群に混ざっていてはいけない。
            assert!(
                !ids.contains(&op_ctrl_id(op)),
                "{op:?} の操作ラジオがパラメーター群に入っている"
            );
        }
    }

    /// ListView の列幅が枠と縦スクロールバーのぶんを残していること。食い潰すと、行が
    /// 表示域を越えたときに横スクロールバーまで出る（#938 でダイアログ幅を広げた際の回帰）。
    #[test]
    fn list_columns_leave_room_for_scrollbar() {
        let total: i32 = LIST_COL_WIDTHS.iter().sum();
        assert!(
            total + LIST_CHROME_W <= LIST_W,
            "列幅の合計 {total} が上限 {} を超える",
            LIST_W - LIST_CHROME_W
        );
    }

    /// フォント適用漏れを防ぐため、全コントロールが `ALL_CONTROL_IDS` に載っていること。
    #[test]
    fn all_control_ids_cover_every_group() {
        for id_val in REPLACE_IDS
            .iter()
            .chain(SEQ_IDS)
            .chain(PAD_IDS)
            .chain(CASE_IDS)
            .chain(TOGGLE_IDS)
            .chain(EDIT_IDS)
        {
            assert!(
                ALL_CONTROL_IDS.contains(id_val),
                "{id_val} が ALL_CONTROL_IDS に無い"
            );
        }
    }

    // ---- 数値入力のフォールバック（#937） ----

    #[test]
    fn parse_bounded_falls_back_on_empty_input() {
        // 入力途中で欄が空になっても既定値で動き続ける。
        assert_eq!(parse_bounded("", 5, 100), 5);
        assert_eq!(parse_bounded("   ", 5, 100), 5);
    }

    #[test]
    fn parse_bounded_clamps_to_max() {
        assert_eq!(parse_bounded("7", 1, 12), 7);
        assert_eq!(parse_bounded("99", 1, 12), 12);
        // u64 を超える桁数の入力も上限へ丸める（panic させない）。
        assert_eq!(parse_bounded("999999999999999999999999", 1, 12), 12);
    }

    #[test]
    fn parse_bounded_uses_default_for_non_numeric() {
        assert_eq!(parse_bounded("abc", 3, 12), 3);
    }

    // ---- 操作ごとのルール構築（#937） ----

    #[test]
    fn build_rule_replace_uses_search_mode() {
        // 置換操作では #936 の検索モードがそのまま効く。
        let inputs = RuleInputs {
            op: Operation::Replace,
            mode: SearchMode::Wildcard,
            search: "img*".to_string(),
            replace: "photo*".to_string(),
            ..RuleInputs::default()
        };
        let rule = inputs
            .build_rule(&items(&["img1.txt"]), ExtensionScope::Stem)
            .expect("valid pattern");
        assert_eq!(rule.apply("img1", 0), "photo1");
    }

    /// 不正な正規表現は置換操作でのみ起こり、メッセージとして返る。
    #[test]
    fn build_rule_reports_invalid_regex() {
        let inputs = RuleInputs {
            op: Operation::Replace,
            mode: SearchMode::Regex,
            search: "(".to_string(),
            ..RuleInputs::default()
        };
        // `Box<dyn RenameRule>` は `Debug` ではないので `expect_err` は使えない。
        match inputs.build_rule(&items(&["a.txt"]), ExtensionScope::Stem) {
            Ok(_) => panic!("不正な正規表現がエラーにならなかった"),
            Err(message) => assert!(!message.is_empty(), "エラーメッセージが空"),
        }
    }

    /// 置換以外の操作は検索パターンを見ないので、不正な正規表現が残っていても失敗しない。
    #[test]
    fn build_rule_ignores_pattern_for_non_replace_operations() {
        for op in ALL_OPERATIONS
            .into_iter()
            .filter(|&op| op != Operation::Replace)
        {
            let inputs = RuleInputs {
                op,
                mode: SearchMode::Regex,
                search: "(".to_string(),
                ..RuleInputs::default()
            };
            assert!(
                inputs
                    .build_rule(&items(&["a1.txt"]), ExtensionScope::Stem)
                    .is_ok(),
                "{op:?} がパターンエラーで失敗した"
            );
        }
    }

    #[test]
    fn build_rule_sequence_composes_number() {
        let inputs = RuleInputs {
            op: Operation::Sequence,
            seq_prefix: "photo_".to_string(),
            seq_start: 1,
            seq_step: 1,
            seq_width: 3,
            ..RuleInputs::default()
        };
        let rule = inputs
            .build_rule(&items(&["a.jpg", "b.jpg"]), ExtensionScope::Stem)
            .expect("no pattern");
        assert_eq!(rule.apply("a", 0), "photo_001");
        assert_eq!(rule.apply("b", 1), "photo_002");
    }

    #[test]
    fn build_rule_pad_auto_uses_batch_max_width() {
        // 自動: img1 / img10 のバッチなので幅 2 が選ばれる。
        let inputs = RuleInputs {
            op: Operation::Pad,
            pad_auto: true,
            pad_width: 5, // 自動が有効な間は無視される
            pad_target: NumberTarget::All,
            ..RuleInputs::default()
        };
        let rule = inputs
            .build_rule(&items(&["img1.jpg", "img10.jpg"]), ExtensionScope::Stem)
            .expect("no pattern");
        assert_eq!(rule.apply("img1", 0), "img01");
    }

    #[test]
    fn build_rule_pad_manual_uses_specified_width() {
        let inputs = RuleInputs {
            op: Operation::Pad,
            pad_auto: false,
            pad_width: 4,
            pad_target: NumberTarget::All,
            ..RuleInputs::default()
        };
        let rule = inputs
            .build_rule(&items(&["img1.jpg", "img10.jpg"]), ExtensionScope::Stem)
            .expect("no pattern");
        assert_eq!(rule.apply("img1", 0), "img0001");
    }

    #[test]
    fn build_rule_pad_honors_target() {
        let inputs = RuleInputs {
            op: Operation::Pad,
            pad_auto: false,
            pad_width: 3,
            pad_target: NumberTarget::Last,
            ..RuleInputs::default()
        };
        let rule = inputs
            .build_rule(&items(&["a1b2.txt"]), ExtensionScope::Stem)
            .expect("no pattern");
        assert_eq!(rule.apply("a1b2", 0), "a1b002");
    }

    /// 大文字小文字変換は選んだ種類がそのままルールになる（#938）。
    #[test]
    fn build_rule_case_applies_selected_mode() {
        let cases = [
            (CaseMode::Upper, "MY FILE"),
            (CaseMode::Lower, "my file"),
            (CaseMode::Title, "My File"),
        ];
        for (mode, expected) in cases {
            let inputs = RuleInputs {
                op: Operation::Case,
                case_mode: mode,
                ..RuleInputs::default()
            };
            let rule = inputs
                .build_rule(&items(&["My fILE.txt"]), ExtensionScope::Stem)
                .expect("no pattern");
            assert_eq!(rule.apply("My fILE", 0), expected, "{mode:?}");
        }
    }

    /// 既定値は「置換・無変換」。ダイアログを開いた直後に何も改名されない状態であること。
    #[test]
    fn default_inputs_are_identity_replace() {
        let inputs = RuleInputs::default();
        assert_eq!(inputs.op, Operation::Replace);
        let rule = inputs
            .build_rule(&items(&["a.txt"]), ExtensionScope::Stem)
            .expect("no pattern");
        assert_eq!(rule.apply("a", 0), "a");
    }

    /// 「拡張子も対象にする」は連番のときだけ文言が変わる（拡張子が消えるため）。
    #[test]
    fn ext_check_label_differs_for_sequence() {
        let seq = ext_check_label(Operation::Sequence);
        assert!(!seq.is_empty());
        assert_ne!(seq, ext_check_label(Operation::Replace));
        assert_eq!(
            ext_check_label(Operation::Replace),
            ext_check_label(Operation::Pad)
        );
        // 大文字小文字変換は元の名前を保つので、置換と同じ「対象に含める」文言（#938）。
        assert_eq!(
            ext_check_label(Operation::Replace),
            ext_check_label(Operation::Case)
        );
    }
}
