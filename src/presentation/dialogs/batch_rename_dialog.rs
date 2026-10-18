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
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_GRAYTEXT, GetSysColor, HFONT};
use windows::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NEWFONT, CDRF_NOTIFYITEMDRAW,
    EM_REPLACESEL, ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT,
    LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, NM_CUSTOMDRAW, NMHDR, NMLVCUSTOMDRAW,
    WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::GetParent;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON,
    CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CBN_EDITCHANGE, CBN_SELCHANGE,
    CBN_SELENDOK, CBS_DROPDOWN, CreatePopupMenu, DestroyMenu, EN_CHANGE, EN_SETFOCUS,
    ES_AUTOHSCROLL, ES_NUMBER, GetDlgItem, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    IsWindow, MF_STRING, PostMessageW, SW_HIDE, SW_SHOW, SendMessageW, SetWindowTextW, ShowWindow,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenu, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::w;

use crate::application::batch_rename::{
    CaseMode, ComposeError, ComposeSpec, ComposedRule, ConflictKind, ConvertCase, EntryStatus,
    ExtensionScope, NumberTarget, PadNumbers, RenamePlan, RenameRule, ReplaceSpec, SearchMode,
    auto_pad_width, build_plan, build_replace_rule, parse_replacement,
};
use crate::application::rename_tokens::{
    CounterDefaults, ItemFacts, PathNames, Scanned, TemplateError, TokenLookup, folder_names,
};
use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::FileSystem;
use crate::domain::config::BatchRenamePresetConfig;
use crate::domain::file_system::FileType;
// 名前付き登録一覧の作法（空名は登録しない・同名は上書き・並び順は保存順）は
// `domain::named_presets` が持つ（#1487 でパターンマークのプリセットが 2 つ目の利用者に
// なった時点で抽出した）。ここでは呼び名だけを合わせる。
use crate::domain::file_system::NameEquivalence;
use crate::domain::named_presets::{
    button_states as preset_button_states, find as find_preset,
    normalize_name as normalize_preset_name, sanitize as sanitize_presets, upsert as upsert_preset,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::windows::window_state::roles_controller::resolves_as_virtual;

/// `BS_AUTORADIOBUTTON`。`windows` クレートの `WindowsAndMessaging` に定数が無いため、
/// `panel_theme` と同じく Win32 の値を直接置く。
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BST_CHECKED: usize = 1;

// 名前付きプリセット（#1452。全操作で常に表示）
const ID_PRESET_LABEL: i32 = 90;
const ID_PRESET_COMBO: i32 = 91;
const ID_PRESET_SAVE: i32 = 92;
const ID_PRESET_DELETE: i32 = 93;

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
/// 置換文字列へメタデータトークンを差し込むボタン（#2573）。連番用の [`ID_SEQ_META_BUTTON`] とは
/// 別のコントロール——操作ごとの表示 ID 群が互いに素である不変条件（表示/非表示が打ち消し合わない）
/// を保つため、同じ位置に 2 つ重ねて出し分ける。
const ID_REPLACE_META_BUTTON: i32 = 119;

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
/// 前置き・後置きへメタデータトークンを差し込むボタン（#2573）。
const ID_SEQ_META_BUTTON: i32 = 130;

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
    ID_REPLACE_META_BUTTON,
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
    ID_SEQ_META_BUTTON,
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

/// メタデータトークンの挿入ボタン（#2573）。押すとトークン一覧のポップアップを出す。
const META_BUTTON_IDS: &[i32] = &[ID_REPLACE_META_BUTTON, ID_SEQ_META_BUTTON];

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

/// 名前付きプリセットの行（#1452）。操作に依らず**常に表示する**ので、他の群（`REPLACE_IDS`
/// 等）と違って出し分けには使わない。`ALL_CONTROL_IDS` への載せ忘れを
/// `all_control_ids_cover_every_group` が見るためだけに置く（`LIST_CHROME_W` と同じ扱い）。
#[cfg(test)]
const PRESET_IDS: &[i32] = &[
    ID_PRESET_LABEL,
    ID_PRESET_COMBO,
    ID_PRESET_SAVE,
    ID_PRESET_DELETE,
];

/// 操作ラジオ群。プリセット呼出でどれか 1 つを選び直すときに、他を消すために使う
/// （オートラジオが排他になるのは**利用者のクリック**に対してだけで、`BM_SETCHECK` を
/// 送っただけでは前の選択が残る）。
const OP_RADIO_IDS: &[i32] = &[ID_OP_REPLACE, ID_OP_SEQUENCE, ID_OP_PAD, ID_OP_CASE];

/// 検索モードのラジオ群（#936）。用途は [`OP_RADIO_IDS`] と同じ。
const MODE_RADIO_IDS: &[i32] = &[ID_MODE_FIXED, ID_MODE_WILDCARD, ID_MODE_REGEX];

/// 大文字小文字変換のラジオ群（#938）。用途は [`OP_RADIO_IDS`] と同じ。
const CASE_MODE_RADIO_IDS: &[i32] = &[ID_CASE_MODE_UPPER, ID_CASE_MODE_LOWER, ID_CASE_MODE_TITLE];

/// 桁揃えの対象ラジオ群（#937）。用途は [`OP_RADIO_IDS`] と同じ。
const PAD_TARGET_RADIO_IDS: &[i32] = &[
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
];

/// フォント適用の対象。全コントロールをここに載せる（漏れるとその 1 個だけ
/// システムフォントで描かれる）。
const ALL_CONTROL_IDS: &[i32] = &[
    ID_PRESET_LABEL,
    ID_PRESET_COMBO,
    ID_PRESET_SAVE,
    ID_PRESET_DELETE,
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
    ID_REPLACE_META_BUTTON,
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
    ID_SEQ_META_BUTTON,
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
/// 名前付きプリセットの行（#1452）。**操作より上**に置く——プリセットは「これから何をするか」を
/// 一手で決める行で、操作とパラメーターはその結果として埋まるためである。
const PRESET_Y: i32 = 14;
const OP_Y: i32 = PRESET_Y + 32;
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
/// プリセット行（#1452）: 名前のコンボ / 保存ボタン / 削除ボタン。
///
/// コンボに幅の過半を配るのは、ここに入るのが利用者が付けた任意の名前だからである
/// （ボタンの文言は `Save` / `Delete` と「保存」「削除」しか入らず、100px あれば余る）。
const PRESET_SLOTS: [(i32, i32); 3] = [(0, 264), (276, 100), (384, 100)];
/// プリセットのコンボへ渡す高さ。COMBOBOX だけは `CreateWindowExW` の高さが
/// **ドロップダウンを開いたときの高さ**として解釈される（閉じているときの高さはフォントが
/// 決めるので [`ROW_H`] は効かない）。行 1 つぶん 20px として 8 件ぶんに枠を足した値。
const PRESET_COMBO_DROP_H: i32 = ROW_H + 20 * 8;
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
/// メタデータ挿入ボタン（#2573）の 2 行目右端のスロット。置換の置換文字列欄と連番の 2 行目
/// （桁数欄の右）が共有する。幅は #2573 当時の英語 `Metadata(&M)...`（約 100px）が収まる値で、
/// 日時・フォルダー名を足した #1370 でラベルを短い `Tokens(&M)...` /「差し込み(&M)...」にした。
/// 連番 2 行目の桁数欄（〜364）の右に 4px 空けた位置から右端まで。
const META_BUTTON_SLOT: (i32, i32) = (368, 116);
/// 置換 2 行目: 置換文字列欄 / メタデータ挿入ボタン。欄はボタンの手前まで（4px 空ける）。
const REPLACE_ROW2_SLOTS: [(i32, i32); 2] = [(0, META_BUTTON_SLOT.0 - 4), META_BUTTON_SLOT];
/// 連番 2 行目: 開始欄 / 増分ラベル / 増分欄 / 桁数ラベル / 桁数欄 / メタデータ挿入ボタン。
const SEQ_ROW2_SLOTS: [(i32, i32); 6] = [
    (0, 68),
    (84, 56),
    (148, 68),
    (232, 56),
    (296, 68),
    META_BUTTON_SLOT,
];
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

/// ルールを構築できなかった理由（入力途中の不正。サマリ欄に出して実行を抑止する）。
///
/// 検索パターン（正規表現の構文エラー）と、置換文字列・前置き・後置きの `{taken:<書式>}` の
/// 書式エラー（#2573）は、見せる文言が違うので種類で持つ。文言は表示時に i18n で引く。
#[derive(Clone, Debug, PartialEq, Eq)]
enum RuleError {
    /// 検索パターンが不正（`regex` の説明の 1 行）。
    Pattern(String),
    /// `{taken:<書式>}` の書式が不正（不正な書式そのもの）。
    InvalidDateFormat(String),
}

impl From<TemplateError> for RuleError {
    fn from(err: TemplateError) -> Self {
        match err {
            TemplateError::InvalidDateFormat(format) => RuleError::InvalidDateFormat(format),
            // #1386 の M2 で専用の文言に分ける。
            TemplateError::InvalidToken(token) => RuleError::Pattern(token),
        }
    }
}

impl RuleError {
    /// サマリ欄に出す 1 行。
    fn summary(&self) -> String {
        match self {
            RuleError::Pattern(detail) => {
                crate::fl!("batch-rename-invalid-pattern", detail = detail.as_str())
            }
            RuleError::InvalidDateFormat(format) => {
                crate::fl!("batch-rename-invalid-date-format", format = format.as_str())
            }
        }
    }
}

/// ルール構築に必要な入力値だけを集めたもの。
///
/// HWND やフォントを持たないため単体でテストでき、コントロールの読み取り
/// （[`read_inputs`](DialogState::read_inputs)）とルールの組み立てを分離できる。
#[derive(Debug, PartialEq, Eq)]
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
    ) -> Result<Box<dyn RenameRule>, RuleError> {
        match self.op {
            Operation::Replace => {
                // 置換文字列の書式エラーは、`build_replace_rule` の Err（正規表現の構文エラー）と
                // 混ざらないよう先に解析して拾う。検索文字列が空のときルールは何もしないので
                // （`build_replace_rule` も解析しない）、そのあいだは書式を見ない。
                if !self.search.is_empty() {
                    parse_replacement(self.mode, &self.replace)?;
                }
                build_replace_rule(&ReplaceSpec {
                    mode: self.mode,
                    search: self.search.clone(),
                    replace: self.replace.clone(),
                    case_insensitive: self.ignore_case,
                    ..ReplaceSpec::default()
                })
                .map_err(|e| RuleError::Pattern(e.message))
            }
            Operation::Sequence => ComposedRule::build(
                &ComposeSpec {
                    template: format!("{}{{counter}}{}", self.seq_prefix, self.seq_suffix),
                    counter: CounterDefaults {
                        start: self.seq_start,
                        step: self.seq_step,
                        width: self.seq_width,
                    },
                    ..ComposeSpec::default()
                },
                items,
                scope,
                &|_| TokenLookup::EMPTY,
            )
            .map(|rule| Box::new(rule) as Box<dyn RenameRule>)
            .map_err(|e| match e {
                ComposeError::Template(e) => RuleError::from(e),
                ComposeError::Pattern(e) => RuleError::Pattern(e),
            }),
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

// ---- 名前付きプリセット（#1452）----
//
// 設定へ書く選択肢は enum ではなく文字列で、読み替えと既定へのフォールバックはここが持つ
// （[`BatchRenamePresetConfig`] の説明を参照）。**綴りは domain 側のドキュメントと対**なので、
// 変えるときは両方を直すこと。網羅は `preset_config_keys_round_trip` が見る。

/// 操作 ⇄ 設定キー。
fn op_config_key(op: Operation) -> &'static str {
    match op {
        Operation::Replace => "replace",
        Operation::Sequence => "sequence",
        Operation::Pad => "pad",
        Operation::Case => "case",
    }
}

/// 設定キー ⇄ 操作。未知の綴りは `None`（呼び出し側が既定へ落とす）。
fn op_from_config_key(key: &str) -> Option<Operation> {
    ALL_OPERATIONS
        .into_iter()
        .find(|&op| op_config_key(op) == key)
}

/// 検索モード ⇄ 設定キー（#936）。
fn search_mode_config_key(mode: SearchMode) -> &'static str {
    match mode {
        SearchMode::Fixed => "fixed",
        SearchMode::Wildcard => "wildcard",
        SearchMode::Regex => "regex",
    }
}

fn search_mode_from_config_key(key: &str) -> Option<SearchMode> {
    ALL_SEARCH_MODES
        .into_iter()
        .find(|&m| search_mode_config_key(m) == key)
}

/// 大文字小文字変換の種類 ⇄ 設定キー（#938）。
fn case_mode_config_key(mode: CaseMode) -> &'static str {
    match mode {
        CaseMode::Upper => "upper",
        CaseMode::Lower => "lower",
        CaseMode::Title => "title",
    }
}

fn case_mode_from_config_key(key: &str) -> Option<CaseMode> {
    ALL_CASE_MODES
        .into_iter()
        .find(|&m| case_mode_config_key(m) == key)
}

/// 桁揃えの対象 ⇄ 設定キー（#937）。
///
/// [`NumberTarget::Nth`] だけは値を伴うが、**キーには載せず別のフィールド（`pad_nth`）へ出す**。
/// `"nth:3"` のような合成キーにすると、n を読み違えたときに対象ごと未知の綴りへ落ちてしまい、
/// 「対象は n 番目のままで n だけ既定に戻る」という穏当な復元ができない。
fn pad_target_config_key(target: NumberTarget) -> &'static str {
    match target {
        NumberTarget::All => "all",
        NumberTarget::First => "first",
        NumberTarget::Last => "last",
        NumberTarget::Nth(_) => "nth",
    }
}

/// 設定キーと n から桁揃えの対象を組み立てる。`nth` は `"nth"` のときだけ使う。
fn pad_target_from_config_key(key: &str, nth: u64) -> Option<NumberTarget> {
    match key {
        "all" => Some(NumberTarget::All),
        "first" => Some(NumberTarget::First),
        "last" => Some(NumberTarget::Last),
        "nth" => Some(NumberTarget::Nth(nth.clamp(1, MAX_NTH) as usize)),
        _ => None,
    }
}

/// 拡張子の扱い ⇄ 設定キー。
fn scope_config_key(scope: ExtensionScope) -> &'static str {
    match scope {
        ExtensionScope::Stem => "stem",
        ExtensionScope::FullName => "full-name",
    }
}

fn scope_from_config_key(key: &str) -> Option<ExtensionScope> {
    ALL_SCOPES.into_iter().find(|&s| scope_config_key(s) == key)
}

/// 設定キーの網羅テストと、未知の綴りの検索に使う全バリアント。
const ALL_SEARCH_MODES: [SearchMode; 3] =
    [SearchMode::Fixed, SearchMode::Wildcard, SearchMode::Regex];
const ALL_CASE_MODES: [CaseMode; 3] = [CaseMode::Upper, CaseMode::Lower, CaseMode::Title];
const ALL_SCOPES: [ExtensionScope; 2] = [ExtensionScope::Stem, ExtensionScope::FullName];
/// [`NumberTarget::Nth`] の代表値は 1（キーだけを見るので n は何でもよい）。
/// 逆引き（[`pad_target_from_config_key`]）は n を伴うので探索に使えず、網羅テスト専用。
#[cfg(test)]
const ALL_PAD_TARGETS: [NumberTarget; 4] = [
    NumberTarget::All,
    NumberTarget::First,
    NumberTarget::Last,
    NumberTarget::Nth(1),
];

impl RuleInputs {
    /// 現在の入力一式を、設定へ書ける形（[`BatchRenamePresetConfig`]）にする。
    ///
    /// **操作に関係するフィールドだけを書き出すのではなく全部書く。** 利用者が操作を切り替え
    /// ながら詰めた値はどれもそのプリセットの中身で、呼び出したときに全部戻るのが期待どおり
    /// だからである（詳細は [`BatchRenamePresetConfig`]）。
    fn to_preset(&self, name: &str, scope: ExtensionScope) -> BatchRenamePresetConfig {
        // **`self` を分解して受ける。** `self.foo` で引く形だと、[`RuleInputs`] に欄を足しても
        // ここは黙って通り、その欄だけプリセットに乗らない（保存はできたように見えるのに
        // 呼び出すと戻らない）。分解しておけばビルドが落ちて気づく。
        let RuleInputs {
            op,
            search,
            replace,
            mode,
            ignore_case,
            seq_prefix,
            seq_suffix,
            seq_start,
            seq_step,
            seq_width,
            pad_auto,
            pad_width,
            pad_target,
            case_mode,
        } = self;
        BatchRenamePresetConfig {
            name: Some(name.to_string()),
            operation: Some(op_config_key(*op).to_string()),
            extension_scope: Some(scope_config_key(scope).to_string()),
            search: Some(search.clone()),
            replace: Some(replace.clone()),
            search_mode: Some(search_mode_config_key(*mode).to_string()),
            ignore_case: Some(*ignore_case),
            seq_prefix: Some(seq_prefix.clone()),
            seq_suffix: Some(seq_suffix.clone()),
            seq_start: Some(*seq_start),
            seq_step: Some(*seq_step),
            seq_width: Some(*seq_width as u64),
            pad_auto: Some(*pad_auto),
            pad_width: Some(*pad_width as u64),
            pad_target: Some(pad_target_config_key(*pad_target).to_string()),
            pad_nth: Some(pad_nth_value(*pad_target)),
            case_mode: Some(case_mode_config_key(*case_mode).to_string()),
        }
    }

    /// 設定から入力一式を復元する。欠けた項目・未知の綴りは**その項目だけ**既定へ落とす。
    ///
    /// 数値はコントロールの上限（[`MAX_SEQ_VALUE`] 等）で丸める。設定は手で書けるので、
    /// 復元した値がコントロールから読み直せる範囲を外れていると、プレビューと保存した値が
    /// 食い違う。
    fn from_preset(preset: &BatchRenamePresetConfig) -> (Self, ExtensionScope) {
        let d = RuleInputs::default();
        let key = |v: &Option<String>| v.clone().unwrap_or_default();
        let bounded = |v: Option<u64>, default: u64, max: u64| v.unwrap_or(default).min(max);
        let inputs = RuleInputs {
            op: op_from_config_key(&key(&preset.operation)).unwrap_or(d.op),
            search: preset.search.clone().unwrap_or(d.search),
            replace: preset.replace.clone().unwrap_or(d.replace),
            mode: search_mode_from_config_key(&key(&preset.search_mode)).unwrap_or(d.mode),
            ignore_case: preset.ignore_case.unwrap_or(d.ignore_case),
            seq_prefix: preset.seq_prefix.clone().unwrap_or(d.seq_prefix),
            seq_suffix: preset.seq_suffix.clone().unwrap_or(d.seq_suffix),
            seq_start: bounded(preset.seq_start, d.seq_start, MAX_SEQ_VALUE),
            seq_step: bounded(preset.seq_step, d.seq_step, MAX_SEQ_VALUE),
            seq_width: bounded(preset.seq_width, d.seq_width as u64, MAX_DIGIT_WIDTH) as usize,
            pad_auto: preset.pad_auto.unwrap_or(d.pad_auto),
            pad_width: bounded(preset.pad_width, d.pad_width as u64, MAX_DIGIT_WIDTH) as usize,
            pad_target: pad_target_from_config_key(
                &key(&preset.pad_target),
                preset.pad_nth.unwrap_or(DEFAULT_NTH),
            )
            .unwrap_or(d.pad_target),
            case_mode: case_mode_from_config_key(&key(&preset.case_mode)).unwrap_or(d.case_mode),
        };
        let scope =
            scope_from_config_key(&key(&preset.extension_scope)).unwrap_or(ExtensionScope::Stem);
        (inputs, scope)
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

/// ラジオ群のうち 1 つだけを選択状態にする。
///
/// **`BM_SETCHECK` は排他にならない**——オートラジオが他を消すのは利用者のクリックに対して
/// だけなので、群の全員へ明示的に送る。プリセット呼出のように「操作ごと切り替える」経路で
/// これを怠ると、前の選択が消えずにラジオが 2 つ点いたまま残る。
fn select_radio(window: HWND, ids: &[i32], selected: i32) {
    for &ctrl_id in ids {
        set_checked(window, ctrl_id, ctrl_id == selected);
    }
}

/// プリセットのコンボの候補を作り直す。
///
/// **`CB_RESETCONTENT` はリストだけでなく編集欄も空にする。** 呼び出し側は必ず名前を
/// 書き戻すこと（`CB_SETCURSEL` か [`set_control_text`]）——これを契約にしておかないと、
/// 「打鍵の途中で候補だけ作り直す」呼び出しを足したときに、そこで初めて名前が消える。
///
/// 候補の並びは `presets` の並びそのもので、[`preset_combo_selection`] が返す index を
/// `presets` へ直に引ける前提を作る。名前が空の登録が混ざるとこの 1:1 が崩れる（1 件飛ばした
/// 時点で別のプリセットを呼び出す）が、そこへ入るのは [`sanitize_presets`] と
/// [`upsert_preset`] を通ったものだけなので、飛ばす分岐は置かず `debug_assert!` で縛る。
fn fill_preset_combo(window: HWND, presets: &[BatchRenamePresetConfig]) {
    unsafe {
        let Ok(combo) = GetDlgItem(Some(window), ID_PRESET_COMBO) else {
            return;
        };
        SendMessageW(combo, CB_RESETCONTENT, None, None);
        for preset in presets {
            debug_assert!(
                preset.name.as_deref().is_some_and(|n| !n.is_empty()),
                "名前の無いプリセットが一覧に入っている（sanitize_presets を通していない）"
            );
            let name = preset.name.as_deref().unwrap_or_default();
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            SendMessageW(
                combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
}

/// プリセットのコンボで選ばれている候補の位置。未選択（`CB_ERR`）は `None`。
fn preset_combo_selection(window: HWND) -> Option<usize> {
    unsafe {
        let combo = GetDlgItem(Some(window), ID_PRESET_COMBO).ok()?;
        let sel = SendMessageW(combo, CB_GETCURSEL, None, None).0;
        (sel >= 0).then_some(sel as usize)
    }
}

/// プリセットのコンボの候補選択を、名前の一致で合わせ直す。一致が無ければ選択を外す。
fn set_preset_combo_selection(window: HWND, index: Option<usize>) {
    unsafe {
        if let Ok(combo) = GetDlgItem(Some(window), ID_PRESET_COMBO) {
            // `CB_SETCURSEL` に `usize::MAX`（= `-1` の符号なし表現）を渡すと選択が外れる。
            let wparam = index.unwrap_or(usize::MAX);
            SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(wparam)), Some(LPARAM(0)));
        }
    }
}

/// 指定 ID のコントロール**か、その子孫**がキーボードフォーカスを持っているか。
///
/// **`GetFocus() == GetDlgItem(window, ctrl_id)` では COMBOBOX を判定できない。**
/// `CBS_DROPDOWN` のコンボは `WM_SETFOCUS` を内側の EDIT（コンボが自分で作る子窓）へ渡すので、
/// `GetFocus()` がコンボ自身の HWND を返すことは無い。等値で書いた最初の実装は実機で
/// **1 度も真にならず**、名前の欄で押した Enter がそのまま一括リネームを実行していた
/// （実測: `GetFocus()` は `cls=Edit` / コンボの子 id 1001 を返す）。親を辿って判定する。
fn is_focus_within(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
            return false;
        };
        let mut cur = GetFocus();
        while !cur.0.is_null() {
            if cur == ctrl {
                return true;
            }
            // 最上位まで辿れば `GetParent` が失敗する（＝ここで終わる）。
            cur = GetParent(cur).unwrap_or_default();
        }
        false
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

/// 既存ファイル衝突の判定に使う、親フォルダーごとの既存パス集合（`case` で正規化済み）。
///
/// [`collect_existing`] が作る。列挙できなかった親は載らず、その親配下の問い合わせだけ
/// [`FileSystem::exists`] へ落ちる（[`Self::exists`]）。
struct ExistingSnapshot(HashMap<PathBuf, HashSet<String>>);

impl ExistingSnapshot {
    /// `path` が既に存在するか。親が列挙済みなら集合引き、そうでなければ `fs.exists`。
    ///
    /// 親を持たないパス（ルートや、`compute_new_path` が親無しの旧パスから作る裸の名前）は
    /// 集合に載りようがないので `fs.exists` へ落ちる。
    fn exists(&self, fs: &dyn FileSystem, case: NameEquivalence, path: &Path) -> bool {
        match path.parent().and_then(|parent| self.0.get(parent)) {
            Some(set) => set.contains(&case.key(path)),
            None => fs.exists(path),
        }
    }
}

/// 対象の親フォルダーを**それぞれ 1 度だけ**列挙し、親ごとの既存パス集合（`case` で正規化）を
/// 作る。
///
/// 親は `items` の `parent()` を重複排除した集合。列挙に失敗した親は結果に載せず、呼び出し側は
/// その親配下だけ `fs.exists` の逐次問い合わせへ落ちる（[`ExistingSnapshot::exists`]）。
///
/// かつては「全項目が同一フォルダー配下」のときだけ列挙し、そうでなければ全件を `fs.exists`
/// へ落としていた。「この UI の対象はカレントフォルダー内の選択ファイルなので通常は同一」が
/// 前提だったが、検索結果（`search://`）と横断集約一覧（`tag://{id}`, #2114）からの入口では
/// 行がほぼ常に別フォルダーで、必ず逐次問い合わせに落ちていた。NAS（`Path::exists()` が SMB で
/// 数十秒ブロックする、#881）や接続型 FS の行が混ざると入力 1 文字ごとに UI が止まる（#2130）。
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
/// 「親フォルダーごとの全列挙」へ移し替えている。開くときのコストは親の数に比例し、巨大
/// フォルダーで少数だけ選んだ場合はその 1 回が逆に重くなるが、(1) 通常一覧ではそのフォルダーは
/// 直前に一覧表示で同等の列挙を済ませている、(2) 重い側が開くとき 1 回きりで入力操作には
/// 乗らない、の 2 点から全列挙で一律に扱う。件数で経路を切り替える案は分岐が増えるわりに
/// 得が小さいため採らない。
fn collect_existing(
    fs: &Arc<dyn FileSystem>,
    items: &[(PathBuf, String)],
    case: NameEquivalence,
) -> ExistingSnapshot {
    let parents: HashSet<PathBuf> = items
        .iter()
        .filter_map(|(p, _)| p.parent().map(Path::to_path_buf))
        .collect();
    let map = parents
        .into_iter()
        .filter_map(|parent| {
            let entries =
                crate::domain::file_system::collect_directory(fs.as_ref(), &parent).ok()?;
            let set = entries.iter().map(|item| case.key(&item.path)).collect();
            Some((parent, set))
        })
        .collect();
    ExistingSnapshot(map)
}

/// プランを実行してよいか。変更対象が 1 件以上あり、かつ衝突が 1 件も無いときだけ実行を許す。
///
/// 衝突を抱えたまま実行して一部だけ改名される状態を作らせないための、実行ボタンの有効条件
/// （#935 受け入れ条件）。
fn plan_can_execute(plan: &RenamePlan) -> bool {
    plan.has_applicable() && !plan.has_conflicts() && !plan.has_pending()
}

/// 実行ボタンの有効条件。[`plan_can_execute`] に加え、検索パターン自体が不正な間は
/// 実行させない（#936）。パターンが不正なときはプランを空にしているので実質は重複した
/// 判定だが、「不正なパターンでは実行しない」条件を状態から直接読めるようにしておく。
fn can_execute_state(pattern_error: Option<&RuleError>, plan: &RenamePlan) -> bool {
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
        EntryStatus::Pending => crate::fl!("batch-rename-status-pending"),
        EntryStatus::MissingValue => crate::fl!("batch-rename-status-missing"),
    }
}

/// 件数サマリ。読み込み中（実行不可）は件数を出さず読み込み中と伝える。スキップ（値なし）が
/// 1 件でもあれば内訳に足し、無ければ従来の文言のまま。
fn plan_summary(plan: &RenamePlan) -> String {
    if plan.has_pending() {
        return crate::fl!("batch-rename-summary-loading");
    }
    let changed = plan.applicable().count();
    let conflicts = plan
        .entries
        .iter()
        .filter(|e| matches!(e.status, EntryStatus::Conflict(_)))
        .count();
    let skipped = plan.skipped_count();
    if skipped > 0 {
        crate::fl!(
            "batch-rename-summary-with-skipped",
            changed = changed,
            skipped = skipped,
            conflicts = conflicts
        )
    } else {
        crate::fl!(
            "batch-rename-summary",
            changed = changed,
            conflicts = conflicts
        )
    }
}

// ---- メタデータ・日時の背景読み取り（#2573 / #1370）----
//
// `JobManager` は state が所有していてモーダル中は借りられないので、ダイアログが自前のワーカー
// スレッドで読む。読み始めるのは読み取りの要るトークン（メタデータ・日時）を使うルールになった
// 最初の 1 回だけで（使わない限り I/O しない）、一度読んだ結果はトークンを消しても保つ。
// `{parent}` / `{grandparent}` はパスから組むので読み取りを起こさない（[`item_folder_names`]）。

/// 読み終えたことをダイアログへ知らせるメッセージ。`WM_APP` 帯は窓ごとの名前空間で、この
/// ダイアログのクラスは他に使っていない。ペイロードは載せず（LPARAM のポインタはメッセージが
/// 捨てられるとリークする）、結果は [`ScanSlot`] に置いて、受けた側が取り出す。
const WM_APP_METADATA_SCANNED: u32 = WM_APP + 1;

/// 読み取り結果。`(読んだ項目の元パス, 読めた値)` を項目順に持つ。
type ScanResults = Vec<(PathBuf, ItemFacts)>;

/// ワーカーからダイアログへの受け渡し口。
type ScanSlot = Arc<Mutex<Option<ScanResults>>>;

/// メタデータ・日時の読み取りの進み具合。`times` はその回で FS の日時も読む（読んだ）か。
enum ScanState {
    /// まだ読み始めていない（読み取りの要るトークンを使うルールになっていない）。
    NotStarted,
    /// ワーカーが読んでいる。
    Running { times: bool },
    /// 読み終えた。`items` と同じ並びで、値の無いフィールド・読めなかった項目は `None`。
    Done { facts: Vec<ItemFacts>, times: bool },
}

/// 読み取りを始めるなら、その回で日時も読むかを返す（始めないなら `None`）。
///
/// ルールが読み取りの要るトークンを使い、まだ始めていないときに始める。日時はそれを使う
/// ルールのときだけ読む——クラウド・接続型の `fs.get_item` は 1 件ごとに往復するので、
/// メタデータのトークンだけで項目数ぶん待たせない。日時を読まずに終えた後で日時のトークンが
/// 足されたときだけ、日時込みでもう一度読む。それ以外は（トークンを消しても）再び始めない。
fn scan_to_start(needs_scan: bool, needs_times: bool, state: &ScanState) -> Option<bool> {
    match state {
        ScanState::NotStarted if needs_scan => Some(needs_times),
        ScanState::Done { times: false, .. } if needs_times => Some(true),
        _ => None,
    }
}

/// 項目 `index` の読み取り結果の引き当て。読み終えるまでは `Pending`（実行を止める）。
/// ルールが日時を要るのに日時を読んでいない結果も `Pending`（読み直しを待つ。値なしと
/// 確定させるとその間だけ全項目がスキップに見える）。
fn scan_lookup(state: &ScanState, index: usize, needs_times: bool) -> Scanned<'_> {
    match state {
        ScanState::Done { facts, times } if *times || !needs_times => {
            Scanned::Ready(facts.get(index))
        }
        ScanState::NotStarted | ScanState::Running { .. } | ScanState::Done { .. } => {
            Scanned::Pending
        }
    }
}

/// `{parent}` / `{grandparent}` の値（#1370）。Windows の絶対パス（ドライブ・UNC）を持つ項目
/// だけパスから組み、それ以外（クラウド・接続型の URL 形）は値なしにする——Google Drive の
/// `gdrive://{id}` のように、パスの親がフォルダーを表さない形があるため。
fn item_folder_names(path: &Path) -> (Option<String>, Option<String>) {
    if path.is_absolute() {
        folder_names(path)
    } else {
        (None, None)
    }
}

/// 全項目のメタデータと（`fs` を渡されたら）日時を 1 件ずつ読む。項目ごとに `cancel` を見て、
/// 立っていれば何も返さず止まる。
///
/// 日時（#1370）は `fs.get_item` で読む。一覧と同じ FS の値なので、クラウド・接続型でも一覧の
/// 列と同じ日時になる。読めなければその項目の日時は値なし。
///
/// フォルダーは種別を `Directory` として渡し、リゾルバーに読ませない（メタデータは値なし。
/// 日時は持つ）。`resolver` が `None` ならメタデータは全項目で値なし。
fn scan_items(
    items: &[(PathBuf, String)],
    resolver: Option<&dyn RoleResolver>,
    fs: Option<&dyn FileSystem>,
    cancel: &AtomicBool,
) -> Option<ScanResults> {
    let mut results = Vec::with_capacity(items.len());
    for (index, (path, name)) in items.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let stat = fs.and_then(|fs| fs.get_item(path).ok());
        let is_virtual = resolves_as_virtual(path);
        // フォルダーはリゾルバーが読まずに「値なし」を返す（`file_type` で判定する）。種別は
        // `items` に無いので、FS から読んだ項目があればそれで、無ければ実パスだけここ
        // （ワーカー）で問い合わせる。仮想パスには触らない。
        let is_dir = match &stat {
            Some(item) => item.is_dir(),
            None => !is_virtual && std::fs::metadata(path).is_ok_and(|m| m.is_dir()),
        };
        let file_type = if is_dir {
            FileType::Directory
        } else {
            FileType::File
        };
        let metadata = resolver.and_then(|resolver| {
            let item = RoleItem {
                index,
                path: path.clone(),
                file_type,
                name: name.clone(),
                is_virtual,
                thumb_size: 0,
                entry_fs: None,
            };
            match resolver.resolve(&item, RoleKind::Metadata) {
                Ok(RoleValue::Metadata(m)) => m,
                _ => None,
            }
        });
        let facts = ItemFacts {
            metadata,
            created: stat.as_ref().and_then(|i| i.created),
            modified: stat.as_ref().and_then(|i| i.last_modified),
        };
        results.push((path.clone(), facts));
    }
    Some(results)
}

/// 読み取り結果を `items` の並びへ合わせる。**元パスが一致する項目だけ**値を採る——食い違う
/// 結果（項目の集合が変わった後の古い結果など）を別の項目の値として使わないため。一致しない
/// 項目は値なし扱いで、再走査はしない。
fn align_scan_results(items: &[(PathBuf, String)], results: ScanResults) -> Vec<ItemFacts> {
    items
        .iter()
        .enumerate()
        .map(|(i, (path, _))| match results.get(i) {
            Some((source, facts)) if source == path => facts.clone(),
            _ => ItemFacts::default(),
        })
        .collect()
}

/// 受け渡し口から結果を取り出す（無ければ `None`）。ワーカーがパニックして錠が毒されていても
/// 中身は壊れていない（取り出すだけ）ので進める。
fn take_scan_result(slot: &ScanSlot) -> Option<ScanResults> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

/// ダイアログが閉じる（状態が落ちる）ときに、走っているワーカーへ取り消しを伝える。
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// メタデータ読み取りのワーカーを起こす。完了したら結果を `slot` に置いてダイアログへ
/// [`WM_APP_METADATA_SCANNED`] を投函する。取り消されていれば何も置かず何も送らない。
///
/// ウィンドウハンドルは `isize` で運ぶ。ここで別スレッドから行う操作は `PostMessageW` だけで、
/// これはスレッド安全（ウィンドウが既に無ければ失敗するだけ）。
fn spawn_scan(
    items: Vec<(PathBuf, String)>,
    resolver: Option<Arc<dyn RoleResolver>>,
    fs: Option<Arc<dyn FileSystem>>,
    cancel: Arc<AtomicBool>,
    slot: ScanSlot,
    window: isize,
) {
    std::thread::spawn(move || {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        // プロパティハンドラー起因の panic で受け渡し口が埋まらないと、ダイアログは「読み込み中」の
        // まま実行できなくなる。panic したら全項目を値なしとして届ける（その項目群はスキップになる）。
        let scanned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scan_items(&items, resolver.as_deref(), fs.as_deref(), &cancel)
        }))
        .unwrap_or_else(|_| {
            log::warn!("一括リネーム: メタデータの読み取り中に panic。全項目を値なしとして扱う");
            Some(
                items
                    .iter()
                    .map(|(path, _)| (path.clone(), ItemFacts::default()))
                    .collect(),
            )
        });
        let Some(results) = scanned else {
            return;
        };
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        *slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(results);
        // SAFETY: 投函のみ。`window` は呼び出し元のダイアログのハンドルで、閉じた後なら失敗する。
        let _ = unsafe {
            PostMessageW(
                Some(HWND(window as *mut _)),
                WM_APP_METADATA_SCANNED,
                WPARAM(0),
                LPARAM(0),
            )
        };
    });
}

// ---- メタデータトークンの挿入メニュー（#2573）----

/// 挿入メニューの項目 ID の起点（ダイアログ内ローカル。コントロール ID とは別の空間）。
/// `TrackPopupMenu` は選ばれなかったとき 0 を返すので 1 以上にする。
const ID_TOKEN_MENU_FIRST: i32 = 1000;

/// 挿入メニューの項目: `(表示名, 挿入するトークン文字列)`。表示は「タイトル  {title}」のように
/// 実トークンを併記する（タブで右に揃う）。
fn token_menu() -> [(String, &'static str); 14] {
    [
        (crate::fl!("batch-rename-token-taken"), "{taken}"),
        (
            crate::fl!("batch-rename-token-taken-ymdhm"),
            "{taken:%Y-%m-%d_%H%M}",
        ),
        (crate::fl!("batch-rename-token-width"), "{width}"),
        (crate::fl!("batch-rename-token-height"), "{height}"),
        (crate::fl!("batch-rename-token-title"), "{title}"),
        (crate::fl!("batch-rename-token-artist"), "{artist}"),
        (crate::fl!("batch-rename-token-album"), "{album}"),
        (crate::fl!("batch-rename-token-pages"), "{pages}"),
        // ファイルの日時と所在（#1370）。
        (crate::fl!("batch-rename-token-created"), "{created}"),
        (
            crate::fl!("batch-rename-token-created-ymd"),
            "{created:%Y-%m-%d}",
        ),
        (crate::fl!("batch-rename-token-modified"), "{modified}"),
        (
            crate::fl!("batch-rename-token-modified-ymd"),
            "{modified:%Y-%m-%d}",
        ),
        (crate::fl!("batch-rename-token-parent"), "{parent}"),
        (
            crate::fl!("batch-rename-token-grandparent"),
            "{grandparent}",
        ),
    ]
}

/// トークンを差し込める欄（操作ごと）。置換は置換文字列、連番は前置き・後置き。
fn token_edit_ids(op: Operation) -> &'static [i32] {
    match op {
        Operation::Replace => &[ID_REPLACE_EDIT],
        Operation::Sequence => &[ID_SEQ_PREFIX_EDIT, ID_SEQ_SUFFIX_EDIT],
        Operation::Pad | Operation::Case => &[],
    }
}

/// `id` が、いずれかの操作でトークンを差し込める欄か。
fn token_edit_ids_contain(id: i32) -> bool {
    ALL_OPERATIONS
        .iter()
        .any(|&op| token_edit_ids(op).contains(&id))
}

/// トークンの挿入先。最後にフォーカスがあった欄が今の操作で差し込める欄ならそれ、無ければ
/// 操作の先頭の欄（置換は置換文字列、連番は前置き）。差し込める欄が無い操作は `None`。
fn insert_target(op: Operation, last_focused: Option<i32>) -> Option<i32> {
    let ids = token_edit_ids(op);
    last_focused
        .filter(|id| ids.contains(id))
        .or_else(|| ids.first().copied())
}

/// 挿入ボタンの直下にトークン一覧を出し、選ばれたトークン文字列を返す。
fn pick_token(window: HWND, button_id: i32) -> Option<&'static str> {
    let menu_items = token_menu();
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (i, (label, token)) in menu_items.iter().enumerate() {
            let text = format!("{label}\t{token}");
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                (ID_TOKEN_MENU_FIRST as usize) + i,
                windows::core::PCWSTR(wide.as_ptr()),
            );
        }
        let mut rect = RECT::default();
        if let Ok(button) = GetDlgItem(Some(window), button_id) {
            let _ = GetWindowRect(button, &mut rect);
        }
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
            rect.left,
            rect.bottom,
            None,
            window,
            None,
        );
        let _ = DestroyMenu(menu);
        let index = usize::try_from(chosen.0 - ID_TOKEN_MENU_FIRST).ok()?;
        menu_items.get(index).map(|(_, token)| *token)
    }
}

/// 欄のカーソル位置（選択があれば置き換え）へ `text` を挿入し、その欄へフォーカスを戻す。
/// `EM_REPLACESEL`（WPARAM = TRUE）なので Ctrl+Z で戻せる。
fn insert_into_edit(window: HWND, edit_id: i32, text: &str) {
    unsafe {
        let Ok(edit) = GetDlgItem(Some(window), edit_id) else {
            return;
        };
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        SendMessageW(
            edit,
            EM_REPLACESEL,
            Some(WPARAM(1)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
        let _ = SetFocus(Some(edit));
    }
}

struct DialogState {
    /// リネーム対象の `(パス, 表示名)`。呼び出し側の選択順（＝一覧のソート順）を保つ。
    /// 連番の採番順はこの並びに従う。
    items: Vec<(PathBuf, String)>,
    /// 項目ごとの `(親フォルダー名, その上のフォルダー名)`（`{parent}` / `{grandparent}`, #1370）。
    /// `items` と同じ並びで、ダイアログを開くときに 1 度だけパスから組む。
    folder_names: Vec<(Option<String>, Option<String>)>,
    /// 既存ファイル衝突の判定に使う FS。[`existing`](Self::existing) に載らない親配下の
    /// フォールバック（1 件ずつ `exists` を問い合わせる）に使う。
    fs: Arc<dyn FileSystem>,
    /// 対象 FS がパスの大小を区別するか（#970）。[`existing`](Self::existing) の集合を作った
    /// ときと同じ値を [`build_plan`] へ渡し、衝突判定のキーを一致させる。
    case: NameEquivalence,
    /// 対象の親フォルダーごとの既存パス集合（[`case`](Self::case) で正規化済み）。
    ///
    /// 既存ファイル衝突の判定を**ダイアログを開いた時点の親ごと 1 回の列挙**で賄うための
    /// キャッシュ。入力 1 文字ごとに選択件数ぶんの `fs.exists` を UI スレッドで叩くと、大量選択や
    /// ネットワーク FS（`sftp://` / `ftp://` / クラウド）で入力が固まるため事前に読む。
    /// 列挙できなかった親の配下だけ、従来どおり `fs.exists` へ落とす。
    existing: ExistingSnapshot,
    /// 操作とそのパラメーター。コントロールから毎回読み直す。
    inputs: RuleInputs,
    scope: ExtensionScope,
    /// 直近に表示切替を適用した操作。同じ操作の間は `ShowWindow` を呼ばないためのメモ
    /// （表示が変わるのは操作ラジオを押したときだけで、入力 1 文字ごとには変わらない）。
    shown_op: Option<Operation>,
    /// パターンが不正でルールを構築できなかったときの表示用メッセージ（#936）。
    /// `Some` の間はプランを空にし、サマリ欄へ理由を出して実行を抑止する。
    pattern_error: Option<RuleError>,
    /// 現在のルールが読み取りの要るトークン（メタデータ・日時）を使うか（直近の
    /// [`recompute`](Self::recompute) の結果）。
    rule_needs_scan: bool,
    /// 現在のルールが FS の日時のトークン（`{created}` / `{modified}`）を使うか（同上）。
    rule_needs_times: bool,
    /// メタデータ・日時の読み取りの進み具合（#2573 / #1370）。
    scan: ScanState,
    /// ワーカーから結果を受け取る口。
    scan_slot: ScanSlot,
    /// ダイアログが落ちるときにワーカーへ取り消しを伝える。
    scan_cancel: CancelOnDrop,
    /// ワーカーが使うリゾルバー。`None` ならメタデータを読めない（全項目が値なし扱い。日時は読む）。
    metadata_resolver: Option<Arc<dyn RoleResolver>>,
    /// 最後にフォーカスがあったトークン挿入先の欄（置換文字列・前置き・後置き）。
    last_token_edit: Option<i32>,
    /// 直近に算出したプラン。プレビュー表示と OK 時の戻り値を兼ねる。
    plan: RenamePlan,
    /// OK で確定したプラン。キャンセル時は `None` のまま。
    result: Option<RenamePlan>,
    /// 名前付きプリセットの一覧（#1452）。ドロップダウンの並び順そのもので、
    /// [`sanitize_presets`] を通した後の形。
    presets: Vec<BatchRenamePresetConfig>,
    /// [`presets`](Self::presets) を利用者が変えたか（保存・削除した）。
    ///
    /// **プランと独立に返す**——プリセットを保存してからリネームをキャンセルするのは普通の
    /// 流れで、そこで登録が消えては保存した意味が無い。
    presets_dirty: bool,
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

        // 群の終端は `ControlBuilder` が既定で入れる（ラジオの 2 個目以降だけが
        // `GroupMember::Radio` で続きを宣言する。#1697）。終端が無いと自動ラジオの相互排他が
        // 後続のラジオ/チェックまで及ぶ（#936 の罠）。
        let label = |text: &str, x: i32, y: i32, w: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(x, y + 4, w, 20)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };
        let edit_style =
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32);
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
        // ラジオ群の 2 つ目以降は `GroupMember::Radio` を宣言する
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
                    let builder = ControlBuilder::new(window, dpi)
                        .class(w!("BUTTON"))
                        .text(text)
                        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
                        .rect(FIELD_X + dx, y + 2, *width, 20)
                        .id(*ctrl_id);
                    let builder = if i == 0 {
                        builder
                    } else {
                        builder.group_member(GroupMember::Radio)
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
                    WS_CHILD.0 | WS_VISIBLE.0 | BS_AUTOCHECKBOX as u32,
                ))
                .rect(FIELD_X + slot.0, y + 2, slot.1, 20)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };

        let meta_button = |slot: (i32, i32), y: i32, ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&crate::fl!("batch-rename-insert-metadata"))
                .style(WS_CHILD | WS_VISIBLE)
                .rect(FIELD_X + slot.0, y, slot.1, ROW_H)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };

        // ---- 名前付きプリセット（常時表示。#1452） ----
        label(
            &crate::fl!("batch-rename-preset-label"),
            MARGIN_H,
            PRESET_Y,
            LABEL_W,
            ID_PRESET_LABEL,
        )?;
        // `CBS_DROPDOWN`（編集可能）にするのは、**選ぶ欄と名前を付ける欄が同じ 1 つ**だから。
        // 候補から選べば呼び出し、打てば新しい名前になる。別の入力ダイアログを重ねると、
        // モーダルの上にモーダルが乗って「保存したのはどの状態か」が見えなくなる。
        //
        // COMBOBOX の高さは**ドロップダウンを開いたときの高さ**として解釈される
        // （`file_operation_dialog` と同じ。閉じているときの高さはフォントが決める）。
        ControlBuilder::new(window, dpi)
            .class(w!("COMBOBOX"))
            .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWN as u32))
            .rect(
                FIELD_X + PRESET_SLOTS[0].0,
                PRESET_Y,
                PRESET_SLOTS[0].1,
                PRESET_COMBO_DROP_H,
            )
            .id(ID_PRESET_COMBO)
            .build()?;
        let preset_button = |text: &str, slot: (i32, i32), ctrl_id: i32| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(FIELD_X + slot.0, PRESET_Y, slot.1, ROW_H)
                .id(ctrl_id)
                .build()?;
            Ok(())
        };
        preset_button(
            &crate::fl!("batch-rename-preset-save"),
            PRESET_SLOTS[1],
            ID_PRESET_SAVE,
        )?;
        preset_button(
            &crate::fl!("batch-rename-preset-delete"),
            PRESET_SLOTS[2],
            ID_PRESET_DELETE,
        )?;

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
            REPLACE_ROW2_SLOTS[0],
            ROW2_Y,
            ID_REPLACE_EDIT,
            edit_style,
        )?;
        meta_button(REPLACE_ROW2_SLOTS[1], ROW2_Y, ID_REPLACE_META_BUTTON)?;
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
        meta_button(SEQ_ROW2_SLOTS[5], ROW2_Y, ID_SEQ_META_BUTTON)?;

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

        let lv_style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT);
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
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, SUMMARY_Y, LIST_W, 20)
            .id(ID_SUMMARY)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let btn_y = s(BUTTON_Y, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("batch-rename-execute"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | BS_DEFPUSHBUTTON as u32,
            ))
            .rect_raw(btn_xs[0], btn_y, s(96, dpi), s(BUTTON_H, dpi))
            .id(id::ID_OK)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("batch-rename-cancel"))
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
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

    /// [`RuleInputs`] と [`scope`](Self::scope) を全コントロールへ書き戻す
    /// （[`read_inputs`](Self::read_inputs) の逆）。プリセット呼出でのみ使う。
    ///
    /// **[`read_inputs`](Self::read_inputs) が読む全ての欄をここでも書く。** 片方だけに欄が
    /// 増えると、その欄はプリセットに保存はされるのに呼び出しても戻らない
    /// （[`RuleInputs`] を分解して受けることでビルドが落ちるようにしてある）。
    ///
    /// EDIT への `SetWindowTextW` は `EN_CHANGE` を**同期で**親へ投げるが、ここへ来る時点で
    /// `dialog_wnd_proc` が状態を借りているため、その通知は `try_borrow_mut` に弾かれて何も
    /// しない。だからプレビューは欄ごとに走らず、呼び出し元
    /// （[`apply_preset`](Self::apply_preset)）が最後に 1 回取り直す。仮にこの前提が崩れても
    /// 余計な再計算が挟まるだけで、最後の 1 回が正しい状態に落ち着く。
    fn write_inputs(&self, window: HWND) {
        // [`to_preset`](RuleInputs::to_preset) と同じ理由で分解して受ける
        // （欄を足したらビルドが落ち、書き戻しの追加を忘れられないようにする）。
        let RuleInputs {
            op,
            search,
            replace,
            mode,
            ignore_case,
            seq_prefix,
            seq_suffix,
            seq_start,
            seq_step,
            seq_width,
            pad_auto,
            pad_width,
            pad_target,
            case_mode,
        } = &self.inputs;
        select_radio(window, OP_RADIO_IDS, op_ctrl_id(*op));
        set_control_text(window, ID_SEARCH_EDIT, search);
        set_control_text(window, ID_REPLACE_EDIT, replace);
        select_radio(window, MODE_RADIO_IDS, mode_ctrl_id(*mode));
        set_checked(window, ID_CASE_CHECK, *ignore_case);
        set_control_text(window, ID_SEQ_PREFIX_EDIT, seq_prefix);
        set_control_text(window, ID_SEQ_SUFFIX_EDIT, seq_suffix);
        set_control_text(window, ID_SEQ_START_EDIT, &seq_start.to_string());
        set_control_text(window, ID_SEQ_STEP_EDIT, &seq_step.to_string());
        set_control_text(window, ID_SEQ_WIDTH_EDIT, &seq_width.to_string());
        set_checked(window, ID_PAD_AUTO_CHECK, *pad_auto);
        set_control_text(window, ID_PAD_WIDTH_EDIT, &pad_width.to_string());
        select_radio(
            window,
            PAD_TARGET_RADIO_IDS,
            pad_target_ctrl_id(*pad_target),
        );
        set_control_text(
            window,
            ID_PAD_NTH_EDIT,
            &pad_nth_value(*pad_target).to_string(),
        );
        select_radio(window, CASE_MODE_RADIO_IDS, case_mode_ctrl_id(*case_mode));
        set_checked(window, ID_EXT_CHECK, self.scope == ExtensionScope::FullName);
    }

    /// コンボで選ばれたプリセットを全コントロールへ流し込み、プレビューを取り直す。
    fn apply_preset(&mut self, window: HWND, index: usize) {
        let Some(preset) = self.presets.get(index) else {
            return;
        };
        // ボタンの有効/無効は**その登録の名前から直に**決める。コンボの編集欄を読み直すと、
        // `CBN_SELCHANGE` が届く時点で編集欄が更新済みかを Win32 が保証しないぶん古い名前を
        // 引きうる（呼び出したばかりの登録なのに「削除」が押せない）。名前の欄そのものは
        // コンボが自分で更新するので、こちらからは書かない——ドロップダウンが開いている間に
        // 届く通知（`CBN_SELENDOK`）でも同じ経路を通るため、開いている最中に編集欄へ書かない。
        let name = preset.name.clone().unwrap_or_default();
        let (inputs, scope) = RuleInputs::from_preset(preset);
        self.inputs = inputs;
        self.scope = scope;
        self.write_inputs(window);
        // 復元した値でプレビューを取り直す。`refresh_preview` はコントロールを読み直すので、
        // `write_inputs` で書いた値がそのまま読み戻る（＝丸めの後の値で揃う）。
        self.refresh_preview(window);
        self.apply_preset_button_states(window, &name);
    }

    /// 「保存」。コンボの編集欄の名前で、いまの入力一式を登録する。
    ///
    /// 同名があるときは上書き確認を出す——プリセットは手で詰め直すのに手間が掛かるもので、
    /// 名前が偶然ぶつかっただけで黙って消えると取り返しがつかない。
    fn on_preset_save(&mut self, window: HWND) {
        let name = normalize_preset_name(&edit_text(window, ID_PRESET_COMBO));
        if name.is_empty() {
            return;
        }
        if find_preset(&self.presets, &name).is_some()
            && !DialogHelper::confirm_yes_no(
                window,
                &crate::fl!("batch-rename-title"),
                &crate::fl!(
                    "batch-rename-preset-overwrite-confirm",
                    name = name.as_str()
                ),
            )
        {
            return;
        }
        // 保存するのは**コントロールの現在値**。`self.inputs` は直近の `refresh_preview` で
        // 更新済みだが、それに頼ると「読み取りが走らない経路が増えたら古い値を保存する」形に
        // なるので、ここで必ず読み直す。
        self.read_inputs(window);
        upsert_preset(&mut self.presets, self.inputs.to_preset(&name, self.scope));
        self.presets_dirty = true;
        fill_preset_combo(window, &self.presets);
        set_preset_combo_selection(window, find_preset(&self.presets, &name));
        self.refresh_preset_buttons(window);
    }

    /// 「削除」。コンボの編集欄の名前と完全一致する登録を消す。
    fn on_preset_delete(&mut self, window: HWND) {
        let name = normalize_preset_name(&edit_text(window, ID_PRESET_COMBO));
        let Some(index) = find_preset(&self.presets, &name) else {
            return;
        };
        if !DialogHelper::confirm_yes_no(
            window,
            &crate::fl!("batch-rename-title"),
            &crate::fl!("batch-rename-preset-delete-confirm", name = name.as_str()),
        ) {
            return;
        }
        self.presets.remove(index);
        self.presets_dirty = true;
        fill_preset_combo(window, &self.presets);
        // 消した名前は候補に無いので選択を外す。編集欄の文字はそのまま残す——同じ名前で
        // 付け直したいときに打ち直さずに済む。
        set_preset_combo_selection(window, None);
        set_control_text(window, ID_PRESET_COMBO, &name);
        self.refresh_preset_buttons(window);
    }

    /// 「保存」「削除」の有効/無効を、コンボの編集欄の名前から決める。
    fn refresh_preset_buttons(&self, window: HWND) {
        let name = edit_text(window, ID_PRESET_COMBO);
        self.apply_preset_button_states(window, &name);
    }

    /// 与えた名前で「保存」「削除」の有効/無効を決める（判定は [`preset_button_states`]）。
    ///
    /// `EnableWindow(FALSE)` は対象がフォーカスを持っているとフォーカスを NULL にするので、
    /// 「押した直後にそのボタンを無効化する」形は原理的にキーボードを殺しうる。**が、この 2 つの
    /// ボタンについては実機で起きない**——無効化へ至る経路は「保存」「削除」（どちらも直前に
    /// 確認の `MessageBox` を出す）と名前の打鍵の 3 つで、前者では MessageBox が閉じるときに
    /// 所有者へフォーカスを返すため押した時点のボタンは既にフォーカスを持たず（実測: 削除直後の
    /// `GetFocus()` はダイアログ窓自身）、後者ではフォーカスは名前の欄にある。
    ///
    /// 先に逃がす分岐を書いてみたが、上記のとおり**どの経路からも通らなかった**ので置いていない
    /// ——通らないコードは、次に読む人へ「ここは守られている」という嘘の安心を与える。
    fn apply_preset_button_states(&self, window: HWND, name: &str) {
        let (can_save, can_delete) = preset_button_states(&self.presets, name);
        enable_control(window, ID_PRESET_SAVE, can_save);
        enable_control(window, ID_PRESET_DELETE, can_delete);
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
    ///
    /// メタデータトークンの値は [`scan`](Self::scan) から引く。読み終えるまでは `Pending` で、
    /// プランは実行不可になる（#2573）。
    fn recompute(&mut self) {
        let rule = match self.inputs.build_rule(&self.items, self.scope) {
            Ok(rule) => {
                self.pattern_error = None;
                rule
            }
            Err(error) => {
                self.pattern_error = Some(error);
                self.rule_needs_scan = false;
                self.rule_needs_times = false;
                self.plan = RenamePlan::default();
                return;
            }
        };
        self.rule_needs_scan = rule.needs_scan();
        self.rule_needs_times = rule.needs_fs_times();
        let case = self.case;
        let fs = self.fs.as_ref();
        let scan = &self.scan;
        let needs_times = self.rule_needs_times;
        let names = &self.folder_names;
        self.plan = build_plan(
            &self.items,
            rule.as_ref(),
            self.scope,
            case,
            |p| self.existing.exists(fs, case, p),
            &|i| TokenLookup {
                names: names
                    .get(i)
                    .map(|(parent, grandparent)| PathNames {
                        parent: parent.as_deref(),
                        grandparent: grandparent.as_deref(),
                    })
                    .unwrap_or_default(),
                scanned: scan_lookup(scan, i, needs_times),
                item: None,
            },
        );
    }

    /// 現在のルールが読み取りの要るトークンを使い、まだ読み始めていなければワーカーを起こす。
    ///
    /// トークンを使わない間は何も読まない。起こした時点のプランは既に `Pending` で組まれて
    /// いる（[`scan_lookup`] は読み終えるまで `Pending`）ので、組み直しは要らない。リゾルバーが
    /// 無くても日時は FS から読めるので、ワーカーは起こす（メタデータだけが値なしになる）。
    fn start_scan_if_needed(&mut self, window: HWND) {
        let Some(times) = scan_to_start(self.rule_needs_scan, self.rule_needs_times, &self.scan)
        else {
            return;
        };
        self.scan = ScanState::Running { times };
        spawn_scan(
            self.items.clone(),
            self.metadata_resolver.clone(),
            times.then(|| Arc::clone(&self.fs)),
            Arc::clone(&self.scan_cancel.0),
            Arc::clone(&self.scan_slot),
            window.0 as isize,
        );
    }

    /// ワーカーの結果が届いていれば取り込み、プレビューを取り直す。
    ///
    /// 完了の知らせ（[`WM_APP_METADATA_SCANNED`]）は、状態を借りているフレームの中で別のモーダルな
    /// ループ（メニュー・確認ダイアログ）が回っている間に届くと捨てられる。結果そのものは受け渡し口に
    /// 残っているので、そうしたループから戻った直後にも呼んで取りこぼさない。何度呼んでも、
    /// 受け渡し口が空なら何もしない。
    fn apply_scan_result(&mut self, window: HWND) {
        let ScanState::Running { times } = self.scan else {
            return;
        };
        let Some(results) = take_scan_result(&self.scan_slot) else {
            return;
        };
        self.scan = ScanState::Done {
            facts: align_scan_results(&self.items, results),
            times,
        };
        self.refresh_preview(window);
    }

    /// 挿入ボタンを押したときの処理。トークン一覧から選ばせ、挿入先の欄へ差し込む。
    ///
    /// 差し込みで `EN_CHANGE` が同期で届くが、ここは状態を借りているフレームの中なので無視される。
    /// プレビューは自分で取り直す。
    fn on_insert_metadata(&mut self, window: HWND, button_id: i32) {
        self.read_inputs(window);
        let Some(target) = insert_target(self.inputs.op, self.last_token_edit) else {
            return;
        };
        let token = pick_token(window, button_id);
        // メニューの間に届いて捨てられた完了の知らせを拾う。
        self.apply_scan_result(window);
        let Some(token) = token else {
            return;
        };
        insert_into_edit(window, target, token);
        self.refresh_preview(window);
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
            Some(error) => error.summary(),
            None => plan_summary(&self.plan),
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
        self.start_scan_if_needed(window);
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
                if let Some(entry) = self.plan.entries.get(row) {
                    match entry.status {
                        EntryStatus::Conflict(_) => {
                            cd.clrText = CONFLICT_COLOR;
                            return LRESULT(CDRF_NEWFONT as isize);
                        }
                        // 値なしでスキップする行は、衝突（赤）と混ざらないよう灰色にする。
                        EntryStatus::MissingValue => {
                            cd.clrText = COLORREF(unsafe { GetSysColor(COLOR_GRAYTEXT) });
                            return LRESULT(CDRF_NEWFONT as isize);
                        }
                        _ => {}
                    }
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
        fill_preset_combo(window, &self.presets);
        self.refresh_preview(window);
        self.refresh_preset_buttons(window);
        unsafe {
            if let Ok(edit) = GetDlgItem(Some(window), ID_SEARCH_EDIT) {
                let _ = SetFocus(Some(edit));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id_val: i32, code: u32) -> LRESULT {
        let result = self.handle_command(window, id_val, code);
        // 確認ダイアログ（プリセットの上書き・削除）の間に届いて捨てられた完了の知らせを拾う。
        // 閉じる操作の後（窓が無い）は何もしない。
        if unsafe { IsWindow(Some(window)) }.as_bool() {
            self.apply_scan_result(window);
        }
        result
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        _wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_APP_METADATA_SCANNED {
            self.apply_scan_result(window);
            return Some(LRESULT(0));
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

impl DialogState {
    fn handle_command(&mut self, window: HWND, id_val: i32, code: u32) -> LRESULT {
        match id_val {
            // オートラジオ/チェックは通知前に状態が反転済み。実際の状態を読んでから
            // 組み立てるので、通知が重複しても結果は変わらない。
            v if TOGGLE_IDS.contains(&v) => {
                self.refresh_preview(window);
            }
            // 入力のたびにプランを再計算してプレビューを更新する。EDIT は同じ id で
            // `EN_SETFOCUS` 等も送ってくるので `EN_CHANGE` に絞る。
            v if EDIT_IDS.contains(&v) => {
                if code == EN_CHANGE {
                    self.refresh_preview(window);
                } else if code == EN_SETFOCUS && token_edit_ids_contain(v) {
                    // 挿入ボタンがトークンを差し込む欄（最後にフォーカスがあった欄）を覚える。
                    self.last_token_edit = Some(v);
                }
            }
            // メタデータトークンの挿入ボタン（#2573）。
            v if META_BUTTON_IDS.contains(&v) => {
                if code == BN_CLICKED {
                    self.on_insert_metadata(window, v);
                }
            }
            // プリセットのコンボ（#1452）。**通知コードで分ける**——分けないと候補の選択と
            // 名前の打鍵が同じ 1 つのイベントに見える。
            ID_PRESET_COMBO => match code {
                // 候補を選んだ: そのプリセットを呼び出す。
                //
                // **`CBN_SELCHANGE` だけでは足りない。** これは選択が「変わった」ときにしか
                // 飛ばないので、呼び出した後に欄を手でいじってから同じ項目を選び直す
                // ——つまり「元に戻したい」という一番自然な操作——で何も起きない。
                // 利用者からは、名前は出ているのに戻らないようにしか見えない。
                // 選択の確定そのものを表す `CBN_SELENDOK` も同じ経路へ通す。両方届いても
                // [`apply_preset`](DialogState::apply_preset) は同じ値を書くだけなので
                // 二重に効いても結果は変わらない。**取り消し（Esc）で飛ぶ
                // `CBN_SELENDCANCEL` / `CBN_CLOSEUP` は拾わない**——そちらで拾うと、
                // 選ぶのをやめただけで編集中の値が消える。
                CBN_SELCHANGE | CBN_SELENDOK => {
                    if let Some(index) = preset_combo_selection(window) {
                        self.apply_preset(window, index);
                    } else {
                        self.refresh_preset_buttons(window);
                    }
                }
                // 名前を打った: 呼び出しはせず、ボタンの有効/無効だけ追随させる。
                CBN_EDITCHANGE => {
                    self.refresh_preset_buttons(window);
                }
                _ => {}
            },
            ID_PRESET_SAVE => {
                self.on_preset_save(window);
            }
            ID_PRESET_DELETE => {
                self.on_preset_delete(window);
            }
            id::ID_OK => {
                // 名前の欄で押した Enter は「保存」にする（#1452）。
                //
                // このダイアログは実ダイアログではないので `DM_GETDEFID` に答えられず、
                // `IsDialogMessageW` は VK_RETURN を無条件で `WM_COMMAND(IDOK)` へ落とす
                // （下の「既定ボタンが無効でも届きうる」と同じ経路）。畳まないと、
                // **プリセット名を打って保存のつもりで押した Enter で一括リネームが走る。**
                // Undo できるとはいえ、保存の打鍵で破壊的操作が起きるのは驚きである。
                //
                // 判定に [`is_focus_within`] を使うのは必須。コンボはフォーカスを内側の EDIT へ
                // 渡すので、等値で書くとこの分岐は**実機で 1 度も通らない**（実測済み）。
                if is_focus_within(window, ID_PRESET_COMBO) {
                    self.on_preset_save(window);
                    return LRESULT(0);
                }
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
}

/// 一括リネームダイアログの結末。
///
/// **プランとプリセットは独立に返す。** プリセットを保存してからリネーム自体はキャンセルする
/// のは普通の流れなので、`plan` が `None` でも `presets` は返る（#1452）。設定への書き出しは
/// 呼び出し側が行う——ダイアログに `ConfigStore` を持たせない（I/O を UI の内側へ入れない）。
#[derive(Default)]
pub struct BatchRenameDialogOutcome {
    /// 実行が選ばれたときのプラン。キャンセルなら `None`。
    pub plan: Option<RenamePlan>,
    /// プリセットの一覧。**利用者が保存・削除したときだけ** `Some`（＝保存すべき新しい一覧）。
    /// 触っていなければ `None` で、呼び出し側は設定に手を付けない。
    pub presets: Option<Vec<BatchRenamePresetConfig>>,
}

pub struct BatchRenameDialog;

impl BatchRenameDialog {
    /// 一括リネームダイアログをモーダルで表示し、実行が選ばれたらそのプランを返す。
    ///
    /// `items` は `(パス, 表示名)` の列で、`FileOperationController::get_selected_items` の
    /// 戻り値をそのまま渡せる。一覧の表示順で並んでいるため、連番はこの順で採番される。
    /// `fs` は既存ファイル衝突の判定に使う。`presets` は設定から読んだ名前付きプリセット（#1452）。
    /// `metadata_resolver` は置換文字列・連番の前置き/後置きのメタデータトークン（#2573）を
    /// 展開するための読み取り口。トークンを使うルールになった時点でダイアログ自前のワーカーが
    /// 読み、ダイアログを閉じると取り消す。`None` ならトークンは全項目で値なしになる。
    pub fn show(
        parent: HWND,
        items: Vec<(PathBuf, String)>,
        fs: Arc<dyn FileSystem>,
        presets: Vec<BatchRenamePresetConfig>,
        h_font: HFONT,
        metadata_resolver: Option<Arc<dyn RoleResolver>>,
    ) -> BatchRenameDialogOutcome {
        if items.is_empty() {
            return BatchRenameDialogOutcome::default();
        }
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        // 衝突判定のキーは対象 FS の大小区別に従う（#970）。スナップショットの集合も
        // プラン算出も同じ値で正規化しないと、大小違いの既存ファイルを取りこぼす。
        let case = fs.name_equivalence();
        // 既存衝突判定用のスナップショットは、ウィンドウを作る前に 1 度だけ取る。
        let existing = collect_existing(&fs, &items, case);
        let folder_names = items
            .iter()
            .map(|(path, _)| item_folder_names(path))
            .collect();
        let state = Rc::new(RefCell::new(DialogState {
            items,
            folder_names,
            fs,
            case,
            existing,
            inputs: RuleInputs::default(),
            scope: ExtensionScope::Stem,
            shown_op: None,
            pattern_error: None,
            rule_needs_scan: false,
            rule_needs_times: false,
            scan: ScanState::NotStarted,
            scan_slot: ScanSlot::default(),
            scan_cancel: CancelOnDrop(Arc::new(AtomicBool::new(false))),
            metadata_resolver,
            last_token_edit: None,
            plan: RenamePlan::default(),
            result: None,
            presets: sanitize_presets(presets),
            presets_dirty: false,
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
                    BatchRenameDialogOutcome {
                        plan: st.result.take(),
                        presets: st.presets_dirty.then(|| std::mem::take(&mut st.presets)),
                    }
                }
            }
            Err(e) => {
                log::error!("BatchRenameDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                BatchRenameDialogOutcome::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::batch_rename::RenamePlanEntry;
    use crate::domain::item_metadata::ItemMetadata;
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::tests::mocks::file_system_mock::{CallLog, MockFileSystem};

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

    // ---- 既存衝突のスナップショット（#2130） ----

    /// モックの `list_directory` は登録済みの親なら内部で `exists` を呼ばないので、
    /// 記録に残る `Exists` はすべて [`ExistingSnapshot::exists`] のフォールバック由来になる。
    fn listing(parent: &str, names: &[&str]) -> Vec<crate::domain::file_system::FileItem> {
        names
            .iter()
            .map(|n| {
                crate::domain::file_system::FileItem::new(
                    n.to_string(),
                    PathBuf::from(parent).join(n),
                    crate::domain::file_system::FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect()
    }

    fn count_listings(calls: &[CallLog]) -> usize {
        calls
            .iter()
            .filter(|c| matches!(c, CallLog::ListDirectory(_)))
            .count()
    }

    fn exists_probes(calls: &[CallLog]) -> Vec<PathBuf> {
        calls
            .iter()
            .filter_map(|c| match c {
                CallLog::Exists(p) => Some(p.clone()),
                _ => None,
            })
            .collect()
    }

    /// 別フォルダーにまたがる対象（`search://` / `tag://{id}` からの入口）でも、列挙は
    /// **親ごとに 1 回**で、その後の問い合わせは何度繰り返しても `fs.exists` へ落ちない（#2130）。
    ///
    /// 旧実装は「全項目が同一フォルダー」でなければ集合を作らず、入力 1 文字ごとに選択件数ぶん
    /// `exists` を UI スレッドで叩いていた。
    #[test]
    fn collect_existing_lists_each_parent_once_for_scattered_items() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("C:\\a"),
            listing("C:\\a", &["x.txt", "z.txt"]),
        );
        mock.set_directory_listing(PathBuf::from("C:\\b"), listing("C:\\b", &["y.txt"]));
        let fs: Arc<dyn FileSystem> = mock.clone();
        let items = vec![
            (PathBuf::from("C:\\a\\x.txt"), "x.txt".to_string()),
            (PathBuf::from("C:\\b\\y.txt"), "y.txt".to_string()),
            (PathBuf::from("C:\\a\\z.txt"), "z.txt".to_string()),
        ];
        let case = fs.name_equivalence();

        let snapshot = collect_existing(&fs, &items, case);

        // 入力 2 回分（1 文字ごとの再計算）を模して、全項目の新パスを 2 周問い合わせる。
        for round in ["n", "ne"] {
            for (old, _) in &items {
                let new_path = old.with_file_name(format!("{round}.txt"));
                assert!(!snapshot.exists(fs.as_ref(), case, &new_path));
            }
        }

        let calls = mock.get_calls();
        assert_eq!(count_listings(&calls), 2, "親ごとに 1 回の列挙: {calls:?}");
        assert!(
            exists_probes(&calls).is_empty(),
            "列挙済みの親配下で exists が呼ばれた: {calls:?}"
        );
    }

    /// 集合は親ごとに分かれ、同名でも別の親では衝突にならない。比較キーは `case` で正規化する
    /// （#970: `IgnoreCase` なら大小違いも衝突）。
    #[test]
    fn existing_snapshot_distinguishes_parents() {
        let mock = MockFileSystem::new(vec![]);
        mock.set_directory_listing(PathBuf::from("C:\\a"), listing("C:\\a", &["x.txt"]));
        mock.set_directory_listing(
            PathBuf::from("C:\\b"),
            listing("C:\\b", &["y.txt", "taken.txt"]),
        );
        let fs: Arc<dyn FileSystem> = Arc::new(mock);
        let items = vec![
            (PathBuf::from("C:\\a\\x.txt"), "x.txt".to_string()),
            (PathBuf::from("C:\\b\\y.txt"), "y.txt".to_string()),
        ];
        let case = fs.name_equivalence();
        assert_eq!(case, NameEquivalence::IgnoreCase);

        let snapshot = collect_existing(&fs, &items, case);

        assert!(snapshot.exists(fs.as_ref(), case, Path::new("C:\\b\\taken.txt")));
        assert!(snapshot.exists(fs.as_ref(), case, Path::new("C:\\b\\TAKEN.TXT")));
        assert!(!snapshot.exists(fs.as_ref(), case, Path::new("C:\\a\\taken.txt")));
    }

    /// 列挙に失敗した親の配下**だけ** `fs.exists` へ落ちる。列挙できた親の配下は集合引きのまま。
    ///
    /// 落ちる条件: 1 親の失敗で全体を `exists` へ落とす（旧設計の名残）／失敗した親を空集合で
    /// 載せて `exists` を呼ばない（その親の既存ファイルを取りこぼす）。
    #[test]
    fn existing_snapshot_falls_back_to_exists_only_for_unlisted_parent() {
        // `C:\b` は登録も実在もしないので `list_directory` が `PathNotFound` で失敗する。
        // `C:\b\new.txt` だけ実在させ、フォールバックが本物の答えを返すことも見る。
        let mock = Arc::new(MockFileSystem::new(vec!["C:\\b\\new.txt"]));
        mock.set_directory_listing(PathBuf::from("C:\\a"), listing("C:\\a", &["x.txt"]));
        let fs: Arc<dyn FileSystem> = mock.clone();
        let items = vec![
            (PathBuf::from("C:\\a\\x.txt"), "x.txt".to_string()),
            (PathBuf::from("C:\\b\\y.txt"), "y.txt".to_string()),
        ];
        let case = fs.name_equivalence();

        let snapshot = collect_existing(&fs, &items, case);
        // 収集中の記録（列挙失敗時にモックが内部で呼ぶ `exists(C:\b)`）は問い合わせと区別する。
        let before = mock.get_calls().len();

        for _ in 0..2 {
            assert!(!snapshot.exists(fs.as_ref(), case, Path::new("C:\\a\\new.txt")));
            assert!(snapshot.exists(fs.as_ref(), case, Path::new("C:\\b\\new.txt")));
        }

        let calls = mock.get_calls();
        let probes = exists_probes(&calls[before..]);
        assert_eq!(
            probes,
            vec![PathBuf::from("C:\\b\\new.txt"); 2],
            "列挙できなかった親の配下だけが exists へ落ちる: {calls:?}"
        );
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
            EntryStatus::Pending,
            EntryStatus::MissingValue,
        ];
        for v in &variants {
            assert!(!status_text(v).is_empty(), "{v:?} の表示文字列が空");
        }
        // 読み込み中・値なしは他の状態と取り違えない（以前は両方が「変更なし」の文言を流用していた）。
        let texts: HashSet<String> = variants.iter().map(status_text).collect();
        assert_eq!(texts.len(), variants.len(), "状態の文言が重複している");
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

    /// 読み込み中（`Pending`）を含むプランは、他に変更対象があっても実行させない（#2573）。
    ///
    /// 落ちる条件: `plan_can_execute` が `has_pending` を見ない（読み終える前の名前で実行できる）。
    #[test]
    fn can_execute_is_blocked_while_pending() {
        let plan = RenamePlan {
            entries: vec![entry(EntryStatus::Ok), entry(EntryStatus::Pending)],
        };
        assert!(!plan_can_execute(&plan));
        assert!(!can_execute_state(None, &plan));
        // 読み終えて値なし（スキップ）になった項目は止めない。
        let skipped = RenamePlan {
            entries: vec![entry(EntryStatus::Ok), entry(EntryStatus::MissingValue)],
        };
        assert!(can_execute_state(None, &skipped));
    }

    /// サマリ: 読み込み中は専用文言、スキップがあれば内訳に足し、無ければ従来の文言。
    #[test]
    fn plan_summary_distinguishes_loading_and_skipped() {
        let plain = plan_summary(&RenamePlan {
            entries: vec![entry(EntryStatus::Ok)],
        });
        let skipped = plan_summary(&RenamePlan {
            entries: vec![entry(EntryStatus::Ok), entry(EntryStatus::MissingValue)],
        });
        let loading = plan_summary(&RenamePlan {
            entries: vec![entry(EntryStatus::Ok), entry(EntryStatus::Pending)],
        });
        assert_ne!(plain, skipped);
        assert_ne!(plain, loading);
        assert_ne!(skipped, loading);
    }

    /// パターンが不正な間は、たとえプラン側が実行可能に見えても実行させない（#936）。
    #[test]
    fn can_execute_is_blocked_while_pattern_is_invalid() {
        let plan = RenamePlan {
            entries: vec![entry(EntryStatus::Ok)],
        };
        assert!(can_execute_state(None, &plan));

        let err = RuleError::Pattern("unclosed group".to_string());
        assert!(!can_execute_state(Some(&err), &plan));
        // 書式エラーでも同じく実行させない（#2573）。
        let err = RuleError::InvalidDateFormat("%Q".to_string());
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
        let rows: [&[(i32, i32)]; 10] = [
            &PRESET_SLOTS,
            &OP_RADIOS,
            &MODE_RADIOS,
            &CASE_MODE_RADIOS,
            &CHECK_COLUMNS,
            &REPLACE_ROW2_SLOTS,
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
            .chain(PRESET_IDS)
            .chain(OP_RADIO_IDS)
            .chain(MODE_RADIO_IDS)
            .chain(CASE_MODE_RADIO_IDS)
            .chain(PAD_TARGET_RADIO_IDS)
        {
            assert!(
                ALL_CONTROL_IDS.contains(id_val),
                "{id_val} が ALL_CONTROL_IDS に無い"
            );
        }
    }

    /// ラジオ群の一覧が、`*_ctrl_id` の写像とちょうど一致する（#1452）。
    ///
    /// [`select_radio`] は**群の全員へ `BM_SETCHECK` を送る**ことで排他を作るので、群から
    /// 漏れた ID は「他の選択を消す」対象にならない。プリセットを呼び出したときに前の
    /// 選択が残り、ラジオが 2 つ点いたまま「どちらが効いているのか分からない」状態になる。
    /// 逆に群に余計な ID が混ざれば、関係の無いコントロールのチェックを消して回る。
    #[test]
    fn radio_groups_match_ctrl_id_mapping() {
        let cases: [(&[i32], Vec<i32>); 4] = [
            (
                OP_RADIO_IDS,
                ALL_OPERATIONS.into_iter().map(op_ctrl_id).collect(),
            ),
            (
                MODE_RADIO_IDS,
                ALL_SEARCH_MODES.into_iter().map(mode_ctrl_id).collect(),
            ),
            (
                CASE_MODE_RADIO_IDS,
                ALL_CASE_MODES.into_iter().map(case_mode_ctrl_id).collect(),
            ),
            (
                PAD_TARGET_RADIO_IDS,
                ALL_PAD_TARGETS
                    .into_iter()
                    .map(pad_target_ctrl_id)
                    .collect(),
            ),
        ];
        for (group, mapped) in cases {
            let group_set: HashSet<i32> = group.iter().copied().collect();
            let mapped_set: HashSet<i32> = mapped.iter().copied().collect();
            assert_eq!(
                group_set, mapped_set,
                "ラジオ群 {group:?} と写像 {mapped:?} が食い違う"
            );
            assert_eq!(group_set.len(), group.len(), "群に重複がある: {group:?}");
        }
    }

    // ---- メタデータトークン（#2573） ----

    /// 挿入メニューが差し込む文字列は、全部がトークンとして解釈される（綴りの食い違いで
    /// 「挿入したのに展開されない」を作らない）。
    ///
    /// 落ちる条件: メニューのトークン綴りが `RenameTemplate` の解釈と食い違う／書式が不正。
    #[test]
    fn token_menu_items_parse_as_tokens() {
        let menu = token_menu();
        assert_eq!(menu.len(), 14);
        for (label, token) in &menu {
            assert!(!label.is_empty(), "{token} の表示名が空");
            let template = crate::application::rename_tokens::RenameTemplate::parse(token)
                .unwrap_or_else(|e| panic!("{token} が解析できない: {e}"));
            assert!(
                template.has_tokens(),
                "{token} がトークンとして解釈されない"
            );
        }
        let distinct: HashSet<&str> = menu.iter().map(|(_, t)| *t).collect();
        assert_eq!(distinct.len(), menu.len(), "トークンが重複している");
        let labels: HashSet<&str> = menu.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels.len(), menu.len(), "表示名が重複している");
        // 撮影日時の年月日_時分は、書式つきの形で差し込む。
        assert!(menu.iter().any(|(_, t)| *t == "{taken:%Y-%m-%d_%H%M}"));
        // 日時と所在（#1370）。
        for t in [
            "{created}",
            "{created:%Y-%m-%d}",
            "{modified}",
            "{modified:%Y-%m-%d}",
            "{parent}",
            "{grandparent}",
        ] {
            assert!(menu.iter().any(|(_, m)| *m == t), "{t} がメニューに無い");
        }
    }

    /// 挿入ボタンは置換・連番だけに属し、群は互いに素で、ボタン群の写像と一致する。
    #[test]
    fn meta_buttons_belong_to_replace_and_sequence_only() {
        assert!(REPLACE_IDS.contains(&ID_REPLACE_META_BUTTON));
        assert!(SEQ_IDS.contains(&ID_SEQ_META_BUTTON));
        for op in [Operation::Pad, Operation::Case] {
            assert!(
                !op_control_ids(op)
                    .iter()
                    .any(|id| META_BUTTON_IDS.contains(id)),
                "{op:?} に挿入ボタンが載っている"
            );
        }
        let in_groups: HashSet<i32> = ALL_OPERATIONS
            .into_iter()
            .flat_map(|op| op_control_ids(op).iter().copied())
            .filter(|id| META_BUTTON_IDS.contains(id))
            .collect();
        assert_eq!(in_groups, META_BUTTON_IDS.iter().copied().collect());
    }

    /// 挿入先: 最後にフォーカスがあった欄を優先し、今の操作で差し込めない欄は使わない。
    #[test]
    fn insert_target_follows_last_focused_edit() {
        assert_eq!(
            insert_target(Operation::Replace, None),
            Some(ID_REPLACE_EDIT)
        );
        assert_eq!(
            insert_target(Operation::Sequence, None),
            Some(ID_SEQ_PREFIX_EDIT)
        );
        assert_eq!(
            insert_target(Operation::Sequence, Some(ID_SEQ_SUFFIX_EDIT)),
            Some(ID_SEQ_SUFFIX_EDIT)
        );
        // 連番の後置きに居たあと置換へ切り替えたら、置換文字列欄へ（後置き欄は隠れている）。
        assert_eq!(
            insert_target(Operation::Replace, Some(ID_SEQ_SUFFIX_EDIT)),
            Some(ID_REPLACE_EDIT)
        );
        assert_eq!(insert_target(Operation::Case, Some(ID_REPLACE_EDIT)), None);
        // 挿入先になる欄は、`EN_SETFOCUS` を拾う入力欄の中にある。
        for id in [ID_REPLACE_EDIT, ID_SEQ_PREFIX_EDIT, ID_SEQ_SUFFIX_EDIT] {
            assert!(EDIT_IDS.contains(&id) && token_edit_ids_contain(id));
        }
        assert!(!token_edit_ids_contain(ID_SEARCH_EDIT));
    }

    /// 書式エラーは正規表現エラーと区別され、置換文字列・前置き・後置きのどれからも拾える。
    #[test]
    fn invalid_date_format_is_reported_as_such() {
        let bad = "{taken:%Q}";
        let replace = RuleInputs {
            op: Operation::Replace,
            search: "a".to_string(),
            replace: bad.to_string(),
            ..RuleInputs::default()
        };
        let prefix = RuleInputs {
            op: Operation::Sequence,
            seq_prefix: bad.to_string(),
            ..RuleInputs::default()
        };
        let suffix = RuleInputs {
            op: Operation::Sequence,
            seq_suffix: bad.to_string(),
            ..RuleInputs::default()
        };
        for inputs in [replace, prefix, suffix] {
            match inputs.build_rule(&items(&["a.txt"]), ExtensionScope::Stem) {
                Err(RuleError::InvalidDateFormat(fmt)) => assert_eq!(fmt, "%Q"),
                Err(other) => panic!("書式エラーが {other:?} になった"),
                Ok(_) => panic!("不正な書式がエラーにならなかった"),
            }
        }
        // 文言は種類ごとに別（カタログ未読込のテストではキー名が返るので、キーの違いを見る）。
        let a = RuleError::InvalidDateFormat("%Q".to_string()).summary();
        let b = RuleError::Pattern("%Q".to_string()).summary();
        assert_ne!(a, b);
    }

    /// 読み取りの開始は、トークンを使うルールになった最初の 1 回だけ。
    ///
    /// 落ちる条件: トークン無しで始める（I/O が走る）／始めた後にもう一度始める（二重読み）。
    #[test]
    fn scan_starts_only_when_tokens_used() {
        let running = |times| ScanState::Running { times };
        let done = |times| ScanState::Done {
            facts: vec![],
            times,
        };
        assert_eq!(scan_to_start(false, false, &ScanState::NotStarted), None);
        assert_eq!(
            scan_to_start(true, false, &ScanState::NotStarted),
            Some(false)
        );
        assert_eq!(scan_to_start(true, false, &running(false)), None);
        assert_eq!(scan_to_start(true, false, &done(false)), None);
        // 始めた後にトークンを消しても、再び始めない。
        assert_eq!(scan_to_start(false, false, &running(false)), None);
        assert_eq!(scan_to_start(false, false, &done(true)), None);
    }

    /// 日時は日時のトークンを使うときだけ読む（#1370）。メタデータだけで読み終えた後に日時の
    /// トークンが足されたら、日時込みで 1 度だけ読み直す。
    ///
    /// 落ちる条件: メタデータのトークンだけで日時まで読む（クラウドで項目数ぶん往復する）／
    /// 後から足された日時のトークンが読み直されず全項目スキップになる／読み直しを繰り返す。
    #[test]
    fn timestamps_are_read_only_for_date_tokens() {
        assert_eq!(
            scan_to_start(true, true, &ScanState::NotStarted),
            Some(true)
        );
        let without = ScanState::Done {
            facts: vec![ItemFacts::default()],
            times: false,
        };
        assert_eq!(scan_to_start(true, true, &without), Some(true));
        assert!(matches!(scan_lookup(&without, 0, true), Scanned::Pending));
        assert!(matches!(
            scan_lookup(&without, 0, false),
            Scanned::Ready(Some(_))
        ));
        // 読み直し中・読み直し後は始めない。
        assert_eq!(
            scan_to_start(true, true, &ScanState::Running { times: true }),
            None
        );
        let with = ScanState::Done {
            facts: vec![ItemFacts::default()],
            times: true,
        };
        assert_eq!(scan_to_start(true, true, &with), None);
        assert!(matches!(
            scan_lookup(&with, 0, true),
            Scanned::Ready(Some(_))
        ));
    }

    /// 読み終えるまでは `Pending`、終えたら項目ごとの値（範囲外は `Ready(None)`）。
    #[test]
    fn scan_lookup_is_pending_until_done() {
        let facts = ItemFacts {
            metadata: Some(Arc::new(ItemMetadata {
                title: Some("t".to_string()),
                ..ItemMetadata::default()
            })),
            ..ItemFacts::default()
        };
        assert!(matches!(
            scan_lookup(&ScanState::NotStarted, 0, false),
            Scanned::Pending
        ));
        assert!(matches!(
            scan_lookup(&ScanState::Running { times: false }, 0, false),
            Scanned::Pending
        ));
        let done = ScanState::Done {
            facts: vec![facts, ItemFacts::default()],
            times: false,
        };
        assert!(matches!(
            scan_lookup(&done, 0, false),
            Scanned::Ready(Some(f))
                if f.metadata.as_ref().and_then(|m| m.title.as_deref()) == Some("t")
        ));
        assert!(matches!(
            scan_lookup(&done, 1, false),
            Scanned::Ready(Some(f)) if f.metadata.is_none()
        ));
        // 範囲外は値なし（Pending にすると永久に実行できなくなる）。
        assert!(matches!(scan_lookup(&done, 9, false), Scanned::Ready(None)));
    }

    fn local_fs() -> LocalFileSystem {
        LocalFileSystem::new()
    }

    /// 落ちる条件: 日時を読まない／フォルダーの日時を値なしにする／リゾルバーが無いと日時まで
    /// 読まない（`{modified}` だけのルールが全項目スキップになる）。
    #[test]
    fn scan_items_reads_timestamps_for_files_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let file = dir.path().join("a.jpg");
        std::fs::write(&file, b"x").unwrap();
        let items = vec![
            (sub.clone(), "sub".to_string()),
            (file.clone(), "a.jpg".to_string()),
            (dir.path().join("missing"), "missing".to_string()),
        ];
        let fs = local_fs();
        let results = scan_items(&items, None, Some(&fs), &AtomicBool::new(false)).unwrap();
        for (i, path) in [sub, file].iter().enumerate() {
            let want = std::fs::metadata(path).unwrap();
            assert_eq!(results[i].1.modified, want.modified().ok(), "{path:?}");
            assert_eq!(results[i].1.created, want.created().ok(), "{path:?}");
            assert!(results[i].1.metadata.is_none());
        }
        assert_eq!(results[2].1, ItemFacts::default(), "実体の無いパスは値なし");

        // `fs` を渡さない回（メタデータのトークンだけ）は日時を読まない。
        let without = scan_items(&items, None, None, &AtomicBool::new(false)).unwrap();
        assert!(without.iter().all(|(_, f)| *f == ItemFacts::default()));
    }

    /// 落ちる条件: 仮想パスをパスの親から名前付けする（`gdrive://{id}` で `gdrive:` を返す）、
    /// または実パスの親を取りこぼす。
    #[test]
    fn folder_names_only_for_real_paths() {
        assert_eq!(
            item_folder_names(Path::new(r"C:\Photos\Trip\a.jpg")),
            (Some("Trip".into()), Some("Photos".into()))
        );
        assert_eq!(
            item_folder_names(Path::new(r"\\nas\share\Trip\a.jpg")),
            (Some("Trip".into()), None)
        );
        // シェルが指せない異常名を含む実パスでも、フォルダー名は組める。
        assert_eq!(
            item_folder_names(Path::new(r"C:\data\AUX\x.jpg")),
            (Some("AUX".into()), Some("data".into()))
        );
        for virtual_path in ["gdrive://abc123", "sftp://host/dir/a.jpg", "https://x/y/z"] {
            assert_eq!(
                item_folder_names(Path::new(virtual_path)),
                (None, None),
                "{virtual_path}"
            );
        }
    }

    /// 問い合わせの回数と、渡された項目を数えるリゾルバー。
    struct CountingResolver {
        calls: std::sync::Mutex<Vec<(usize, PathBuf, RoleKind)>>,
    }

    impl CountingResolver {
        fn new() -> Self {
            Self {
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl RoleResolver for CountingResolver {
        fn resolve(
            &self,
            item: &RoleItem,
            kind: RoleKind,
        ) -> Result<RoleValue, crate::domain::error::AppError> {
            self.calls
                .lock()
                .unwrap()
                .push((item.index, item.path.clone(), kind));
            Ok(RoleValue::Metadata(Some(Arc::new(ItemMetadata {
                title: Some(item.name.clone()),
                ..ItemMetadata::default()
            }))))
        }
    }

    /// 各項目を 1 回ずつ `Metadata` として問い合わせ、取り消し済みなら 1 回も問い合わせない。
    ///
    /// 落ちる条件: 項目を飛ばす／二重に読む／`Metadata` 以外の種別で問う／取り消しを見ない。
    #[test]
    fn scan_items_reads_each_item_once_and_honors_cancel() {
        let items = items(&["a.jpg", "b.jpg", "c.jpg"]);
        let resolver = CountingResolver::new();
        let cancel = AtomicBool::new(false);

        let results =
            scan_items(&items, Some(&resolver), None, &cancel).expect("取り消されていない");

        let calls = resolver.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3);
        for (i, (index, path, kind)) in calls.iter().enumerate() {
            assert_eq!(*index, i);
            assert_eq!(path, &items[i].0);
            assert_eq!(*kind, RoleKind::Metadata);
        }
        assert_eq!(results.len(), 3);
        assert_eq!(results[1].0, items[1].0);
        assert_eq!(
            results[1]
                .1
                .metadata
                .as_ref()
                .and_then(|m| m.title.as_deref()),
            Some("b.jpg")
        );

        // 取り消し済み: 何も読まず、結果も返さない。
        let cancelled = CountingResolver::new();
        assert!(scan_items(&items, Some(&cancelled), None, &AtomicBool::new(true)).is_none());
        assert!(cancelled.calls.lock().unwrap().is_empty());
    }

    /// 実在のフォルダーは `Directory` として問い合わせる（リゾルバーがプロパティストアを開かず
    /// 値なしにする）。ファイルと、実体の無いパスは `File`。
    ///
    /// 落ちる条件: 種別を固定で `File` にする（フォルダーにもプロパティストアが走る）。
    #[test]
    fn scan_items_passes_directory_type_for_real_folders() {
        struct TypeRecorder(std::sync::Mutex<Vec<FileType>>);
        impl RoleResolver for TypeRecorder {
            fn resolve(
                &self,
                item: &RoleItem,
                _kind: RoleKind,
            ) -> Result<RoleValue, crate::domain::error::AppError> {
                self.0.lock().unwrap().push(item.file_type);
                Ok(RoleValue::Metadata(None))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let file = dir.path().join("a.jpg");
        std::fs::write(&file, b"x").unwrap();
        let items = vec![
            (sub, "sub".to_string()),
            (file, "a.jpg".to_string()),
            (dir.path().join("missing"), "missing".to_string()),
        ];
        let recorder = TypeRecorder(std::sync::Mutex::new(Vec::new()));
        // 日時を読まない回（`std::fs` で種別を見る）と、読む回（`fs.get_item` で見る）の両方。
        let fs = local_fs();
        for fs in [None, Some(&fs as &dyn FileSystem)] {
            recorder.0.lock().unwrap().clear();
            scan_items(&items, Some(&recorder), fs, &AtomicBool::new(false)).unwrap();
            assert_eq!(
                *recorder.0.lock().unwrap(),
                vec![FileType::Directory, FileType::File, FileType::File]
            );
        }
    }

    /// 途中で取り消されたら、その項目以降を読まず結果も返さない。
    #[test]
    fn scan_items_stops_when_cancelled_midway() {
        struct CancelAfterFirst {
            cancel: Arc<AtomicBool>,
            calls: std::sync::atomic::AtomicUsize,
        }
        impl RoleResolver for CancelAfterFirst {
            fn resolve(
                &self,
                _item: &RoleItem,
                _kind: RoleKind,
            ) -> Result<RoleValue, crate::domain::error::AppError> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                self.cancel.store(true, Ordering::Relaxed);
                Ok(RoleValue::Metadata(None))
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let resolver = CancelAfterFirst {
            cancel: Arc::clone(&cancel),
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let result = scan_items(&items(&["a", "b", "c"]), Some(&resolver), None, &cancel);
        assert!(result.is_none());
        assert_eq!(resolver.calls.load(Ordering::Relaxed), 1);
    }

    /// 元パスが項目と一致しない結果は適用しない（別の項目の値として使わない）。
    ///
    /// 落ちる条件: 添字だけで結果を当てて、パスの食い違いを無視する。
    #[test]
    fn scan_result_ignored_on_path_mismatch() {
        let items = items(&["a.jpg", "b.jpg", "c.jpg"]);
        let meta = |t: &str| ItemFacts {
            metadata: Some(Arc::new(ItemMetadata {
                title: Some(t.to_string()),
                ..ItemMetadata::default()
            })),
            ..ItemFacts::default()
        };
        let title = |f: &ItemFacts| f.metadata.as_ref().and_then(|m| m.title.clone());
        let results: ScanResults = vec![
            (items[0].0.clone(), meta("a")),
            // 2 件目は別のパスの結果（項目が入れ替わった後の古い結果）。
            (PathBuf::from("C:\\d\\other.jpg"), meta("other")),
            (items[2].0.clone(), meta("c")),
        ];
        let aligned = align_scan_results(&items, results);
        assert_eq!(aligned.len(), 3);
        assert_eq!(title(&aligned[0]).as_deref(), Some("a"));
        assert_eq!(
            aligned[1],
            ItemFacts::default(),
            "パス不一致の結果が適用された"
        );
        assert_eq!(title(&aligned[2]).as_deref(), Some("c"));

        // 結果が項目より短いときも、足りない分は値なし。
        let short = align_scan_results(&items, vec![(items[0].0.clone(), meta("a"))]);
        assert_eq!(short.len(), 3);
        assert!(short[1] == ItemFacts::default() && short[2] == ItemFacts::default());
    }

    /// 受け渡し口は取り出すと空になる（同じ結果を二重に適用しない）。
    #[test]
    fn scan_slot_is_emptied_by_take() {
        let slot = ScanSlot::default();
        assert!(take_scan_result(&slot).is_none());
        *slot.lock().unwrap() = Some(vec![(PathBuf::from("C:\\d\\a"), ItemFacts::default())]);
        assert!(take_scan_result(&slot).is_some());
        assert!(take_scan_result(&slot).is_none());
    }

    /// 状態が落ちる（ダイアログが閉じる）と取り消しが立つ。
    #[test]
    fn dropping_dialog_state_cancels_the_scan() {
        let flag = Arc::new(AtomicBool::new(false));
        let guard = CancelOnDrop(Arc::clone(&flag));
        assert!(!flag.load(Ordering::Relaxed));
        drop(guard);
        assert!(flag.load(Ordering::Relaxed));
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
            Err(RuleError::Pattern(message)) => {
                assert!(!message.is_empty(), "エラーメッセージが空")
            }
            Err(other) => panic!("正規表現エラーが {other:?} になった"),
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

    // ---- 名前付きプリセット（#1452）----

    /// 全ての選択肢が設定キーを往復する。
    ///
    /// バリアントを足したときにキーを書き忘れると、その選択肢だけがプリセットに保存できず
    /// 既定へ落ちる（保存はできたように見えて、呼び出すと別の設定が戻る）。`match` を持つ
    /// 書き出し側はビルドが落ちるが、**読み替え側は文字列比較なので落ちない**ため、
    /// 全バリアントを並べて往復を見る。
    #[test]
    fn preset_config_keys_round_trip() {
        for op in ALL_OPERATIONS {
            assert_eq!(op_from_config_key(op_config_key(op)), Some(op), "{op:?}");
        }
        for mode in ALL_SEARCH_MODES {
            assert_eq!(
                search_mode_from_config_key(search_mode_config_key(mode)),
                Some(mode),
                "{mode:?}"
            );
        }
        for mode in ALL_CASE_MODES {
            assert_eq!(
                case_mode_from_config_key(case_mode_config_key(mode)),
                Some(mode),
                "{mode:?}"
            );
        }
        for scope in ALL_SCOPES {
            assert_eq!(
                scope_from_config_key(scope_config_key(scope)),
                Some(scope),
                "{scope:?}"
            );
        }
        for target in ALL_PAD_TARGETS {
            // n は別フィールドなので、キーの往復には代表値（1）を添える。
            assert_eq!(
                pad_target_from_config_key(pad_target_config_key(target), 1),
                Some(target),
                "{target:?}"
            );
        }
    }

    /// 選択肢のキーが互いにぶつかっていない（同じ綴りが 2 つの選択肢を指さない）。
    #[test]
    fn preset_config_keys_are_distinct_within_each_group() {
        let groups: [Vec<&'static str>; 5] = [
            ALL_OPERATIONS.into_iter().map(op_config_key).collect(),
            ALL_SEARCH_MODES
                .into_iter()
                .map(search_mode_config_key)
                .collect(),
            ALL_CASE_MODES
                .into_iter()
                .map(case_mode_config_key)
                .collect(),
            ALL_SCOPES.into_iter().map(scope_config_key).collect(),
            ALL_PAD_TARGETS
                .into_iter()
                .map(pad_target_config_key)
                .collect(),
        ];
        for keys in groups {
            let unique: HashSet<&str> = keys.iter().copied().collect();
            assert_eq!(unique.len(), keys.len(), "キーが重複している: {keys:?}");
        }
    }

    /// 全操作ぶんの欄を埋めた入力一式が、保存 → 呼出でそのまま戻る。
    ///
    /// **操作ごとに関係する欄だけを比べない。** 利用者が操作を切り替えながら詰めた値はどれも
    /// そのプリセットの中身で、呼び出したときに全部戻るのが期待どおりである。
    #[test]
    fn preset_round_trips_all_inputs() {
        for op in ALL_OPERATIONS {
            let inputs = RuleInputs {
                op,
                search: "a(b".to_string(),
                replace: "${1}x".to_string(),
                mode: SearchMode::Regex,
                ignore_case: true,
                seq_prefix: "photo_".to_string(),
                seq_suffix: "_raw".to_string(),
                seq_start: 7,
                seq_step: 3,
                seq_width: 5,
                pad_auto: false,
                pad_width: 4,
                pad_target: NumberTarget::Nth(9),
                case_mode: CaseMode::Title,
            };
            for scope in ALL_SCOPES {
                let preset = inputs.to_preset("p", scope);
                assert_eq!(preset.name.as_deref(), Some("p"));
                let (restored, restored_scope) = RuleInputs::from_preset(&preset);
                assert_eq!(restored, inputs, "{op:?} / {scope:?}");
                assert_eq!(restored_scope, scope, "{op:?}");
            }
        }
    }

    /// 未知の綴りは**その項目だけ**既定へ落ちる。他の項目は保存した値のまま残る。
    ///
    /// 綴り 1 つで設定一式が丸ごと既定へ戻ると、手で書いた config を開いた利用者には
    /// 「保存したはずのプリセットが空になった」としか見えない（#1446 と同じ性質の事故を
    /// プリセット 1 件の中で起こさない）。
    #[test]
    fn preset_unknown_keys_fall_back_per_field() {
        let inputs = RuleInputs {
            op: Operation::Sequence,
            seq_prefix: "keep_me".to_string(),
            seq_start: 42,
            ..RuleInputs::default()
        };
        let mut preset = inputs.to_preset("p", ExtensionScope::FullName);
        preset.operation = Some("teleport".to_string());
        preset.search_mode = Some("fuzzy".to_string());
        preset.case_mode = Some("SHOUT".to_string());
        preset.pad_target = Some("middle".to_string());
        preset.extension_scope = Some("everything".to_string());

        let (restored, scope) = RuleInputs::from_preset(&preset);
        let d = RuleInputs::default();
        // 未知だった項目だけが既定へ。
        assert_eq!(restored.op, d.op);
        assert_eq!(restored.mode, d.mode);
        assert_eq!(restored.case_mode, d.case_mode);
        assert_eq!(restored.pad_target, d.pad_target);
        assert_eq!(scope, ExtensionScope::Stem);
        // 綴りが正しかった項目はそのまま。
        assert_eq!(restored.seq_prefix, "keep_me");
        assert_eq!(restored.seq_start, 42);
    }

    /// 項目がまるごと欠けている登録（＝手で最小限だけ書いた config）は、全項目が既定になる。
    #[test]
    fn preset_missing_fields_fall_back_to_defaults() {
        let preset = BatchRenamePresetConfig {
            name: Some("bare".to_string()),
            ..BatchRenamePresetConfig::default()
        };
        let (restored, scope) = RuleInputs::from_preset(&preset);
        assert_eq!(restored, RuleInputs::default());
        assert_eq!(scope, ExtensionScope::Stem);
    }

    /// 設定に書かれた数値は、コントロールが受け付ける上限で丸めてから復元する。
    ///
    /// 丸めないと、プレビューに出る値（コントロールから読み直した値）と保存した値が食い違い、
    /// 「呼び出した直後に保存し直すと中身が変わる」状態になる。
    #[test]
    fn preset_numbers_are_clamped_to_control_limits() {
        let preset = BatchRenamePresetConfig {
            name: Some("huge".to_string()),
            operation: Some(op_config_key(Operation::Sequence).to_string()),
            seq_start: Some(u64::MAX),
            seq_step: Some(u64::MAX),
            seq_width: Some(u64::MAX),
            pad_width: Some(u64::MAX),
            pad_target: Some(pad_target_config_key(NumberTarget::Nth(1)).to_string()),
            pad_nth: Some(u64::MAX),
            ..BatchRenamePresetConfig::default()
        };
        let (restored, _) = RuleInputs::from_preset(&preset);
        assert_eq!(restored.seq_start, MAX_SEQ_VALUE);
        assert_eq!(restored.seq_step, MAX_SEQ_VALUE);
        assert_eq!(restored.seq_width, MAX_DIGIT_WIDTH as usize);
        assert_eq!(restored.pad_width, MAX_DIGIT_WIDTH as usize);
        assert_eq!(restored.pad_target, NumberTarget::Nth(MAX_NTH as usize));
    }

    /// `pad_nth` に 0 が書かれていても「n 番目」は 1 始まりに寄せる（`Nth(0)` は対象なしの
    /// ルールになるため、呼び出したプリセットが何も変えない状態になってしまう）。
    #[test]
    fn preset_pad_nth_zero_is_lifted_to_one() {
        let preset = BatchRenamePresetConfig {
            name: Some("z".to_string()),
            pad_target: Some("nth".to_string()),
            pad_nth: Some(0),
            ..BatchRenamePresetConfig::default()
        };
        let (restored, _) = RuleInputs::from_preset(&preset);
        assert_eq!(restored.pad_target, NumberTarget::Nth(1));
    }

    // 名前付き登録一覧の作法そのもの（名前の正規化・空名の除外・同名の畳み込み・上書きの
    // 位置・「保存」「削除」を押せる条件）は `domain::named_presets` の単体テストが持つ
    // （#1487 で抽出）。ここではダイアログ固有の配線だけを見る。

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
