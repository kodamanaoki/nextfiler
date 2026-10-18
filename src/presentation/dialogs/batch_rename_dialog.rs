//! 一括リネームダイアログ（#935、親 #43）。
//!
//! 上段で名前テンプレート・置換・連番の既定値・桁揃え・大文字小文字を編集し、下段の ListView に
//! 「対象名 / 新しい名前 / 状態」をリアルタイムでプレビューする。ルールの構築とプランの
//! 算出は [`crate::application::batch_rename`] に委ね、本ダイアログは入力の収集と結果の
//! 描画だけを担う。
//!
//! 衝突（バッチ内重複・既存ファイル・無効名）の行は赤字で描画し、衝突が 1 件でもある間、
//! または変更対象が 0 件の間は実行ボタンを無効化する。OK 時は算出済みの [`RenamePlan`] を
//! そのまま返し、呼び出し側（`FileOperationController`）がジョブ投入と Undo 記録に使う。
//!
//! 各段は排他の「操作」ではなく**固定順で同時に**掛ける（#1386）: 名前テンプレート → 置換 →
//! 桁揃え → 大文字小文字。どの段も既定では何もしないので、1 つの段だけを使えば従来の排他の
//! 操作と同じ結果になる。全ての行を常に表示し、出し分けはしない（桁揃えの段が無効の間だけ、
//! 従属するコントロールを無効化する）。連番の行は `{counter}` トークンの既定値で、名前
//! テンプレートにも置換文字列にも効く。検索モード（固定文字列/ワイルドカード/正規表現、#936）と
//! 「大文字小文字を区別しない」は置換の段のパラメーター、拡張子を対象に含めるかは全段共通の
//! チェックボックスが担う。差し込みボタン（#2573）は**自分の行の欄**（名前行は名前欄、置換行は
//! 置換欄）へトークンを入れる。
//!
//! 不正な正規表現・トークンの書式はプレビュー段階でサマリ欄にメッセージを出し、実行を抑止する。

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
    CBN_SELENDOK, CBS_DROPDOWN, CreatePopupMenu, DestroyMenu, EN_CHANGE, ES_AUTOHSCROLL, ES_NUMBER,
    GetDlgItem, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsWindow, MF_STRING,
    PostMessageW, SendMessageW, SetWindowTextW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN,
    TrackPopupMenu, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_NOTIFY, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::application::batch_rename::{
    CaseMode, ComposeError, ComposeSpec, ComposedRule, ConflictKind, DEFAULT_NAME_TEMPLATE,
    EntryStatus, ExtensionScope, NumberTarget, PadSpec, PadWidth, RenamePlan, RenameRule,
    ReplaceSpec, SearchMode, build_plan,
};
use crate::application::rename_tokens::{
    CounterDefaults, ItemFacts, PathNames, RenameTemplate, Scanned, TemplateError, TokenLookup,
    folder_names,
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

// 名前付きプリセット（#1452）
const ID_PRESET_LABEL: i32 = 90;
const ID_PRESET_COMBO: i32 = 91;
const ID_PRESET_SAVE: i32 = 92;
const ID_PRESET_DELETE: i32 = 93;

// 名前テンプレート（合成の 1 段目, #1386）
const ID_NAME_LABEL: i32 = 100;
const ID_NAME_EDIT: i32 = 101;
/// 名前テンプレートへトークンを差し込むボタン（#2573 / #1386）。置換行の
/// [`ID_REPLACE_META_BUTTON`] とは別のコントロールで、それぞれ自分の行の欄へ入れる。
const ID_NAME_META_BUTTON: i32 = 102;

// 置換（合成の 2 段目。#935 の検索/置換 + #936 の検索モード・大文字小文字）
const ID_SEARCH_LABEL: i32 = 110;
const ID_SEARCH_EDIT: i32 = 111;
const ID_REPLACE_LABEL: i32 = 112;
const ID_REPLACE_EDIT: i32 = 113;
const ID_MODE_LABEL: i32 = 114;
const ID_MODE_FIXED: i32 = 115;
const ID_MODE_WILDCARD: i32 = 116;
const ID_MODE_REGEX: i32 = 117;
const ID_CASE_CHECK: i32 = 118;
/// 置換文字列へトークンを差し込むボタン（#2573）。
const ID_REPLACE_META_BUTTON: i32 = 119;

// 連番の既定値（`{counter}` の省略値, #937 / #1386）
const ID_COUNTER_LABEL: i32 = 120;
const ID_SEQ_START_LABEL: i32 = 124;
const ID_SEQ_START_EDIT: i32 = 125;
const ID_SEQ_STEP_LABEL: i32 = 126;
const ID_SEQ_STEP_EDIT: i32 = 127;
const ID_SEQ_WIDTH_LABEL: i32 = 128;
const ID_SEQ_WIDTH_EDIT: i32 = 129;

// 桁揃え（合成の 3 段目, #937 / #1386）
const ID_PAD_LABEL: i32 = 140;
const ID_PAD_AUTO_CHECK: i32 = 141;
const ID_PAD_WIDTH_EDIT: i32 = 142;
const ID_PAD_TARGET_LABEL: i32 = 143;
const ID_PAD_TARGET_ALL: i32 = 144;
const ID_PAD_TARGET_FIRST: i32 = 145;
const ID_PAD_TARGET_LAST: i32 = 146;
const ID_PAD_TARGET_NTH: i32 = 147;
const ID_PAD_NTH_EDIT: i32 = 148;
/// 桁揃えの段を掛けるか（#1386）。外れている間は他の桁揃えコントロールを無効にする。
const ID_PAD_ENABLE_CHECK: i32 = 149;

// 大文字小文字変換（合成の 4 段目, #938 / #1386）。`ID_CASE_CHECK`（置換の「大文字小文字を
// 区別しない」）とは別物なので、こちらは `CASE_MODE` を接頭辞にして取り違えを防ぐ。
const ID_CASE_MODE_LABEL: i32 = 150;
const ID_CASE_MODE_UPPER: i32 = 151;
const ID_CASE_MODE_LOWER: i32 = 152;
const ID_CASE_MODE_TITLE: i32 = 153;
/// 「変更しない」（#1386）。大文字小文字の段の既定。
const ID_CASE_MODE_NONE: i32 = 154;

// 全段で共通
const ID_EXT_CHECK: i32 = 160;
const ID_LISTVIEW: i32 = 161;
const ID_SUMMARY: i32 = 162;

/// 桁揃えの段が有効なときだけ使えるコントロール（#1386）。段の有効チェック
/// （[`ID_PAD_ENABLE_CHECK`]）自身は含めない——含めると、一度外したら入れ直せなくなる。
/// 各コントロールの有効/無効は [`pad_control_enabled`] が決める。
const PAD_STAGE_IDS: &[i32] = &[
    ID_PAD_AUTO_CHECK,
    ID_PAD_WIDTH_EDIT,
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
    ID_PAD_NTH_EDIT,
];

/// トークンの挿入ボタン（#2573 / #1386）。押すとトークン一覧のポップアップを出す。
/// 入れ先の欄は [`meta_button_target`]。
const META_BUTTON_IDS: &[i32] = &[ID_NAME_META_BUTTON, ID_REPLACE_META_BUTTON];

/// テキスト入力欄。`EN_CHANGE` を拾ってプレビューを更新する対象。
const EDIT_IDS: &[i32] = &[
    ID_NAME_EDIT,
    ID_SEARCH_EDIT,
    ID_REPLACE_EDIT,
    ID_SEQ_START_EDIT,
    ID_SEQ_STEP_EDIT,
    ID_SEQ_WIDTH_EDIT,
    ID_PAD_WIDTH_EDIT,
    ID_PAD_NTH_EDIT,
];

/// クリックでプレビューを更新するラジオ/チェックボックス。
const TOGGLE_IDS: &[i32] = &[
    ID_CASE_MODE_NONE,
    ID_CASE_MODE_UPPER,
    ID_CASE_MODE_LOWER,
    ID_CASE_MODE_TITLE,
    ID_MODE_FIXED,
    ID_MODE_WILDCARD,
    ID_MODE_REGEX,
    ID_CASE_CHECK,
    ID_EXT_CHECK,
    ID_PAD_ENABLE_CHECK,
    ID_PAD_AUTO_CHECK,
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
];

/// 名前付きプリセットの行（#1452）。`ALL_CONTROL_IDS` への載せ忘れを
/// `all_control_ids_cover_every_group` が見るためだけに置く（`LIST_CHROME_W` と同じ扱い）。
#[cfg(test)]
const PRESET_IDS: &[i32] = &[
    ID_PRESET_LABEL,
    ID_PRESET_COMBO,
    ID_PRESET_SAVE,
    ID_PRESET_DELETE,
];

/// 検索モードのラジオ群（#936）。プリセット呼出でどれか 1 つを選び直すときに、他を消すために
/// 使う（オートラジオが排他になるのは**利用者のクリック**に対してだけで、`BM_SETCHECK` を
/// 送っただけでは前の選択が残る）。
const MODE_RADIO_IDS: &[i32] = &[ID_MODE_FIXED, ID_MODE_WILDCARD, ID_MODE_REGEX];

/// 大文字小文字変換のラジオ群（#938 / #1386）。用途は [`MODE_RADIO_IDS`] と同じ。
const CASE_MODE_RADIO_IDS: &[i32] = &[
    ID_CASE_MODE_NONE,
    ID_CASE_MODE_UPPER,
    ID_CASE_MODE_LOWER,
    ID_CASE_MODE_TITLE,
];

/// 桁揃えの対象ラジオ群（#937）。用途は [`MODE_RADIO_IDS`] と同じ。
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
    ID_NAME_LABEL,
    ID_NAME_EDIT,
    ID_NAME_META_BUTTON,
    ID_SEARCH_LABEL,
    ID_SEARCH_EDIT,
    ID_REPLACE_LABEL,
    ID_REPLACE_EDIT,
    ID_REPLACE_META_BUTTON,
    ID_MODE_LABEL,
    ID_MODE_FIXED,
    ID_MODE_WILDCARD,
    ID_MODE_REGEX,
    ID_CASE_CHECK,
    ID_COUNTER_LABEL,
    ID_SEQ_START_LABEL,
    ID_SEQ_START_EDIT,
    ID_SEQ_STEP_LABEL,
    ID_SEQ_STEP_EDIT,
    ID_SEQ_WIDTH_LABEL,
    ID_SEQ_WIDTH_EDIT,
    ID_PAD_LABEL,
    ID_PAD_ENABLE_CHECK,
    ID_PAD_AUTO_CHECK,
    ID_PAD_WIDTH_EDIT,
    ID_PAD_TARGET_LABEL,
    ID_PAD_TARGET_ALL,
    ID_PAD_TARGET_FIRST,
    ID_PAD_TARGET_LAST,
    ID_PAD_TARGET_NTH,
    ID_PAD_NTH_EDIT,
    ID_CASE_MODE_LABEL,
    ID_CASE_MODE_NONE,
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
/// 名前付きプリセットの行（#1452）。合成の各段より上に置く——プリセットは「これから何をするか」を
/// 一手で決める行で、各段の欄はその結果として埋まるためである。
const PRESET_Y: i32 = 14;
/// 名前テンプレートの行（合成の 1 段目, #1386）。以降の行はすべて常時表示で、上から掛ける順に
/// 32px 間隔で並べる。
const NAME_Y: i32 = PRESET_Y + 32;
/// 検索の行（置換の段）。
const SEARCH_Y: i32 = NAME_Y + 32;
/// 置換文字列の行。
const REPLACE_Y: i32 = SEARCH_Y + 32;
/// 検索モードの行。
const MODE_Y: i32 = REPLACE_Y + 32;
/// 連番の既定値の行（`{counter}` の省略値）。
const COUNTER_Y: i32 = MODE_Y + 32;
/// 桁揃えの 1 行目（段の有効 / 自動 / 固定桁数）。
const PAD_Y: i32 = COUNTER_Y + 32;
/// 桁揃えの 2 行目（対象）。
const PAD_TARGET_Y: i32 = PAD_Y + 32;
/// 大文字小文字変換の行。
const CASE_Y: i32 = PAD_TARGET_Y + 32;
const CHECK_Y: i32 = CASE_Y + 28;
const LIST_Y: i32 = CHECK_Y + 30;

/// 行内スロットの `(x オフセット, 幅)`。いずれも `FIELD_X` からの相対。
///
/// 幅はラベル文字列の実描画幅で決まるため、**日本語だけで見て詰めてはいけない**。
/// #936 では 3 列目を 120 にしていたところ、英語の `Regular expression(&E)` が
/// `Regular express` で切れて記憶子ごと消えた。文言を短く保ちつつ、余りは全て列幅へ配る。
/// 収まりと重なりは `added_rows_fit_within_dialog_width` が検証する。
///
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
/// 大文字小文字変換のラジオ 4 個（#938 / #1386）。日本語の実描画幅（チェックのグリフ込み、
/// 約）は「変更しない」91・「すべて大文字」「すべて小文字」105・「タイトルケース」119px で、
/// 空いた幅を列へ配っている。
const CASE_MODE_RADIOS: [(i32, i32); 4] = [(0, 104), (108, 120), (232, 120), (356, 128)];
/// 共通チェックボックス（拡張子スコープ / 大文字小文字）2 個。
///
/// 実測（Segoe UI Variable Text / Yu Gothic UI 14px、チェックのグリフ 21px 込み）:
/// 1 列目は `Include file extension`、2 列目は「大文字小文字を区別しない」の 185px が
/// 最長（英語の `Ignore case` は 92px）。もとは 190/248 で 1 列目の余裕が 10px しか無かったため、
/// 余っていた 2 列目から融通して両方に 30px 以上の余裕を持たせている。
const CHECK_COLUMNS: [(i32, i32); 2] = [(0, 224), (230, 214)];
/// 差し込みボタン（#2573）の右端のスロット。名前行と置換行が共有する。幅は #2573 当時の英語
/// `Metadata(&M)...`（約 100px）が収まる値で、日時・フォルダー名を足した #1370 でラベルを短い
/// `Macros(&M)...` /「差し込み(&M)...」にした。
const META_BUTTON_SLOT: (i32, i32) = (368, 116);
/// 名前行・置換行: 入力欄 / 差し込みボタン。欄はボタンの手前まで（4px 空ける）。
const META_ROW_SLOTS: [(i32, i32); 2] = [(0, META_BUTTON_SLOT.0 - 4), META_BUTTON_SLOT];
/// 連番の行: 開始ラベル / 開始欄 / 増分ラベル / 増分欄 / 桁数ラベル / 桁数欄。行頭のラベル列には
/// 「連番:」を置くので、各項目のラベルは行内に持つ。
const COUNTER_SLOTS: [(i32, i32); 6] = [
    (0, 60),
    (64, 64),
    (136, 60),
    (200, 64),
    (272, 60),
    (336, 64),
];
/// 桁揃え 1 行目: 段の有効チェック / 自動チェック / 固定桁数欄。
const PAD_ROW1_SLOTS: [(i32, i32); 3] = [(0, 160), (168, 230), (406, 68)];
/// 桁揃え 2 行目: 対象ラジオ 4 個 / 「n 番目」の値の欄。
const PAD_ROW2_SLOTS: [(i32, i32); 5] = [(0, 84), (88, 76), (168, 76), (248, 88), (344, 68)];

const LIST_H: i32 = 200;
const LIST_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_H: i32 = 30;
const BUTTON_Y: i32 = SUMMARY_Y + 20 + 12;
/// 高さ。#1386 で全段を常時表示にした（排他の操作ごとの出し分けを廃止した）ため、502 → 約 610
/// 論理 px（キャプション込みで約 641）になった。作業領域が約 576 論理 px しか無い環境
/// （1366x768 の 125% 等）では下端が切れうるが、出し分けの廃止の代償として受け入れている。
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
/// `GetTextExtentPoint32W`）。英語の `Replace with:` が 79px で最長、日本語は `検索:` 等の 42px 前後。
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

/// ルールを構築できなかった理由（入力途中の不正。サマリ欄に出して実行を抑止する）。
///
/// 検索パターン（正規表現の構文エラー）と、名前テンプレート・置換文字列の `{taken:<書式>}` の
/// 書式エラー（#2573）、`{name:<範囲>}` / `{counter:<指定>}` の指定エラー（#1386）は、見せる
/// 文言が違うので種類で持つ。文言は表示時に i18n で引く。
#[derive(Clone, Debug, PartialEq, Eq)]
enum RuleError {
    /// 検索パターンが不正（`regex` の説明の 1 行）。
    Pattern(String),
    /// `{taken:<書式>}` の書式が不正（不正な書式そのもの）。
    InvalidDateFormat(String),
    /// `{name:<範囲>}` / `{counter:<指定>}` の指定が不正（`{` `}` を含むトークンそのもの）。
    InvalidToken(String),
}

impl From<TemplateError> for RuleError {
    fn from(err: TemplateError) -> Self {
        match err {
            TemplateError::InvalidDateFormat(format) => RuleError::InvalidDateFormat(format),
            TemplateError::InvalidToken(token) => RuleError::InvalidToken(token),
        }
    }
}

impl From<ComposeError> for RuleError {
    fn from(err: ComposeError) -> Self {
        match err {
            ComposeError::Template(e) => RuleError::from(e),
            ComposeError::Pattern(message) => RuleError::Pattern(message),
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
            RuleError::InvalidToken(token) => {
                crate::fl!("batch-rename-invalid-token", token = token.as_str())
            }
        }
    }
}

/// ルール構築に必要な入力値だけを集めたもの。
///
/// HWND やフォントを持たないため単体でテストでき、コントロールの読み取り
/// （[`read_inputs`](DialogState::read_inputs)）とルールの組み立てを分離できる。
/// 各フィールドは合成の 1 段（または段をまたぐ既定値）に対応する（#1386）。
#[derive(Debug, PartialEq, Eq)]
struct RuleInputs {
    /// 名前テンプレート（1 段目）。既定は [`DEFAULT_NAME_TEMPLATE`]（何も変えない）。
    template: String,
    /// 置換の検索文字列（2 段目）。空なら置換しない。
    search: String,
    replace: String,
    /// 検索文字列の解釈方法（#936）。
    mode: SearchMode,
    /// 大文字小文字を区別しない（#936）。
    ignore_case: bool,
    /// `{counter}` の省略値（連番の行）。名前テンプレートにも置換文字列にも効く。
    seq_start: u64,
    seq_step: u64,
    seq_width: usize,
    /// 桁揃えの段（3 段目）を掛けるか。偽の間は以下の `pad_*` は効かない。
    pad_enabled: bool,
    /// 桁揃えの幅を「バッチ内の最大桁」に自動追従させるか。
    pad_auto: bool,
    /// `pad_auto` が false のときに使う固定桁数。
    pad_width: usize,
    pad_target: NumberTarget,
    /// 大文字小文字変換（4 段目, #938）。`None` は変えない。
    case_mode: Option<CaseMode>,
}

impl Default for RuleInputs {
    fn default() -> Self {
        Self {
            template: DEFAULT_NAME_TEMPLATE.to_string(),
            search: String::new(),
            replace: String::new(),
            mode: SearchMode::Fixed,
            ignore_case: false,
            seq_start: DEFAULT_SEQ_START,
            seq_step: DEFAULT_SEQ_STEP,
            seq_width: DEFAULT_SEQ_WIDTH as usize,
            pad_enabled: false,
            pad_auto: true,
            pad_width: DEFAULT_PAD_WIDTH as usize,
            pad_target: NumberTarget::All,
            case_mode: None,
        }
    }
}

impl RuleInputs {
    /// 現在の入力から適用するルールを組み立てる。パターンやトークンが不正なら表示用の理由を返す。
    ///
    /// 桁揃えの「自動」はバッチ全体を見ないと幅が決まらないため、[`ComposedRule::build`] が
    /// 名前テンプレートと置換を全項目に掛けた結果から確定する。そのとき中間名を引き当てるので、
    /// `lookup` と `scope` は [`build_plan`] へ渡すものと同じにすること。
    fn build_rule<'m>(
        &self,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
        lookup: &dyn Fn(usize) -> TokenLookup<'m>,
    ) -> Result<ComposedRule, RuleError> {
        let spec = ComposeSpec {
            template: self.template.clone(),
            replace: ReplaceSpec {
                mode: self.mode,
                search: self.search.clone(),
                replace: self.replace.clone(),
                case_insensitive: self.ignore_case,
                ..ReplaceSpec::default()
            },
            counter: CounterDefaults {
                start: self.seq_start,
                step: self.seq_step,
                width: self.seq_width,
            },
            pad: self.pad_enabled.then_some(PadSpec {
                target: self.pad_target,
                width: if self.pad_auto {
                    PadWidth::Auto
                } else {
                    PadWidth::Fixed(self.pad_width)
                },
            }),
            case: self.case_mode,
        };
        ComposedRule::build(&spec, items, scope, lookup).map_err(RuleError::from)
    }
}

// ---- 名前付きプリセット（#1452）----
//
// 設定へ書く選択肢は enum ではなく文字列で、読み替えと既定へのフォールバックはここが持つ
// （[`BatchRenamePresetConfig`] の説明を参照）。**綴りは domain 側のドキュメントと対**なので、
// 変えるときは両方を直すこと。網羅は `preset_config_keys_round_trip` が見る。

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

/// 大文字小文字変換の選択 ⇄ 設定キー（#938 / #1386）。`None`（変更しない）は `"none"`。
fn case_mode_config_key(mode: Option<CaseMode>) -> &'static str {
    match mode {
        None => "none",
        Some(CaseMode::Upper) => "upper",
        Some(CaseMode::Lower) => "lower",
        Some(CaseMode::Title) => "title",
    }
}

/// 設定キー ⇄ 大文字小文字変換の選択。未知の綴りは外側が `None`（呼び出し側が既定へ落とす）。
/// 内側の `None` は「変更しない」（`"none"`）。
fn case_mode_from_config_key(key: &str) -> Option<Option<CaseMode>> {
    ALL_CASE_CHOICES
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
/// 大文字小文字変換の選択肢（#1386）。`None` は「変更しない」。
const ALL_CASE_CHOICES: [Option<CaseMode>; 4] = [
    None,
    Some(CaseMode::Upper),
    Some(CaseMode::Lower),
    Some(CaseMode::Title),
];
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
    /// **段ごとに関係するフィールドだけを書き出すのではなく全部書く。** 利用者が各段を
    /// 切り替えながら詰めた値はどれもそのプリセットの中身で、呼び出したときに全部戻るのが
    /// 期待どおりだからである（詳細は [`BatchRenamePresetConfig`]）。`name_template` を書くことが
    /// 新形式（#1386）の印で、旧形式の `operation` / `seq_prefix` / `seq_suffix` は書かない。
    fn to_preset(&self, name: &str, scope: ExtensionScope) -> BatchRenamePresetConfig {
        // **`self` を分解して受ける。** `self.foo` で引く形だと、[`RuleInputs`] に欄を足しても
        // ここは黙って通り、その欄だけプリセットに乗らない（保存はできたように見えるのに
        // 呼び出すと戻らない）。分解しておけばビルドが落ちて気づく。
        let RuleInputs {
            template,
            search,
            replace,
            mode,
            ignore_case,
            seq_start,
            seq_step,
            seq_width,
            pad_enabled,
            pad_auto,
            pad_width,
            pad_target,
            case_mode,
        } = self;
        BatchRenamePresetConfig {
            name: Some(name.to_string()),
            name_template: Some(template.clone()),
            operation: None,
            extension_scope: Some(scope_config_key(scope).to_string()),
            search: Some(search.clone()),
            replace: Some(replace.clone()),
            search_mode: Some(search_mode_config_key(*mode).to_string()),
            ignore_case: Some(*ignore_case),
            seq_prefix: None,
            seq_suffix: None,
            seq_start: Some(*seq_start),
            seq_step: Some(*seq_step),
            seq_width: Some(*seq_width as u64),
            pad_enabled: Some(*pad_enabled),
            pad_auto: Some(*pad_auto),
            pad_width: Some(*pad_width as u64),
            pad_target: Some(pad_target_config_key(*pad_target).to_string()),
            pad_nth: Some(pad_nth_value(*pad_target)),
            case_mode: Some(case_mode_config_key(*case_mode).to_string()),
        }
    }

    /// 設定から入力一式を復元する。欠けた項目・未知の綴りは**その項目だけ**既定へ落とす。
    ///
    /// `name_template` が有れば新形式（#1386）としてそのまま読む。無ければ旧形式（排他の操作
    /// だった頃）として [`apply_legacy_operation`](Self::apply_legacy_operation) で読み替える。
    ///
    /// 数値はコントロールの上限（[`MAX_SEQ_VALUE`] 等）で丸める。設定は手で書けるので、
    /// 復元した値がコントロールから読み直せる範囲を外れていると、プレビューと保存した値が
    /// 食い違う。
    fn from_preset(preset: &BatchRenamePresetConfig) -> (Self, ExtensionScope) {
        let d = RuleInputs::default();
        let key = |v: &Option<String>| v.clone().unwrap_or_default();
        let bounded = |v: Option<u64>, default: u64, max: u64| v.unwrap_or(default).min(max);
        let mut inputs = RuleInputs {
            template: preset.name_template.clone().unwrap_or(d.template),
            search: preset.search.clone().unwrap_or(d.search),
            replace: preset.replace.clone().unwrap_or(d.replace),
            mode: search_mode_from_config_key(&key(&preset.search_mode)).unwrap_or(d.mode),
            ignore_case: preset.ignore_case.unwrap_or(d.ignore_case),
            seq_start: bounded(preset.seq_start, d.seq_start, MAX_SEQ_VALUE),
            seq_step: bounded(preset.seq_step, d.seq_step, MAX_SEQ_VALUE),
            seq_width: bounded(preset.seq_width, d.seq_width as u64, MAX_DIGIT_WIDTH) as usize,
            pad_enabled: preset.pad_enabled.unwrap_or(d.pad_enabled),
            pad_auto: preset.pad_auto.unwrap_or(d.pad_auto),
            pad_width: bounded(preset.pad_width, d.pad_width as u64, MAX_DIGIT_WIDTH) as usize,
            pad_target: pad_target_from_config_key(
                &key(&preset.pad_target),
                preset.pad_nth.unwrap_or(DEFAULT_NTH),
            )
            .unwrap_or(d.pad_target),
            case_mode: case_mode_from_config_key(&key(&preset.case_mode)).unwrap_or(d.case_mode),
        };
        if preset.name_template.is_none() {
            inputs.apply_legacy_operation(preset);
        }
        let scope =
            scope_from_config_key(&key(&preset.extension_scope)).unwrap_or(ExtensionScope::Stem);
        (inputs, scope)
    }

    /// 旧形式（#1386 以前の排他の操作）のプリセットを、合成モデルの入力へ読み替える。
    ///
    /// 旧形式は `operation` で選んだ 1 つの操作だけが効いていたので、**その操作の段だけ**を
    /// 有効にする。他の操作のために保存されていた値（置換の検索文字列・大文字小文字の種類など）を
    /// そのまま段に載せると、元は効いていなかった段が同時に効いて名前が変わってしまう。
    /// 連番・検索モード・桁揃えの幅や対象などの値そのものは、呼び出し側が読んだ保存値のまま残す。
    fn apply_legacy_operation(&mut self, preset: &BatchRenamePresetConfig) {
        self.template = DEFAULT_NAME_TEMPLATE.to_string();
        self.pad_enabled = false;
        self.case_mode = None;
        match preset.operation.as_deref().unwrap_or_default() {
            "sequence" => {
                // 連番は元の名前を捨てて `前置き + 番号 + 後置き` を合成していた。
                self.template = format!(
                    "{}{{counter}}{}",
                    preset.seq_prefix.as_deref().unwrap_or_default(),
                    preset.seq_suffix.as_deref().unwrap_or_default()
                );
                self.search.clear();
            }
            "pad" => {
                self.search.clear();
                self.pad_enabled = true;
            }
            "case" => {
                self.search.clear();
                // 旧形式の既定は「すべて大文字」。
                self.case_mode =
                    case_mode_from_config_key(preset.case_mode.as_deref().unwrap_or_default())
                        .unwrap_or(Some(CaseMode::Upper));
            }
            // "replace"・未設定・未知は置換。
            _ => {}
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

/// 桁揃えの従属コントロール（[`PAD_STAGE_IDS`]）が今使えるか（#1386）。
///
/// 段が無効の間は全部使えない。有効でも、自動の間は固定桁数欄を、対象が「n 番目」でない間は
/// n の欄を使わない（#937 以来の規則）。
fn pad_control_enabled(inputs: &RuleInputs, ctrl_id: i32) -> bool {
    match ctrl_id {
        ID_PAD_WIDTH_EDIT => inputs.pad_enabled && !inputs.pad_auto,
        ID_PAD_NTH_EDIT => inputs.pad_enabled && matches!(inputs.pad_target, NumberTarget::Nth(_)),
        _ => inputs.pad_enabled,
    }
}

/// 「拡張子も対象にする」チェックの文言（#937 / #1386）。
///
/// 名前テンプレートが元の名前も拡張子も使わない（`{counter}` だけ等）と、元の名前を捨てて
/// 作り直すので**拡張子が消える**。生成名としては妥当で衝突検出にも掛からないまま拡張子を
/// 一括で失う導線になるため、その場合だけ「置き換える」文言にして意図を明示する。空・既定
/// （`{name}`）・解析できないテンプレートは元の名前を保つ（または不明）ので通常の文言。
fn ext_check_label(inputs: &RuleInputs) -> String {
    let drops_name = !inputs.template.is_empty()
        && inputs.template != DEFAULT_NAME_TEMPLATE
        && RenameTemplate::parse(&inputs.template).is_ok_and(|t| !t.refers_to_original());
    if drops_name {
        crate::fl!("batch-rename-replace-extension")
    } else {
        crate::fl!("batch-rename-include-extension")
    }
}

/// 差し込みボタンがトークンを入れる欄。**ボタンは自分の行の欄へ入れる**（名前行は名前欄、
/// 置換行は置換欄）。
fn meta_button_target(button_id: i32) -> Option<i32> {
    match button_id {
        ID_NAME_META_BUTTON => Some(ID_NAME_EDIT),
        ID_REPLACE_META_BUTTON => Some(ID_REPLACE_EDIT),
        _ => None,
    }
}

/// `{parent}` / `{grandparent}` と読み取り結果から、項目 `index` のトークン引き当て口を作る。
/// [`build_plan`] と [`ComposedRule::build`]（自動桁揃えが中間名を引く）で同じものを使う。
fn lookup_at<'a>(
    names: &'a [(Option<String>, Option<String>)],
    scan: &'a ScanState,
    needs_times: bool,
    index: usize,
) -> TokenLookup<'a> {
    TokenLookup {
        names: names
            .get(index)
            .map(|(parent, grandparent)| PathNames {
                parent: parent.as_deref(),
                grandparent: grandparent.as_deref(),
            })
            .unwrap_or_default(),
        scanned: scan_lookup(scan, index, needs_times),
        item: None,
    }
}

/// 大文字小文字変換の選択に対応するラジオボタンのコントロール ID（#938 / #1386）。
fn case_mode_ctrl_id(mode: Option<CaseMode>) -> i32 {
    match mode {
        None => ID_CASE_MODE_NONE,
        Some(CaseMode::Upper) => ID_CASE_MODE_UPPER,
        Some(CaseMode::Lower) => ID_CASE_MODE_LOWER,
        Some(CaseMode::Title) => ID_CASE_MODE_TITLE,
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

/// 選択中の変換の種類をラジオの実状態から読む。どれも立っていなければ「変更しない」（#1386）。
fn read_case_mode(window: HWND) -> Option<CaseMode> {
    [CaseMode::Upper, CaseMode::Lower, CaseMode::Title]
        .into_iter()
        .find(|&m| is_checked(window, case_mode_ctrl_id(Some(m))))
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
fn token_menu() -> [(String, &'static str); 19] {
    [
        // 項目そのもの（#1386）。
        (crate::fl!("batch-rename-token-name"), "{name}"),
        (crate::fl!("batch-rename-token-name-part"), "{name:1..8}"),
        (crate::fl!("batch-rename-token-ext"), "{ext}"),
        (crate::fl!("batch-rename-token-counter"), "{counter}"),
        (crate::fl!("batch-rename-token-counter-hex"), "{counter:x}"),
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
    /// 拡張子チェックに直近に出した文言（[`ext_check_label`]）。変わったときだけ差し替えるための
    /// メモ（入力 1 文字ごとに `SetWindowText` を撒かない）。
    shown_ext_label: String,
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
    /// 各段の入力一式。コントロールから毎回読み直す。
    inputs: RuleInputs,
    scope: ExtensionScope,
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

        let meta_button =
            |text: &str, slot: (i32, i32), y: i32, ctrl_id: i32| -> anyhow::Result<()> {
                ControlBuilder::new(window, dpi)
                    .class(w!("BUTTON"))
                    .text(text)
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

        // ---- 名前テンプレート（合成の 1 段目, #1386） ----
        label(
            &crate::fl!("batch-rename-name-label"),
            MARGIN_H,
            NAME_Y,
            LABEL_W,
            ID_NAME_LABEL,
        )?;
        edit(
            &self.inputs.template,
            META_ROW_SLOTS[0],
            NAME_Y,
            ID_NAME_EDIT,
            edit_style,
        )?;
        // 名前行は置換行の (&M) と別のアクセスキー (&N) にする。
        meta_button(
            &crate::fl!("batch-rename-insert-metadata-name"),
            META_ROW_SLOTS[1],
            NAME_Y,
            ID_NAME_META_BUTTON,
        )?;

        // ---- 置換（2 段目） ----
        label(
            &crate::fl!("batch-rename-search-label"),
            MARGIN_H,
            SEARCH_Y,
            LABEL_W,
            ID_SEARCH_LABEL,
        )?;
        edit(
            &self.inputs.search,
            (0, FIELD_W),
            SEARCH_Y,
            ID_SEARCH_EDIT,
            edit_style,
        )?;
        label(
            &crate::fl!("batch-rename-replace-label"),
            MARGIN_H,
            REPLACE_Y,
            LABEL_W,
            ID_REPLACE_LABEL,
        )?;
        edit(
            &self.inputs.replace,
            META_ROW_SLOTS[0],
            REPLACE_Y,
            ID_REPLACE_EDIT,
            edit_style,
        )?;
        meta_button(
            &crate::fl!("batch-rename-insert-metadata"),
            META_ROW_SLOTS[1],
            REPLACE_Y,
            ID_REPLACE_META_BUTTON,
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

        // ---- 連番の既定値（`{counter}` の省略値） ----
        label(
            &crate::fl!("batch-rename-counter-label"),
            MARGIN_H,
            COUNTER_Y,
            LABEL_W,
            ID_COUNTER_LABEL,
        )?;
        label(
            &crate::fl!("batch-rename-seq-start"),
            FIELD_X + COUNTER_SLOTS[0].0,
            COUNTER_Y,
            COUNTER_SLOTS[0].1,
            ID_SEQ_START_LABEL,
        )?;
        edit(
            &self.inputs.seq_start.to_string(),
            COUNTER_SLOTS[1],
            COUNTER_Y,
            ID_SEQ_START_EDIT,
            number_style,
        )?;
        label(
            &crate::fl!("batch-rename-seq-step"),
            FIELD_X + COUNTER_SLOTS[2].0,
            COUNTER_Y,
            COUNTER_SLOTS[2].1,
            ID_SEQ_STEP_LABEL,
        )?;
        edit(
            &self.inputs.seq_step.to_string(),
            COUNTER_SLOTS[3],
            COUNTER_Y,
            ID_SEQ_STEP_EDIT,
            number_style,
        )?;
        label(
            &crate::fl!("batch-rename-seq-width"),
            FIELD_X + COUNTER_SLOTS[4].0,
            COUNTER_Y,
            COUNTER_SLOTS[4].1,
            ID_SEQ_WIDTH_LABEL,
        )?;
        edit(
            &self.inputs.seq_width.to_string(),
            COUNTER_SLOTS[5],
            COUNTER_Y,
            ID_SEQ_WIDTH_EDIT,
            number_style,
        )?;

        // ---- 桁揃え（3 段目） ----
        label(
            &crate::fl!("batch-rename-pad-label"),
            MARGIN_H,
            PAD_Y,
            LABEL_W,
            ID_PAD_LABEL,
        )?;
        check(
            &crate::fl!("batch-rename-pad-enable"),
            PAD_ROW1_SLOTS[0],
            PAD_Y,
            ID_PAD_ENABLE_CHECK,
        )?;
        check(
            &crate::fl!("batch-rename-pad-auto"),
            PAD_ROW1_SLOTS[1],
            PAD_Y,
            ID_PAD_AUTO_CHECK,
        )?;
        edit(
            &self.inputs.pad_width.to_string(),
            PAD_ROW1_SLOTS[2],
            PAD_Y,
            ID_PAD_WIDTH_EDIT,
            number_style,
        )?;

        label(
            &crate::fl!("batch-rename-pad-target"),
            MARGIN_H,
            PAD_TARGET_Y,
            LABEL_W,
            ID_PAD_TARGET_LABEL,
        )?;
        radios(
            PAD_TARGET_Y,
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
            PAD_TARGET_Y,
            ID_PAD_NTH_EDIT,
            number_style,
        )?;

        // ---- 大文字小文字変換（4 段目, #938 / #1386） ----
        label(
            &crate::fl!("batch-rename-case-label"),
            MARGIN_H,
            CASE_Y,
            LABEL_W,
            ID_CASE_MODE_LABEL,
        )?;
        radios(
            CASE_Y,
            &CASE_MODE_RADIOS,
            &[
                (ID_CASE_MODE_NONE, crate::fl!("batch-rename-case-none")),
                (ID_CASE_MODE_UPPER, crate::fl!("batch-rename-case-upper")),
                (ID_CASE_MODE_LOWER, crate::fl!("batch-rename-case-lower")),
                (ID_CASE_MODE_TITLE, crate::fl!("batch-rename-case-title")),
            ],
        )?;

        // ---- 共通のチェックボックス ----
        check(
            &crate::fl!("batch-rename-include-extension"),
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
        set_checked(window, mode_ctrl_id(self.inputs.mode), true);
        set_checked(window, ID_PAD_ENABLE_CHECK, self.inputs.pad_enabled);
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
        self.inputs.template = edit_text(window, ID_NAME_EDIT);
        self.inputs.search = edit_text(window, ID_SEARCH_EDIT);
        self.inputs.replace = edit_text(window, ID_REPLACE_EDIT);
        self.inputs.mode = read_mode(window);
        self.inputs.ignore_case = is_checked(window, ID_CASE_CHECK);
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
        self.inputs.pad_enabled = is_checked(window, ID_PAD_ENABLE_CHECK);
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
            template,
            search,
            replace,
            mode,
            ignore_case,
            seq_start,
            seq_step,
            seq_width,
            pad_enabled,
            pad_auto,
            pad_width,
            pad_target,
            case_mode,
        } = &self.inputs;
        set_control_text(window, ID_NAME_EDIT, template);
        set_control_text(window, ID_SEARCH_EDIT, search);
        set_control_text(window, ID_REPLACE_EDIT, replace);
        select_radio(window, MODE_RADIO_IDS, mode_ctrl_id(*mode));
        set_checked(window, ID_CASE_CHECK, *ignore_case);
        set_control_text(window, ID_SEQ_START_EDIT, &seq_start.to_string());
        set_control_text(window, ID_SEQ_STEP_EDIT, &seq_step.to_string());
        set_control_text(window, ID_SEQ_WIDTH_EDIT, &seq_width.to_string());
        set_checked(window, ID_PAD_ENABLE_CHECK, *pad_enabled);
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

    /// 拡張子チェックの文言を入力に合わせる。直近に出した文言から変わったときだけ差し替える。
    fn apply_ext_label(&mut self, window: HWND) {
        let label = ext_check_label(&self.inputs);
        if label != self.shown_ext_label {
            set_control_text(window, ID_EXT_CHECK, &label);
            self.shown_ext_label = label;
        }
    }

    /// 桁揃えの段が無効の間、従属するコントロールを無効化する（#1386）。有効でも、自動の間は
    /// 固定桁数を、対象が「n 番目」でない間は n の欄を使わない（判定は [`pad_control_enabled`]）。
    ///
    /// 入力 1 文字ごとに走る経路だが、`EnableWindow` は状態が変わらなければ何もしない。
    fn apply_pad_enabled(&self, window: HWND) {
        for &ctrl_id in PAD_STAGE_IDS {
            enable_control(window, ctrl_id, pad_control_enabled(&self.inputs, ctrl_id));
        }
    }

    /// 現在の入力からプランを算出し直す。
    ///
    /// 既存ファイル衝突の判定は、可能なら事前列挙した [`existing`](Self::existing) の集合引きで
    /// 済ませ、I/O を伴わないようにする（入力のたびに走るため）。集合を作れなかったときのみ
    /// `fs.exists` へ落とす。
    ///
    /// パターンやトークンが不正（正規表現モードで構文エラー、`{counter:+}` など）なら、プランを
    /// 空にして [`pattern_error`](Self::pattern_error) を立てる。入力途中は不正な状態を通るのが
    /// 普通なのでダイアログは出さず、サマリ欄の表示と実行ボタンの無効化だけで知らせる（#936）。
    ///
    /// メタデータトークンの値は [`scan`](Self::scan) から引く。読み終えるまでは `Pending` で、
    /// プランは実行不可になる（#2573）。引き当て口（[`lookup_at`]）は、ルールの構築（自動桁揃えが
    /// 中間名を見る）と [`build_plan`] で同じものを使う。日時を読み終えていない結果を
    /// `Pending` とみなすかだけはルール次第（[`RenameRule::needs_fs_times`]）で、ルールは引き当て口が
    /// 無いと組めないので、前回の値で組んでみて食い違えば確定した値で組み直す。
    fn recompute(&mut self) {
        let names = &self.folder_names;
        let scan = &self.scan;
        let build = |needs_times: bool| {
            self.inputs.build_rule(&self.items, self.scope, &|i| {
                lookup_at(names, scan, needs_times, i)
            })
        };
        let mut needs_times = self.rule_needs_times;
        let mut built = build(needs_times);
        if let Ok(rule) = &built
            && rule.needs_fs_times() != needs_times
        {
            needs_times = rule.needs_fs_times();
            built = build(needs_times);
        }
        let rule = match built {
            Ok(rule) => rule,
            Err(error) => {
                self.pattern_error = Some(error);
                self.rule_needs_scan = false;
                self.rule_needs_times = false;
                self.plan = RenamePlan::default();
                return;
            }
        };
        self.pattern_error = None;
        self.rule_needs_scan = rule.needs_scan();
        self.rule_needs_times = needs_times;
        let case = self.case;
        let fs = self.fs.as_ref();
        self.plan = build_plan(
            &self.items,
            &rule,
            self.scope,
            case,
            |p| self.existing.exists(fs, case, p),
            &|i| lookup_at(names, scan, needs_times, i),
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

    /// 挿入ボタンを押したときの処理。トークン一覧から選ばせ、そのボタンの行の欄へ差し込む
    /// （入れ先は [`meta_button_target`]）。
    ///
    /// 差し込みで `EN_CHANGE` が同期で届くが、ここは状態を借りているフレームの中なので無視される。
    /// プレビューは自分で取り直す。
    fn on_insert_metadata(&mut self, window: HWND, button_id: i32) {
        let Some(target) = meta_button_target(button_id) else {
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

    /// コントロールを読み直し、有効/無効の反映とプレビュー再描画までを一括で行う。
    fn refresh_preview(&mut self, window: HWND) {
        self.read_inputs(window);
        self.apply_pad_enabled(window);
        self.apply_ext_label(window);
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
                }
            }
            // トークンの挿入ボタン（#2573 / #1386）。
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
            shown_ext_label: String::new(),
            fs,
            case,
            existing,
            inputs: RuleInputs::default(),
            scope: ExtensionScope::Stem,
            pattern_error: None,
            rule_needs_scan: false,
            rule_needs_times: false,
            scan: ScanState::NotStarted,
            scan_slot: ScanSlot::default(),
            scan_cancel: CancelOnDrop(Arc::new(AtomicBool::new(false))),
            metadata_resolver,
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

    /// 検索モード・桁揃え対象・大文字小文字とラジオのコントロール ID が 1 対 1 に対応する。
    /// 対応が崩れると切り替えてもプレビューが変わらない（無言の不一致）。
    #[test]
    fn radio_ctrl_ids_are_distinct_per_variant() {
        let mode_ids: Vec<i32> = ALL_SEARCH_MODES.into_iter().map(mode_ctrl_id).collect();
        let target_ids: Vec<i32> = ALL_PAD_TARGETS
            .into_iter()
            .map(pad_target_ctrl_id)
            .collect();
        let case_ids: Vec<i32> = ALL_CASE_CHOICES
            .into_iter()
            .map(case_mode_ctrl_id)
            .collect();
        for ids in [&mode_ids, &target_ids, &case_ids] {
            let unique: HashSet<i32> = ids.iter().copied().collect();
            assert_eq!(unique.len(), ids.len(), "{ids:?} に重複がある");
        }
        // 3 つのラジオ群が互いに混ざらないこと。
        for (a, b) in [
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
            &PRESET_SLOTS,
            &MODE_RADIOS,
            &CASE_MODE_RADIOS,
            &CHECK_COLUMNS,
            &META_ROW_SLOTS,
            &COUNTER_SLOTS,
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

    /// 桁揃えの従属コントロールの有効/無効（#1386）。段が無効の間は全部無効、有効なら
    /// 自動の間だけ固定桁数欄が、対象が「n 番目」の間だけ n の欄が使える。
    ///
    /// 落ちる条件: 段の無効が従属コントロールへ及ばない／自動・n 番目の規則が崩れる／
    /// 段の有効チェック自身が従属側に入っていて、一度外すと入れ直せなくなる。
    #[test]
    fn pad_controls_follow_enable_auto_and_target() {
        let inputs = |pad_enabled, pad_auto, pad_target| RuleInputs {
            pad_enabled,
            pad_auto,
            pad_target,
            ..RuleInputs::default()
        };
        assert!(!PAD_STAGE_IDS.contains(&ID_PAD_ENABLE_CHECK));
        for pad_auto in [true, false] {
            for target in ALL_PAD_TARGETS {
                let off = inputs(false, pad_auto, target);
                for &ctrl_id in PAD_STAGE_IDS {
                    assert!(
                        !pad_control_enabled(&off, ctrl_id),
                        "段が無効なのに {ctrl_id} が使える"
                    );
                }
            }
        }
        let on_auto_all = inputs(true, true, NumberTarget::All);
        for &ctrl_id in PAD_STAGE_IDS {
            let expected = ctrl_id != ID_PAD_WIDTH_EDIT && ctrl_id != ID_PAD_NTH_EDIT;
            assert_eq!(pad_control_enabled(&on_auto_all, ctrl_id), expected);
        }
        assert!(pad_control_enabled(
            &inputs(true, false, NumberTarget::All),
            ID_PAD_WIDTH_EDIT
        ));
        assert!(pad_control_enabled(
            &inputs(true, true, NumberTarget::Nth(3)),
            ID_PAD_NTH_EDIT
        ));
        assert!(!pad_control_enabled(
            &inputs(true, true, NumberTarget::Last),
            ID_PAD_NTH_EDIT
        ));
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
        for id_val in PAD_STAGE_IDS
            .iter()
            .chain(META_BUTTON_IDS)
            .chain(TOGGLE_IDS)
            .chain(EDIT_IDS)
            .chain(PRESET_IDS)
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
        let cases: [(&[i32], Vec<i32>); 3] = [
            (
                MODE_RADIO_IDS,
                ALL_SEARCH_MODES.into_iter().map(mode_ctrl_id).collect(),
            ),
            (
                CASE_MODE_RADIO_IDS,
                ALL_CASE_CHOICES
                    .into_iter()
                    .map(case_mode_ctrl_id)
                    .collect(),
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
        assert_eq!(menu.len(), 19);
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
        // 項目そのもの（#1386）。
        for t in ["{name}", "{name:1..8}", "{ext}", "{counter}", "{counter:x}"] {
            assert!(menu.iter().any(|(_, m)| *m == t), "{t} がメニューに無い");
        }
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

    #[test]
    fn ext_check_label_warns_when_template_drops_name() {
        crate::tests::i18n::init_i18n();
        let label = |template: &str| {
            ext_check_label(&RuleInputs {
                template: template.to_string(),
                ..RuleInputs::default()
            })
        };
        let replace = crate::fl!("batch-rename-replace-extension");
        let include = crate::fl!("batch-rename-include-extension");
        assert_ne!(replace, include);
        for t in ["{counter}", "photo_{counter}"] {
            assert_eq!(label(t), replace, "{t}");
        }
        for t in [
            "{name}",
            "",
            "{counter}_{name}",
            "{counter}{ext}",
            "{counter:+}",
        ] {
            assert_eq!(label(t), include, "{t}");
        }
    }

    /// 名前行・置換行の差し込みボタンのアクセスキーが互いに、またダイアログの他のアクセスキー
    /// （検索モード 3 つ・実行）とも重ならない（現在の言語で見る）。
    #[test]
    fn meta_button_access_keys_do_not_collide() {
        crate::tests::i18n::init_i18n();
        let key = |text: String| {
            let at = text
                .find('&')
                .unwrap_or_else(|| panic!("{text} にアクセスキーが無い"));
            text[at + 1..]
                .chars()
                .next()
                .unwrap()
                .to_lowercase()
                .to_string()
        };
        let keys = [
            key(crate::fl!("batch-rename-insert-metadata-name")),
            key(crate::fl!("batch-rename-insert-metadata")),
            key(crate::fl!("batch-rename-mode-fixed")),
            key(crate::fl!("batch-rename-mode-wildcard")),
            key(crate::fl!("batch-rename-mode-regex")),
            key(crate::fl!("batch-rename-execute")),
        ];
        let unique: HashSet<&String> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len(), "アクセスキーが重複: {keys:?}");
    }

    /// 差し込みボタンは**自分の行の欄**へ入れる（名前行 → 名前欄、置換行 → 置換欄）。
    ///
    /// 落ちる条件: ボタンと欄の対応が入れ替わる・検索欄など差し込み対象でない欄へ入る／
    /// 対応を持たないボタンが `META_BUTTON_IDS` に載っている／入れ先が入力欄の一覧
    /// （`EN_CHANGE` でプレビューが更新される欄）に無い。
    #[test]
    fn meta_buttons_insert_into_own_row() {
        assert_eq!(meta_button_target(ID_NAME_META_BUTTON), Some(ID_NAME_EDIT));
        assert_eq!(
            meta_button_target(ID_REPLACE_META_BUTTON),
            Some(ID_REPLACE_EDIT)
        );
        assert_eq!(meta_button_target(ID_SEARCH_EDIT), None);
        let targets: Vec<i32> = META_BUTTON_IDS
            .iter()
            .map(|&button| {
                meta_button_target(button)
                    .unwrap_or_else(|| panic!("ボタン {button} の入れ先が無い"))
            })
            .collect();
        for target in &targets {
            assert!(EDIT_IDS.contains(target), "{target} が入力欄の一覧に無い");
        }
        let unique: HashSet<i32> = targets.iter().copied().collect();
        assert_eq!(unique.len(), targets.len(), "2 つのボタンが同じ欄へ入る");
    }

    /// 書式エラーは正規表現エラーと区別され、名前テンプレート・置換文字列のどちらからも拾える。
    #[test]
    fn invalid_date_format_is_reported_as_such() {
        let bad = "{taken:%Q}";
        let template = RuleInputs {
            template: bad.to_string(),
            ..RuleInputs::default()
        };
        let replace = RuleInputs {
            search: "a".to_string(),
            replace: bad.to_string(),
            ..RuleInputs::default()
        };
        for inputs in [template, replace] {
            match build(&inputs, &["a.txt"], ExtensionScope::Stem) {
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

    /// `{counter}` / `{name}` の指定エラーは専用の種類で報告され、文言も別（#1386）。
    ///
    /// 落ちる条件: 指定エラーが `Pattern`（検索パターンの文言）へ化ける／サマリが
    /// `batch-rename-invalid-token` の文言にならない。置換文字列の中のトークンでも拾える。
    #[test]
    fn invalid_token_is_reported_as_such() {
        crate::tests::i18n::init_i18n();
        let bad = "{counter:+}";
        let template = RuleInputs {
            template: bad.to_string(),
            ..RuleInputs::default()
        };
        let replace = RuleInputs {
            search: "a".to_string(),
            replace: bad.to_string(),
            ..RuleInputs::default()
        };
        for inputs in [template, replace] {
            match build(&inputs, &["a.txt"], ExtensionScope::Stem) {
                Err(RuleError::InvalidToken(token)) => assert_eq!(token, bad),
                Err(other) => panic!("指定エラーが {other:?} になった"),
                Ok(_) => panic!("不正なトークンがエラーにならなかった"),
            }
        }
        let summary = RuleError::InvalidToken(bad.to_string()).summary();
        assert_eq!(
            summary,
            crate::fl!("batch-rename-invalid-token", token = bad)
        );
        assert!(summary.contains(bad));
        assert_ne!(summary, RuleError::Pattern(bad.to_string()).summary());
        assert_ne!(
            summary,
            RuleError::InvalidDateFormat(bad.to_string()).summary()
        );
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

    // ---- 合成ルールの構築（#937 / #1386） ----

    /// 値の引き当てが無い（トークンは項目そのものだけ）条件で、合成ルールを組む。
    fn build(
        inputs: &RuleInputs,
        names: &[&str],
        scope: ExtensionScope,
    ) -> Result<ComposedRule, RuleError> {
        inputs.build_rule(&items(names), scope, &|_| TokenLookup::EMPTY)
    }

    /// 合成ルールを `build_plan` まで通した、項目ごとの新しい名前（拡張子込み）。
    fn new_names(inputs: &RuleInputs, names: &[&str], scope: ExtensionScope) -> Vec<String> {
        plan_for(inputs, names, scope)
            .entries
            .into_iter()
            .map(|e| e.new_name)
            .collect()
    }

    fn plan_for(inputs: &RuleInputs, names: &[&str], scope: ExtensionScope) -> RenamePlan {
        let items = items(names);
        let rule = inputs
            .build_rule(&items, scope, &|_| TokenLookup::EMPTY)
            .expect("valid rule");
        build_plan(
            &items,
            &rule,
            scope,
            NameEquivalence::IgnoreCase,
            |_| false,
            &|_| TokenLookup::EMPTY,
        )
    }

    #[test]
    fn build_rule_replace_uses_search_mode() {
        // 置換の段では #936 の検索モードがそのまま効く。
        let inputs = RuleInputs {
            mode: SearchMode::Wildcard,
            search: "img*".to_string(),
            replace: "photo*".to_string(),
            ..RuleInputs::default()
        };
        let rule = build(&inputs, &["img1.txt"], ExtensionScope::Stem).expect("valid pattern");
        assert_eq!(rule.apply("img1", 0), "photo1");
    }

    /// 不正な正規表現はメッセージとして返る。
    #[test]
    fn build_rule_reports_invalid_regex() {
        let inputs = RuleInputs {
            mode: SearchMode::Regex,
            search: "(".to_string(),
            ..RuleInputs::default()
        };
        // `ComposedRule` は `Debug` ではないので `expect_err` は使えない。
        match build(&inputs, &["a.txt"], ExtensionScope::Stem) {
            Ok(_) => panic!("不正な正規表現がエラーにならなかった"),
            Err(RuleError::Pattern(message)) => {
                assert!(!message.is_empty(), "エラーメッセージが空")
            }
            Err(other) => panic!("正規表現エラーが {other:?} になった"),
        }
    }

    /// 連番は名前テンプレートの `{counter}` で付き、連番の行の既定値（開始・増分・桁数）が効く。
    #[test]
    fn build_rule_sequence_composes_number() {
        let inputs = RuleInputs {
            template: "photo_{counter}".to_string(),
            seq_start: 1,
            seq_step: 1,
            seq_width: 3,
            ..RuleInputs::default()
        };
        assert_eq!(
            new_names(&inputs, &["a.jpg", "b.jpg"], ExtensionScope::Stem),
            ["photo_001.jpg", "photo_002.jpg"]
        );
        let stepped = RuleInputs {
            seq_start: 10,
            seq_step: 5,
            seq_width: 1,
            ..inputs
        };
        assert_eq!(
            new_names(&stepped, &["a.jpg", "b.jpg"], ExtensionScope::Stem),
            ["photo_10.jpg", "photo_15.jpg"]
        );
    }

    /// 各段は固定順で**同時に**掛かる: 名前テンプレート → 置換 → 桁揃え → 大文字小文字。
    ///
    /// 落ちる条件: 段が排他になる／順が入れ替わる（置換が名前テンプレートの結果を見ない、
    /// 桁揃えが置換の結果を見ない、大文字小文字が最後でない）。
    #[test]
    fn build_rule_applies_all_stages_in_fixed_order() {
        let inputs = RuleInputs {
            template: "{name}_x{counter}".to_string(),
            seq_width: 1,
            search: "x".to_string(),
            replace: "y".to_string(),
            pad_enabled: true,
            pad_auto: false,
            pad_width: 3,
            pad_target: NumberTarget::Last,
            case_mode: Some(CaseMode::Upper),
            ..RuleInputs::default()
        };
        // a → a_x1（テンプレート）→ a_y1（置換）→ a_y001（桁揃え。最後の数値）→ A_Y001（大文字）。
        assert_eq!(
            new_names(&inputs, &["a.txt"], ExtensionScope::Stem),
            ["A_Y001.txt"]
        );
    }

    #[test]
    fn build_rule_pad_auto_uses_batch_max_width() {
        // 自動: img1 / img10 のバッチなので幅 2 が選ばれる。
        let inputs = RuleInputs {
            pad_enabled: true,
            pad_auto: true,
            pad_width: 5, // 自動が有効な間は無視される
            pad_target: NumberTarget::All,
            ..RuleInputs::default()
        };
        let rule =
            build(&inputs, &["img1.jpg", "img10.jpg"], ExtensionScope::Stem).expect("no pattern");
        assert_eq!(rule.apply("img1", 0), "img01");
    }

    /// 自動の桁揃えは、名前テンプレートを掛けた後の名前から幅を決める（#1386）。
    ///
    /// 落ちる条件: 桁揃えの幅を元の名前から決めてしまう（連番が増やした桁を見落とす）。
    #[test]
    fn build_rule_pad_auto_sees_template_output() {
        let inputs = RuleInputs {
            template: "{counter}".to_string(),
            seq_start: 9,
            seq_width: 0,
            pad_enabled: true,
            pad_auto: true,
            pad_target: NumberTarget::All,
            ..RuleInputs::default()
        };
        // 元の名前（a / b）に数値は無いが、テンプレートの後は 9 / 10 なので幅は 2。
        assert_eq!(
            new_names(&inputs, &["a.txt", "b.txt"], ExtensionScope::Stem),
            ["09.txt", "10.txt"]
        );
    }

    #[test]
    fn build_rule_pad_manual_uses_specified_width() {
        let inputs = RuleInputs {
            pad_enabled: true,
            pad_auto: false,
            pad_width: 4,
            pad_target: NumberTarget::All,
            ..RuleInputs::default()
        };
        let rule =
            build(&inputs, &["img1.jpg", "img10.jpg"], ExtensionScope::Stem).expect("no pattern");
        assert_eq!(rule.apply("img1", 0), "img0001");
    }

    #[test]
    fn build_rule_pad_honors_target() {
        let inputs = RuleInputs {
            pad_enabled: true,
            pad_auto: false,
            pad_width: 3,
            pad_target: NumberTarget::Last,
            ..RuleInputs::default()
        };
        let rule = build(&inputs, &["a1b2.txt"], ExtensionScope::Stem).expect("no pattern");
        assert_eq!(rule.apply("a1b2", 0), "a1b002");
    }

    /// 桁揃えの段が無効なら、自動・固定桁数・対象を変えても名前は変わらない（#1386）。
    ///
    /// 落ちる条件: `pad_enabled` を見ずに桁揃えが掛かる。
    #[test]
    fn pad_disabled_ignores_pad_settings() {
        let names = ["img1.jpg", "img10.jpg", "a1b2.txt"];
        let base = new_names(&RuleInputs::default(), &names, ExtensionScope::Stem);
        assert_eq!(base, names);
        for pad_auto in [true, false] {
            for pad_target in ALL_PAD_TARGETS {
                let inputs = RuleInputs {
                    pad_enabled: false,
                    pad_auto,
                    pad_width: 9,
                    pad_target,
                    ..RuleInputs::default()
                };
                assert_eq!(
                    new_names(&inputs, &names, ExtensionScope::Stem),
                    base,
                    "auto={pad_auto} target={pad_target:?}"
                );
            }
        }
    }

    /// 大文字小文字変換は選んだ種類がそのままルールになり、`None` は何も変えない（#938）。
    #[test]
    fn build_rule_case_applies_selected_mode() {
        let cases = [
            (Some(CaseMode::Upper), "MY FILE"),
            (Some(CaseMode::Lower), "my file"),
            (Some(CaseMode::Title), "My File"),
            (None, "My fILE"),
        ];
        for (mode, expected) in cases {
            let inputs = RuleInputs {
                case_mode: mode,
                ..RuleInputs::default()
            };
            let rule = build(&inputs, &["My fILE.txt"], ExtensionScope::Stem).expect("no pattern");
            assert_eq!(rule.apply("My fILE", 0), expected, "{mode:?}");
        }
    }

    /// 既定の入力では全件が `Unchanged`。ダイアログを開いた直後に何も改名されない状態であること。
    ///
    /// 落ちる条件: 既定のどれかの段（名前テンプレート・置換・桁揃え・大文字小文字）が名前を変える。
    #[test]
    fn default_inputs_are_identity() {
        let names = [
            "a.txt",
            "Photo.JPG",
            "README",
            "archive.tar.gz",
            "MiXeD.Name.Txt",
            "img001.png",
        ];
        for scope in ALL_SCOPES {
            let plan = plan_for(&RuleInputs::default(), &names, scope);
            assert_eq!(plan.entries.len(), names.len());
            for entry in &plan.entries {
                assert_eq!(
                    entry.status,
                    EntryStatus::Unchanged,
                    "{scope:?}: {} → {}",
                    entry.old_name,
                    entry.new_name
                );
            }
        }
    }

    // ---- 名前付きプリセット（#1452 / #1386）----

    /// 全ての選択肢が設定キーを往復する。
    ///
    /// バリアントを足したときにキーを書き忘れると、その選択肢だけがプリセットに保存できず
    /// 既定へ落ちる（保存はできたように見えて、呼び出すと別の設定が戻る）。`match` を持つ
    /// 書き出し側はビルドが落ちるが、**読み替え側は文字列比較なので落ちない**ため、
    /// 全バリアントを並べて往復を見る。
    #[test]
    fn preset_config_keys_round_trip() {
        for mode in ALL_SEARCH_MODES {
            assert_eq!(
                search_mode_from_config_key(search_mode_config_key(mode)),
                Some(mode),
                "{mode:?}"
            );
        }
        for mode in ALL_CASE_CHOICES {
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
        // 「変更しない」は `"none"` で保存し、未知の綴りとは区別する。
        assert_eq!(case_mode_config_key(None), "none");
        assert_eq!(case_mode_from_config_key("none"), Some(None));
        assert_eq!(case_mode_from_config_key("SHOUT"), None);
    }

    /// 選択肢のキーが互いにぶつかっていない（同じ綴りが 2 つの選択肢を指さない）。
    #[test]
    fn preset_config_keys_are_distinct_within_each_group() {
        let groups: [Vec<&'static str>; 4] = [
            ALL_SEARCH_MODES
                .into_iter()
                .map(search_mode_config_key)
                .collect(),
            ALL_CASE_CHOICES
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

    /// 全フィールドを既定以外にした入力一式。
    fn non_default_inputs() -> RuleInputs {
        RuleInputs {
            template: "{parent}_{name:1..4}_{counter}".to_string(),
            search: "a(b".to_string(),
            replace: "${1}x".to_string(),
            mode: SearchMode::Regex,
            ignore_case: true,
            seq_start: 7,
            seq_step: 3,
            seq_width: 5,
            pad_enabled: true,
            pad_auto: false,
            pad_width: 4,
            pad_target: NumberTarget::Nth(9),
            case_mode: Some(CaseMode::Title),
        }
    }

    /// 全フィールドを埋めた入力一式が、保存 → 呼出でそのまま戻る（新形式）。
    ///
    /// **段ごとに関係する欄だけを比べない。** 利用者が各段を切り替えながら詰めた値はどれも
    /// そのプリセットの中身で、呼び出したときに全部戻るのが期待どおりである。
    /// 大文字小文字の「変更しない」と桁揃えの有効/無効も両方の値で往復させる。
    #[test]
    fn new_preset_round_trips_all_inputs() {
        for case_mode in ALL_CASE_CHOICES {
            for pad_enabled in [false, true] {
                let inputs = RuleInputs {
                    case_mode,
                    pad_enabled,
                    ..non_default_inputs()
                };
                for scope in ALL_SCOPES {
                    let preset = inputs.to_preset("p", scope);
                    assert_eq!(preset.name.as_deref(), Some("p"));
                    let (restored, restored_scope) = RuleInputs::from_preset(&preset);
                    assert_eq!(
                        restored, inputs,
                        "{case_mode:?} / {pad_enabled} / {scope:?}"
                    );
                    assert_eq!(restored_scope, scope);
                }
            }
        }
    }

    /// 新形式の保存は旧形式のキーを書かず、`name_template` を書く。
    ///
    /// 落ちる条件: `operation` / `seq_prefix` / `seq_suffix` を書き戻す（読むと旧形式の読み替えが
    /// 走って各段が排他になる）／`name_template` を書かない（旧形式として読まれる）。
    #[test]
    fn new_preset_omits_legacy_keys() {
        let preset = non_default_inputs().to_preset("p", ExtensionScope::Stem);
        assert_eq!(preset.operation, None);
        assert_eq!(preset.seq_prefix, None);
        assert_eq!(preset.seq_suffix, None);
        assert_eq!(
            preset.name_template.as_deref(),
            Some("{parent}_{name:1..4}_{counter}")
        );
        // 空のテンプレートでも「有る」と書く（旧形式として読み替えさせない）。
        let empty = RuleInputs {
            template: String::new(),
            ..RuleInputs::default()
        };
        assert_eq!(
            empty.to_preset("p", ExtensionScope::Stem).name_template,
            Some(String::new())
        );
    }

    /// 大文字小文字の「変更しない」は `"none"` で保存され、読み戻すと `None` になる。
    #[test]
    fn case_none_round_trips() {
        let inputs = RuleInputs {
            case_mode: None,
            ..non_default_inputs()
        };
        let preset = inputs.to_preset("p", ExtensionScope::Stem);
        assert_eq!(preset.case_mode.as_deref(), Some("none"));
        assert_eq!(RuleInputs::from_preset(&preset).0.case_mode, None);
    }

    /// 旧形式の登録（`name_template` 無し）。どの操作でも、他の操作のために保存されていた値が
    /// 入っている状態にして、**選ばれていた操作の段だけ**が有効になることを見る。
    fn legacy_preset(operation: &str) -> BatchRenamePresetConfig {
        BatchRenamePresetConfig {
            name: Some("old".to_string()),
            operation: Some(operation.to_string()),
            search: Some("x".to_string()),
            replace: Some("y".to_string()),
            search_mode: Some("fixed".to_string()),
            seq_prefix: Some("photo_".to_string()),
            seq_suffix: Some(String::new()),
            seq_start: Some(1),
            seq_step: Some(1),
            seq_width: Some(3),
            pad_auto: Some(false),
            pad_width: Some(4),
            pad_target: Some("all".to_string()),
            case_mode: Some("lower".to_string()),
            ..BatchRenamePresetConfig::default()
        }
    }

    fn legacy_inputs(operation: &str) -> RuleInputs {
        RuleInputs::from_preset(&legacy_preset(operation)).0
    }

    /// 旧形式の置換: 置換の段だけが有効。保存されていた桁揃えの幅・大文字小文字の種類は効かない。
    #[test]
    fn legacy_preset_replace_enables_only_replace() {
        let inputs = legacy_inputs("replace");
        assert_eq!(inputs.template, DEFAULT_NAME_TEMPLATE);
        assert_eq!(inputs.search, "x");
        assert_eq!(inputs.replace, "y");
        assert!(!inputs.pad_enabled);
        assert_eq!(inputs.case_mode, None);
        // 小文字化も桁揃えも掛からず、x→y だけが起きる。
        assert_eq!(
            new_names(&inputs, &["Xx1.txt"], ExtensionScope::Stem),
            ["Xy1.txt"]
        );
        // 操作の無い登録・未知の操作も置換として読む。
        for preset in [
            BatchRenamePresetConfig {
                operation: None,
                ..legacy_preset("replace")
            },
            legacy_preset("teleport"),
        ] {
            let (inputs, _) = RuleInputs::from_preset(&preset);
            assert_eq!(inputs.template, DEFAULT_NAME_TEMPLATE);
            assert_eq!(inputs.search, "x");
            assert!(!inputs.pad_enabled && inputs.case_mode.is_none());
        }
    }

    /// 旧形式の連番: `前置き + {counter} + 後置き` の名前テンプレートになり、保存されていた
    /// 検索文字列・大文字小文字の種類は効かない。
    #[test]
    fn legacy_preset_sequence_becomes_counter_template() {
        let inputs = legacy_inputs("sequence");
        assert_eq!(inputs.template, "photo_{counter}");
        assert_eq!(inputs.search, "");
        assert!(!inputs.pad_enabled);
        assert_eq!(inputs.case_mode, None);
        assert_eq!(inputs.seq_width, 3);
        // 検索 "x" も小文字化も掛からず、旧連番と同じ名前になる。
        assert_eq!(
            new_names(&inputs, &["IMG_x.JPG", "B.JPG"], ExtensionScope::Stem),
            ["photo_001.JPG", "photo_002.JPG"]
        );
        // 後置きも合成される。
        let preset = BatchRenamePresetConfig {
            seq_suffix: Some("_raw".to_string()),
            ..legacy_preset("sequence")
        };
        assert_eq!(
            RuleInputs::from_preset(&preset).0.template,
            "photo_{counter}_raw"
        );
        // 前置き・後置きが無ければ `{counter}` だけ。
        let bare = BatchRenamePresetConfig {
            seq_prefix: None,
            seq_suffix: None,
            ..legacy_preset("sequence")
        };
        assert_eq!(RuleInputs::from_preset(&bare).0.template, "{counter}");
    }

    /// 旧形式の桁揃え: 桁揃えの段だけが有効。保存されていた幅・対象はそのまま使い、検索文字列・
    /// 大文字小文字の種類は効かない。
    #[test]
    fn legacy_preset_pad_enables_only_pad() {
        let inputs = legacy_inputs("pad");
        assert_eq!(inputs.template, DEFAULT_NAME_TEMPLATE);
        assert_eq!(inputs.search, "");
        assert!(inputs.pad_enabled);
        assert!(!inputs.pad_auto);
        assert_eq!(inputs.pad_width, 4);
        assert_eq!(inputs.case_mode, None);
        // x→y も小文字化も掛からず、桁だけが揃う。
        assert_eq!(
            new_names(&inputs, &["Xx1.jpg"], ExtensionScope::Stem),
            ["Xx0001.jpg"]
        );
    }

    /// 旧形式の大文字小文字: 変換の段だけが有効。検索文字列・桁揃えは効かない。種類が
    /// 未設定・未知なら旧形式の既定（すべて大文字）。
    #[test]
    fn legacy_preset_case_enables_only_case() {
        let inputs = legacy_inputs("case");
        assert_eq!(inputs.template, DEFAULT_NAME_TEMPLATE);
        assert_eq!(inputs.search, "");
        assert!(!inputs.pad_enabled);
        assert_eq!(inputs.case_mode, Some(CaseMode::Lower));
        // x→y も桁揃えも掛からず、小文字化だけが起きる。
        assert_eq!(
            new_names(&inputs, &["Xx1.JPG"], ExtensionScope::Stem),
            ["xx1.JPG"]
        );
        for case_mode in [None, Some("SHOUT".to_string())] {
            let preset = BatchRenamePresetConfig {
                case_mode,
                ..legacy_preset("case")
            };
            assert_eq!(
                RuleInputs::from_preset(&preset).0.case_mode,
                Some(CaseMode::Upper)
            );
        }
    }

    /// 旧形式の前置きに書かれたトークンは、名前テンプレートの中でそのままトークンとして生きる。
    #[test]
    fn legacy_sequence_prefix_tokens_survive() {
        let preset = BatchRenamePresetConfig {
            seq_prefix: Some("{parent}_".to_string()),
            seq_suffix: None,
            ..legacy_preset("sequence")
        };
        assert_eq!(
            RuleInputs::from_preset(&preset).0.template,
            "{parent}_{counter}"
        );
    }

    /// 未知の綴りは**その項目だけ**既定へ落ちる。他の項目は保存した値のまま残る。
    ///
    /// 綴り 1 つで設定一式が丸ごと既定へ戻ると、手で書いた config を開いた利用者には
    /// 「保存したはずのプリセットが空になった」としか見えない（#1446 と同じ性質の事故を
    /// プリセット 1 件の中で起こさない）。
    #[test]
    fn preset_unknown_keys_fall_back_per_field() {
        let inputs = RuleInputs {
            template: "keep_me{counter}".to_string(),
            seq_start: 42,
            case_mode: Some(CaseMode::Lower),
            ..RuleInputs::default()
        };
        let mut preset = inputs.to_preset("p", ExtensionScope::FullName);
        preset.search_mode = Some("fuzzy".to_string());
        preset.case_mode = Some("SHOUT".to_string());
        preset.pad_target = Some("middle".to_string());
        preset.extension_scope = Some("everything".to_string());

        let (restored, scope) = RuleInputs::from_preset(&preset);
        let d = RuleInputs::default();
        // 未知だった項目だけが既定へ（新形式の `case_mode` の既定は「変更しない」）。
        assert_eq!(restored.mode, d.mode);
        assert_eq!(restored.case_mode, d.case_mode);
        assert_eq!(restored.case_mode, None);
        assert_eq!(restored.pad_target, d.pad_target);
        assert_eq!(scope, ExtensionScope::Stem);
        // 綴りが正しかった項目はそのまま。
        assert_eq!(restored.template, "keep_me{counter}");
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
            name_template: Some("{counter}".to_string()),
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
}
