use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_REPLACESEL, EM_SETLIMITTEXT, EM_SETSEL};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_RETURN,
    VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DLGC_WANTMESSAGE, DestroyMenu, GetWindowRect, MF_SEPARATOR,
    MF_STRING, MSG, PM_REMOVE, PeekMessageW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN,
    TrackPopupMenu, WA_INACTIVE, WM_ACTIVATE, WM_CHAR, WM_GETDLGCODE, WM_KILLFOCUS, WM_MOVE,
    WM_PASTE, WM_SYSCHAR, WM_SYSKEYDOWN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT,
    CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWN, CBS_DROPDOWNLIST, CallWindowProcW, DefWindowProcW,
    EN_CHANGE, ES_PASSWORD, GWLP_USERDATA, GWLP_WNDPROC, GetDlgItem, GetPropW, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, MoveWindow, SendMessageW, SetPropW, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_KEYDOWN,
    WM_SETFONT, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU,
    WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use crate::presentation::components::path_completion_session::{
    CompletionEffect, PathCompletionSession,
};
use crate::presentation::dialogs::path_completion_popup::{
    CandidatePopup, WM_NF_PATH_COMPLETION_PICK,
};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, DialogPathCompletionRequest, DialogPathListing, WM_NF_PATH_COMPLETION_LISTING,
    send_app_message,
};

use crate::application::history_manager::HistoryManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
use crate::domain::job_ui::UnattendedPolicy;
use crate::domain::rename_assist::{
    NamePart, insertion_range, name_part, split_name, strip_copy_suffix, strip_leading_digits,
    strip_trailing_digits,
};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

// レイアウト定数（96 DPI 基準）
const DIALOG_WIDTH: i32 = 480;
const DIALOG_MARGIN_X: i32 = 12;
const EDIT_Y: i32 = 15;
const EDIT_H: i32 = 24;
const SEPARATOR_GAP: i32 = 12;
const BUTTON_TOP_MARGIN: i32 = 12;
const BUTTON_HEIGHT: i32 = 30;
const BUTTON_BOTTOM_MARGIN: i32 = 12;

// 任意行（#866 の形式選択 / #868 の分割サイズ / #1650 のパスワード）。入力欄の下に 0 本以上
// 差し込む。行はすべて「ラベル + コントロール」で高さも揃っているので、レイアウト定数は
// 共有し、**縦位置だけが行番号の関数**になる。
const EXTRA_ROW_GAP: i32 = 10;
const EXTRA_LABEL_W: i32 = 64;
const EXTRA_LABEL_GAP: i32 = 8;
const EXTRA_CONTROL_H: i32 = 24;
/// COMBOBOX は `CreateWindowExW` に渡した高さが**ドロップダウンを開いたときの高さ**になる
/// （閉じた状態の高さはフォントから自動で決まる）。全候補が見える程度を確保する。
/// EDIT にはこの読み替えが無いので、行の高さは種別ごとに [`ExtraShape::create_h`] で決める。
const EXTRA_COMBO_DROPPED_H: i32 = 220;

/// 行のコントロール ID は行番号から導く。ラベルと本体で別の基底を使うのは、
/// `WM_COMMAND` の通知（`CBN_SELCHANGE`）から**行番号を引き戻す**ため。
const ID_EXTRA_LABEL_BASE: i32 = 300;
const ID_EXTRA_CONTROL_BASE: i32 = 400;

/// `BM_GETCHECK` / `BM_SETCHECK` の値。windows クレートは `WPARAM` へそのまま渡せる形で
/// 公開していないので、`batch_rename_dialog` と同じく数値で持つ。
const BST_UNCHECKED: usize = 0;
const BST_CHECKED: usize = 1;

/// 単体リネームの「補助」ボタン（#2676）。任意行の ID 空間（300〜499）の外に置く。
const ID_RENAME_ASSIST: i32 = 600;
/// 補助メニューの項目 ID の起点。`TrackPopupMenu` は選ばれなかったとき 0 を返すので 1 以上。
const ID_ASSIST_MENU_FIRST: usize = 1000;
/// 「日付を挿入」の書式。一括リネームの差し込みメニューの「年月日」（`{created:%Y-%m-%d}`）と
/// 同じ綴り。「日時を挿入」は日時トークンの既定書式
/// （[`DEFAULT_DATE_FORMAT`](crate::application::rename_tokens::DEFAULT_DATE_FORMAT)）。
const ASSIST_DATE_FORMAT: &str = "%Y-%m-%d";

/// 単体リネームの補助（#2676）。メニューの項目と `Alt` キーの両方がここを引く。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssistAction {
    InsertDate,
    InsertDateTime,
    /// 開いた時点の名前の一部を貼り付ける（あふw の拡張改名の ALT+F / ALT+W / ALT+E）。
    Paste(NamePart),
    StripCopy,
    StripLeadingDigits,
    StripTrailingDigits,
}

impl AssistAction {
    /// メニューの並び。`None` は区切り線。
    const MENU: [Option<AssistAction>; 10] = [
        Some(Self::InsertDate),
        Some(Self::InsertDateTime),
        None,
        Some(Self::Paste(NamePart::Whole)),
        Some(Self::Paste(NamePart::Stem)),
        Some(Self::Paste(NamePart::Extension)),
        None,
        Some(Self::StripCopy),
        Some(Self::StripLeadingDigits),
        Some(Self::StripTrailingDigits),
    ];

    fn label_key(self) -> &'static str {
        match self {
            Self::InsertDate => "op-rename-assist-date",
            Self::InsertDateTime => "op-rename-assist-datetime",
            Self::Paste(NamePart::Whole) => "op-rename-assist-paste-whole",
            Self::Paste(NamePart::Stem) => "op-rename-assist-paste-stem",
            Self::Paste(NamePart::Extension) => "op-rename-assist-paste-ext",
            Self::StripCopy => "op-rename-assist-strip-copy",
            Self::StripLeadingDigits => "op-rename-assist-strip-leading-digits",
            Self::StripTrailingDigits => "op-rename-assist-strip-trailing-digits",
        }
    }

    /// 入力欄で効く `Alt` + 英字の仮想キー。メニューにもこの表記を併記する。
    ///
    /// `Ctrl` + 英字にしないのは、入力欄の既定（`Ctrl+A` 全選択・`Ctrl+Z` 取り消しなど）と
    /// 主窓のインクリメンタルサーチの予約を避けるため。`Alt` + 英字はモーダルループの中だけで
    /// 届くので、主窓の束縛とは衝突しない。
    const fn alt_key(self) -> Option<u8> {
        match self {
            Self::Paste(NamePart::Whole) => Some(b'F'),
            Self::Paste(NamePart::Stem) => Some(b'W'),
            Self::Paste(NamePart::Extension) => Some(b'E'),
            _ => None,
        }
    }

    fn from_alt_key(vk: u16) -> Option<Self> {
        Self::MENU
            .into_iter()
            .flatten()
            .find(|action| action.alt_key().is_some_and(|key| u16::from(key) == vk))
    }

    fn from_menu_id(id: usize) -> Option<Self> {
        Self::MENU
            .get(id.checked_sub(ID_ASSIST_MENU_FIRST)?)
            .copied()?
    }
}

/// 補助 1 回ぶんの入力欄の書き換え（UTF-16 単位）。`range` を `text` で置き換え、キャレットを
/// `caret`（`None` なら挿入した文字列の直後＝`EM_REPLACESEL` の既定）へ置く。
#[derive(Debug, PartialEq, Eq)]
struct AssistEdit {
    range: (usize, usize),
    text: String,
    caret: Option<usize>,
}

/// 補助 1 回ぶんの書き換えを決める。何も変わらないなら `None`。
///
/// `text` は入力欄の今の文字列、`selection` はその選択、`pristine` は開いてからまだ入力欄が
/// 編集されていないか、`original` は開いた時点の名前、`now` は挿入する日時。挿入は
/// [`insertion_range`] の規則（開いた直後の全選択なら語幹の末尾）に従う。ただし**名前全体の
/// 貼り付けだけは常に選択を置き換える**——全選択して `Alt+F` は「元の名前に戻す」操作で、
/// 語幹の末尾へ挿すと `reportreport.txt.txt` になる。整形は入力欄全体を置き換えてキャレットを
/// 語幹の末尾へ置く。
fn plan_assist(
    action: AssistAction,
    text: &str,
    selection: (usize, usize),
    pristine: bool,
    original: &str,
    now: &chrono::DateTime<chrono::Local>,
) -> Option<AssistEdit> {
    let keeps_whole_selection = pristine && action != AssistAction::Paste(NamePart::Whole);
    let insert = |inserted: String| {
        (!inserted.is_empty()).then(|| AssistEdit {
            range: insertion_range(text, selection, keeps_whole_selection),
            text: inserted,
            caret: None,
        })
    };
    let replace = |new_text: Option<String>| {
        new_text.map(|new_text| AssistEdit {
            range: (0, text.encode_utf16().count()),
            caret: Some(split_name(&new_text).0.encode_utf16().count()),
            text: new_text,
        })
    };
    match action {
        AssistAction::InsertDate => insert(now.format(ASSIST_DATE_FORMAT).to_string()),
        AssistAction::InsertDateTime => insert(
            now.format(crate::application::rename_tokens::DEFAULT_DATE_FORMAT)
                .to_string(),
        ),
        AssistAction::Paste(part) => insert(name_part(original, part).to_string()),
        AssistAction::StripCopy => replace(strip_copy_suffix(text)),
        AssistAction::StripLeadingDigits => replace(strip_leading_digits(text)),
        AssistAction::StripTrailingDigits => replace(strip_trailing_digits(text)),
    }
}

const fn id_extra_label(index: usize) -> i32 {
    ID_EXTRA_LABEL_BASE + index as i32
}
const fn id_extra_control(index: usize) -> i32 {
    ID_EXTRA_CONTROL_BASE + index as i32
}
/// コントロール ID から行番号を引く。任意行の本体でなければ `None`
/// （範囲内かどうかは呼び出し側が行数で確かめる）。
fn extra_row_index(id: i32) -> Option<usize> {
    usize::try_from(id - ID_EXTRA_CONTROL_BASE).ok()
}

// 導出定数（96 DPI 基準）。任意行が無いときは #866 以前と同じ 51 / 63 / 105 になる。
// EDIT_BOTTOM = EDIT_Y + EDIT_H = 39
// button_area_top = EDIT_BOTTOM + extra_rows_h + SEPARATOR_GAP
// BUTTON_Y = button_area_top + BUTTON_TOP_MARGIN
// DIALOG_HEIGHT = BUTTON_Y + BUTTON_HEIGHT + BUTTON_BOTTOM_MARGIN
const fn extra_rows_h(rows: usize) -> i32 {
    rows as i32 * (EXTRA_ROW_GAP + EXTRA_CONTROL_H)
}
/// `index` 行目の上端（96 DPI 基準）。
const fn extra_row_y_96(index: usize) -> i32 {
    EDIT_Y + EDIT_H + EXTRA_ROW_GAP + index as i32 * (EXTRA_ROW_GAP + EXTRA_CONTROL_H)
}
const fn button_area_top_96(rows: usize) -> i32 {
    EDIT_Y + EDIT_H + extra_rows_h(rows) + SEPARATOR_GAP
}
const fn button_y_96(rows: usize) -> i32 {
    button_area_top_96(rows) + BUTTON_TOP_MARGIN
}
const fn dialog_height(rows: usize) -> i32 {
    button_y_96(rows) + BUTTON_HEIGHT + BUTTON_BOTTOM_MARGIN
}

pub struct FileOperationDialog {
    parent: HWND,
    registered_folder_manager: Arc<RegisteredFolderManager>,
    /// サブフォルダー補完（#2317）の列挙を頼む主窓。[`with_path_completion`](Self::with_path_completion)
    /// を通した入口だけ `Some`（リネームや名前の入力では補完しない）。
    path_completion: Option<HWND>,
    /// 補完でフォルダーエイリアスの親（`/名前\`・`~\`、#1461）も展開するか。
    /// [`with_location_aliases`](Self::with_location_aliases) を通した入口だけ真。
    location_aliases: bool,
}

/// 圧縮ダイアログで確定した内容（#866 の形式 + #1650 のパスワード + #1454 の圧縮レベル）。
///
/// 組で返していたのを名前付きにしたのは、`(String, ArchiveFormat, String)` の 3 つめが
/// パスワードであることが呼び出し側から読めなくなったため。**どれも「画面に出ていた値」**で、
/// 名前欄の拡張子との調停や鍵と形式の突き合わせは呼び出し側が行う
/// （[`FileOperationDialog::show_compress`] の約束）。
///
/// [`Debug`] は実装しない（鍵がログへ落ちる経路を作らないため。#1397 と同じ規約）。
pub struct CompressChoice {
    /// 入力されたアーカイブ名。
    pub name: String,
    /// 形式コンボで選ばれていた形式。
    pub format: ArchiveFormat,
    /// 圧縮レベルコンボで選ばれていた段階。圧縮を持たない形式（TAR）では使われない。
    pub level: CompressionLevel,
    /// パスワード欄の文字列。空なら暗号化しない。
    pub password: String,
    /// 「選択項目ごとに個別のアーカイブを作成」が入っていたか（#1478）。
    ///
    /// 真のとき[`name`](Self::name) の**名前部分は使われない**（出力名は各項目名から作られる）が、
    /// 打たれた拡張子は単一モードと同じく形式の指定として効き続ける
    /// （[`ArchiveFormat::resolve_for_name`] の規約）。値の使い分けは呼び出し側の責任で、
    /// ここが返すのは画面に出ていたチェック状態だけである。
    pub separate: bool,
}

/// 宛先入力ダイアログに出す検証チェックの種類と初期値（#2621）。コピーは「コピー後に検証」、
/// 移動は「出所を消す前に検証」で文言が違うため、向きと値を一緒に運ぶ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferVerifyRow {
    /// コピー。値は設定 `verify_after_copy` から解いた初期値。
    Copy(bool),
    /// 移動。値は設定 `verify_after_move` から解いた初期値。
    Move(bool),
}

/// コピー / 移動の宛先入力ダイアログで確定した内容（#2017 の衝突方針 + #1473 の名前）。
///
/// 組で返していたのを名前付きにしたのは [`CompressChoice`] と同じ理由（3 つめが何かを
/// 呼び出し側から読めるように）。**どれも「画面に出ていた値」**で、名前の検証や空の扱いは
/// 呼び出し側（`renamed_sources`）が行う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferDestChoice {
    /// 入力された宛先。
    pub dest: String,
    /// 「衝突時」コンボで選ばれていた方針（`None`＝確認する）。
    pub policy: Option<UnattendedPolicy>,
    /// 名前欄の文字列。行が無いダイアログ（素の `C` / `M`）では `None`。行があれば空でも `Some`。
    pub new_name: Option<String>,
    /// 「コピー後に検証する」チェックの状態（#1387）。行が無い（移動の）ダイアログでは `None`。
    pub verify: Option<bool>,
}

/// リンク作成の宛先入力で確定した内容（#1342）。どれも「画面に出ていた値」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateLinkChoice {
    pub dest: String,
    pub mode: crate::domain::link::LinkMode,
}

/// 任意行の本体コントロールの見た目。**レイアウトが知る必要のあることだけ**をここに出す。
///
/// 行を足すたびにレイアウト計算へ分岐が増えないよう、位置と幅は共通のままにして、
/// 種別ごとに変わるのは「どのウィンドウクラスか」「作成時の高さをいくつで渡すか」だけに
/// 絞ってある。#1454（圧縮レベル＝コンボ）はこの列挙に何も足さずに載り、#1478（個別圧縮＝
/// チェックボックス）は 1 バリアントの追加だけで済む。
enum ExtraShape {
    /// COMBOBOX。`editable` が真なら `CBS_DROPDOWN`（候補以外も手で打てる）。
    Combo { editable: bool },
    /// 単一行の EDIT。`password` が真なら伏せ字（#1650）、偽なら素の入力欄（#1473 の名前行）。
    /// `numeric` が真なら数字だけを受け付ける（`ES_NUMBER`。#2677 の複製数）。
    Edit { password: bool, numeric: bool },
    /// チェックボックス（#1412）。**文字は自分で描く**ので左のラベル列を使わず、行の幅を
    /// まるごと使う（`BS_AUTOCHECKBOX` は `needs_own_label` が偽＝ボタン自身がテキストを持つ、
    /// [`dialog_theme`](crate::presentation::dialogs::dialog_theme) の規約）。
    Checkbox,
}

impl ExtraShape {
    /// `CreateWindowExW` へ渡す高さ。COMBOBOX だけは「開いたときの高さ」として解釈される。
    const fn create_h(&self) -> i32 {
        match self {
            Self::Combo { .. } => EXTRA_COMBO_DROPPED_H,
            Self::Edit { .. } | Self::Checkbox => EXTRA_CONTROL_H,
        }
    }

    /// 左に別のラベルコントロールを置くか。偽なら行のテキストは本体が自分で持ち、本体の矩形は
    /// ラベル列ぶんまで左へ広がる。
    const fn has_label(&self) -> bool {
        match self {
            Self::Combo { .. } | Self::Edit { .. } => true,
            Self::Checkbox => false,
        }
    }
}

/// 入力欄の下に差し込む任意行の中身。行を持たない用途（リネーム・展開先入力など）では空。
///
/// 形式（#866）・サイズ（#868）・パスワード（#1650）で違うのは**コントロールの種類と値の
/// 読み書き**だけで、レイアウトもフォント適用も DPI 追従も同じ。行そのものを 1 つに束ねて
/// おくと、4 つ目の用途が来てもレイアウト側に手を入れずに済む。
#[derive(Clone)]
enum ExtraRowKind {
    /// アーカイブ形式の選択（#866）。候補から選ぶだけなので `CBS_DROPDOWNLIST`。
    Format(ArchiveFormat),
    /// 分割サイズ（#868）。プリセットから選ぶことも手で書くこともできるので `CBS_DROPDOWN`
    /// （編集可能）。確定値はコンボの編集欄の文字列そのもの——プリセットの表示は
    /// [`parse_split_size`](crate::domain::split_size::parse_split_size) が読める綴りに
    /// してあるため、選んでも打っても同じ経路で解釈できる。
    Size { text: String, choices: Vec<String> },
    /// 圧縮レベルの選択（#1454）。候補から選ぶだけなので `CBS_DROPDOWNLIST`。
    ///
    /// **候補は形式で変わる**（[`ArchiveFormat::compression_levels`]）ので、形式行と違って
    /// 一覧を行に持つ。`Size` が候補を持つのと同じ形だが、あちらは開いてから変わらない
    /// のに対し、こちらは形式コンボの変更に合わせて
    /// [`sync_level_row`](DialogState::sync_level_row) が入れ替える。
    ///
    /// 候補から外れたときの `selected` は**表示に合わせて寄せる**（無圧縮の ZIP から
    /// TAR + gzip へ移ると最速になる）。控えだけ元のレベルを覚えておけば ZIP へ戻したときに
    /// 復元できるが、そうすると**画面に出ていない値を返す**ことになる——このダイアログは
    /// 「見えているものをそのまま返す」（[`FileOperationDialog::show_compress`]）で揃えてある。
    Level {
        selected: CompressionLevel,
        choices: Vec<CompressionLevel>,
    },
    /// 書庫に掛けるパスワード（#1650）。空なら暗号化しない。
    ///
    /// 値はこの行と戻り値にしか現れない。履歴（`HistoryManager`）へは渡さない——
    /// 名前欄と違い、ここは**履歴に残ってはいけない**種類の入力である
    /// （[`ArchivePasswordDialog`](crate::presentation::dialogs::archive_password_dialog) と同じ規約）。
    Password(String),
    /// 作ったフォルダーへ選択項目をまとめて移動するか（#1412）。
    ///
    /// この行を持たせるのは新規フォルダー作成だけで、しかも**移動できる選択があるときだけ**。
    /// 行の有無が「Shift+Enter に意味があるか」も兼ねている——リネームや圧縮の Enter が
    /// 修飾キーで別物へ化けないのは、そちらにこの行が無いからである。
    MoveSelection(bool),
    /// 書庫の中身が単一のフォルダーだけなら、その階層を作らずに展開するか（#1364）。
    ///
    /// [`MoveSelection`](Self::MoveSelection) と同じチェックボックスだが、**Shift+Enter の
    /// 意味づけは持たない**——あちらの修飾は [`move_selection_row`] が名指しで引くので、
    /// チェックボックスを持つ行が増えても展開ダイアログの Enter は素のままである。
    SkipSingleRoot(bool),
    /// 作ったフォルダーをそのまま開くか（#1483）。
    ///
    /// [`SkipSingleRoot`](Self::SkipSingleRoot) と同じくチェックボックスで、Shift+Enter の
    /// 意味づけは持たない。**この行だけは選択の有無に依らず常に出す**——中で作業を始めたいか
    /// どうかは、いま何が選ばれているかと関係が無いため。初期値は前回の選択
    /// （設定 `last_create_dir_enter_created`）。
    EnterCreatedDir(bool),
    /// 選択項目を 1 つにまとめず、項目ごとに別の書庫を作るか（#1478）。
    ///
    /// [`SkipSingleRoot`](Self::SkipSingleRoot) と同じくチェックボックスで、Shift+Enter の
    /// 意味づけは持たない。**初期値は常に偽**——記憶すると、次に「まとめて 1 つ」を作りたい
    /// 利用者が、名前欄に打った名前が使われないまま N 個の書庫を受け取ることになる。
    SeparateArchives(bool),
    /// その転送 1 回だけの同名衝突の方針（#2017）。候補は `UnattendedPolicy::CHOICES` の並び、
    /// 初期値は設定 `[file_operations] unattended`。`None` は「確認する」。
    ///
    /// この行を持たせるのはコピー / 移動の宛先入力（`show_transfer_dest`）だけ。Shift+Enter の
    /// 意味づけは持たない。
    ConflictPolicy(Option<UnattendedPolicy>),
    /// 宛先で名乗る名前（#1473 別名でコピー / 移動）。初期値は出所の項目名。
    ///
    /// この行を持たせるのは `copy-as` / `move-as` から開いた宛先入力（`show_transfer_dest` に
    /// `rename_from` が渡ったとき）だけで、素の `C` / `M` のダイアログには出ない。空のまま・
    /// 出所と同じ名前で確定したときの扱い（素のコピー / 移動へ倒す）と、名前の検証
    /// （`is_generatable_name`）は呼び出し側が行う——ここが返すのは打たれた文字列そのもの。
    /// Shift+Enter の意味づけは持たない。
    DestName(String),
    /// リンクの種類（#1342）。候補は `LinkModeChoice::ALL` の並び（シンボリックリンク /
    /// ハードリンクかジャンクション）。
    ///
    /// 候補から選ぶだけなので `CBS_DROPDOWNLIST`。この行を持たせるのはリンク作成の宛先入力
    /// （`show_create_link`）だけ。Shift+Enter の意味づけは持たない。
    LinkMode(LinkModeChoice),
    /// シンボリックリンクを相対パスで保存するか（#1342）。チェックボックス。
    ///
    /// ハードリンク / ジャンクションでは読まれない（画面に出ていた値をそのまま返し、畳むのは
    /// [`link_mode_value`]）。
    RelativeLink(bool),
    /// コピー後に出所と宛先を読み直して照合するか（#1387）。チェックボックス。
    ///
    /// この行を持たせるのはコピーの宛先入力（`show_transfer_dest` に [`TransferVerifyRow::Copy`]
    /// が渡ったとき）だけ。移動は [`VerifyBeforeSourceDelete`](Self::VerifyBeforeSourceDelete)。
    /// 初期値は設定 `[file_operations] verify_after_copy`。Shift+Enter の意味づけは持たない。
    VerifyAfterCopy(bool),
    /// 移動で出所を消す前に出所と宛先を照合するか（#2621）。チェックボックス。
    ///
    /// 移動の宛先入力（[`TransferVerifyRow::Move`]）にだけ出る。文言がコピーと違う（「消す前に」）
    /// ので別の変種にしてある。初期値は設定 `[file_operations] verify_after_move`。
    /// Shift+Enter の意味づけは持たない。
    VerifyBeforeSourceDelete(bool),
    /// 複製数（#2677）。数字だけの EDIT。初期値は `1`。
    ///
    /// この行を持たせるのは単一項目の複製の名前入力（`show_duplicate`）だけ。値は打たれた
    /// 文字列のまま返し、範囲の検証（`parse_duplicate_count`）は呼び出し側が行う。Shift+Enter の
    /// 意味づけは持たない。
    CopyCount(String),
}

/// 「種類」コンボの候補（#1342）。`LinkMode` からフラグを外したもの——相対パスは別のチェック
/// 行が持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkModeChoice {
    Symbolic,
    HardOrJunction,
}

impl LinkModeChoice {
    pub const ALL: [LinkModeChoice; 2] = [Self::Symbolic, Self::HardOrJunction];

    fn label_key(self) -> &'static str {
        match self {
            Self::Symbolic => "op-link-mode-symbolic",
            Self::HardOrJunction => "op-link-mode-hard",
        }
    }
}

impl ExtraRowKind {
    /// 行のテキストの i18n キー。ラベルを持つ行（[`ExtraShape::has_label`]）では左のラベルへ、
    /// 持たない行（チェックボックス）では本体コントロール自身へ入る。
    fn text_key(&self) -> &'static str {
        match self {
            Self::Format(_) => "op-compress-format-label",
            Self::Level { .. } => "op-compress-level-label",
            Self::Size { .. } => "op-split-size-label",
            Self::Password(_) => "op-compress-password-label",
            Self::MoveSelection(_) => "op-create-dir-move-selection",
            Self::SkipSingleRoot(_) => "op-extract-skip-single-root",
            Self::EnterCreatedDir(_) => "op-create-dir-enter-created",
            Self::SeparateArchives(_) => "op-compress-separate",
            Self::ConflictPolicy(_) => "op-transfer-conflict-label",
            Self::DestName(_) => "op-transfer-as-name-label",
            Self::LinkMode(_) => "op-link-mode-label",
            Self::RelativeLink(_) => "op-link-relative",
            Self::VerifyAfterCopy(_) => "op-transfer-verify",
            Self::VerifyBeforeSourceDelete(_) => "op-transfer-verify-move",
            Self::CopyCount(_) => "op-duplicate-count-label",
        }
    }

    /// 本体コントロールの見た目。
    fn shape(&self) -> ExtraShape {
        match self {
            Self::Format(_) | Self::Level { .. } | Self::ConflictPolicy(_) | Self::LinkMode(_) => {
                ExtraShape::Combo { editable: false }
            }
            Self::Size { .. } => ExtraShape::Combo { editable: true },
            Self::Password(_) => ExtraShape::Edit {
                password: true,
                numeric: false,
            },
            Self::DestName(_) => ExtraShape::Edit {
                password: false,
                numeric: false,
            },
            Self::CopyCount(_) => ExtraShape::Edit {
                password: false,
                numeric: true,
            },
            Self::MoveSelection(_)
            | Self::SkipSingleRoot(_)
            | Self::EnterCreatedDir(_)
            | Self::SeparateArchives(_)
            | Self::RelativeLink(_)
            | Self::VerifyAfterCopy(_)
            | Self::VerifyBeforeSourceDelete(_) => ExtraShape::Checkbox,
        }
    }

    /// ドロップダウンに並べる候補（宣言順）。コンボ以外では空。
    fn items(&self) -> Vec<String> {
        match self {
            // 並び順は `ArchiveFormat::ALL` そのまま。インデックスで引き戻すので順序が命。
            Self::Format(_) => ArchiveFormat::ALL
                .iter()
                .map(|f| f.label().to_string())
                .collect(),
            // 段階名は固有名詞ではないので訳す（形式名との違い）。並びは弱い順のまま。
            Self::Level { choices, .. } => choices
                .iter()
                .map(|level| crate::infrastructure::i18n::tr(level.label_key()))
                .collect(),
            Self::Size { choices, .. } => choices.clone(),
            // 並び順は `UnattendedPolicy::CHOICES` そのまま（設定ダイアログの「無人モード」
            // コンボと同じ単一ソース）。
            Self::ConflictPolicy(_) => UnattendedPolicy::CHOICES
                .iter()
                .map(|choice| conflict_choice_label(*choice))
                .collect(),
            Self::Password(_)
            | Self::DestName(_)
            | Self::CopyCount(_)
            | Self::MoveSelection(_)
            | Self::SkipSingleRoot(_)
            | Self::EnterCreatedDir(_)
            | Self::SeparateArchives(_)
            | Self::RelativeLink(_)
            | Self::VerifyAfterCopy(_)
            | Self::VerifyBeforeSourceDelete(_) => Vec::new(),
            // 並び順は `LinkModeChoice::ALL` そのまま。インデックスで引き戻すので順序が命。
            Self::LinkMode(_) => LinkModeChoice::ALL
                .iter()
                .map(|choice| crate::infrastructure::i18n::tr(choice.label_key()))
                .collect(),
        }
    }

    /// 最初に選んでおく候補の位置。文字列で初期化する種別では `None`。
    fn initial_index(&self) -> Option<usize> {
        match self {
            Self::Format(selected) => ArchiveFormat::ALL.iter().position(|f| f == selected),
            Self::Level { selected, choices } => choices.iter().position(|l| l == selected),
            Self::ConflictPolicy(selected) => {
                UnattendedPolicy::CHOICES.iter().position(|c| c == selected)
            }
            Self::LinkMode(selected) => LinkModeChoice::ALL.iter().position(|c| c == selected),
            Self::Size { .. }
            | Self::Password(_)
            | Self::DestName(_)
            | Self::CopyCount(_)
            | Self::MoveSelection(_)
            | Self::SkipSingleRoot(_)
            | Self::EnterCreatedDir(_)
            | Self::SeparateArchives(_)
            | Self::RelativeLink(_)
            | Self::VerifyAfterCopy(_)
            | Self::VerifyBeforeSourceDelete(_) => None,
        }
    }

    /// 最初に入れる文字列。候補の選択で初期化する種別では `None`。
    fn initial_text(&self) -> Option<&str> {
        match self {
            Self::Format(_)
            | Self::Level { .. }
            | Self::MoveSelection(_)
            | Self::SkipSingleRoot(_)
            | Self::EnterCreatedDir(_)
            | Self::SeparateArchives(_)
            | Self::ConflictPolicy(_)
            | Self::LinkMode(_)
            | Self::RelativeLink(_)
            | Self::VerifyAfterCopy(_)
            | Self::VerifyBeforeSourceDelete(_) => None,
            Self::Size { text, .. } => Some(text),
            Self::Password(text) | Self::DestName(text) | Self::CopyCount(text) => Some(text),
        }
    }

    /// 最初のチェック状態。チェックボックス以外の種別では `None`。
    fn initial_check(&self) -> Option<bool> {
        match self {
            Self::MoveSelection(checked)
            | Self::SkipSingleRoot(checked)
            | Self::EnterCreatedDir(checked)
            | Self::SeparateArchives(checked)
            | Self::RelativeLink(checked)
            | Self::VerifyAfterCopy(checked)
            | Self::VerifyBeforeSourceDelete(checked) => Some(*checked),
            Self::Format(_)
            | Self::Level { .. }
            | Self::Size { .. }
            | Self::Password(_)
            | Self::DestName(_)
            | Self::CopyCount(_)
            | Self::ConflictPolicy(_)
            | Self::LinkMode(_) => None,
        }
    }

    /// 確定時にコントロールから現在値を読み直す。`CBN_SELCHANGE` を取りこぼしても値がずれない。
    fn refresh_from(&mut self, control: HWND) {
        match self {
            Self::Format(selected) => {
                if let Some(current) = DialogState::selected_format(control) {
                    *selected = current;
                }
            }
            // 候補が空（TAR）のときは `CB_ERR` が返るので、控えをそのまま残す。返した値は
            // 書き出し側で使われない（圧縮を持たない形式なので）。
            Self::Level { selected, choices } => {
                if let Some(current) =
                    DialogState::selected_index(control).and_then(|i| choices.get(i))
                {
                    *selected = *current;
                }
            }
            Self::ConflictPolicy(selected) => {
                if let Some(current) = DialogState::selected_index(control)
                    .and_then(|i| UnattendedPolicy::CHOICES.get(i))
                {
                    *selected = *current;
                }
            }
            Self::LinkMode(selected) => {
                if let Some(current) =
                    DialogState::selected_index(control).and_then(|i| LinkModeChoice::ALL.get(i))
                {
                    *selected = *current;
                }
            }
            // 編集欄を持つ種別は、候補を選んでも手で打っても文字列が最新の値。
            Self::Size { text, .. } => *text = DialogState::get_edit_text(control),
            Self::Password(text) | Self::DestName(text) | Self::CopyCount(text) => {
                *text = DialogState::get_edit_text(control)
            }
            Self::MoveSelection(checked)
            | Self::SkipSingleRoot(checked)
            | Self::EnterCreatedDir(checked)
            | Self::SeparateArchives(checked)
            | Self::RelativeLink(checked)
            | Self::VerifyAfterCopy(checked)
            | Self::VerifyBeforeSourceDelete(checked) => {
                *checked = DialogState::is_checked(control)
            }
        }
    }
}

/// 衝突時コンボの選択肢 1 つの表示名（#2017）。並び順とは独立に、選択肢そのものから引く。
///
/// 設定パネル（`panel_unattended.rs`）の文言（「確認せずに上書きする」等）を流用しないのは、
/// あちらが「以後ずっと」の既定動作の説明で、ここは「この転送だけ」の選択だから。
fn conflict_choice_label(choice: Option<UnattendedPolicy>) -> String {
    match choice {
        None => crate::fl!("op-transfer-conflict-ask"),
        Some(UnattendedPolicy::Overwrite) => crate::fl!("op-transfer-conflict-overwrite"),
        Some(UnattendedPolicy::Skip) => crate::fl!("op-transfer-conflict-skip"),
        Some(UnattendedPolicy::KeepBoth) => crate::fl!("op-transfer-conflict-keep-both"),
        Some(UnattendedPolicy::KeepNewer) => crate::fl!("op-transfer-conflict-newer"),
    }
}

/// 作った任意行のハンドル ＝ `(ラベル（持つ行だけ）, 本体)`。
type ExtraRowHandles = (Option<HWND>, HWND);

/// 任意行の状態（HWND は `on_create` で埋まる）。
struct ExtraRow {
    /// 左のラベル。自分でテキストを持つ種別（チェックボックス）では `None`。
    label: Option<HWND>,
    control: HWND,
    kind: ExtraRowKind,
}

/// 「選択項目を移動する」行の位置（#1412）。持たないダイアログでは `None`。
///
/// Shift+Enter の意味づけ（この行のチェックを立ててから確定する）と、戻り値の組み立ての
/// **両方がこの 1 つの述語を引く**。別々に列挙すると、行を持たないダイアログで Shift+Enter が
/// 素の Enter と違う結末になる形を作れてしまう。
fn move_selection_row<'a>(kinds: impl IntoIterator<Item = &'a ExtraRowKind>) -> Option<usize> {
    kinds
        .into_iter()
        .position(|kind| matches!(kind, ExtraRowKind::MoveSelection(_)))
}

/// 開いた時点でフォーカスを置く任意行の位置（#1473）。持たないダイアログでは `None`＝入力欄。
///
/// 名前の行だけがこれに当たる。宛先の入力欄より下に並ぶ行へ先にフォーカスを置くのは、
/// 別名でコピー / 移動では**宛先は反対ペインのままで名前だけ変える**のが典型だから。
/// 引き当てを述語にしてあるのは [`move_selection_row`] と同じ理由（位置を決め打ちしない）。
fn initial_focus_row<'a>(kinds: impl IntoIterator<Item = &'a ExtraRowKind>) -> Option<usize> {
    kinds
        .into_iter()
        .position(|kind| matches!(kind, ExtraRowKind::DestName(_)))
}

/// 新規フォルダー作成ダイアログが載せる任意行（#1412 の移動 / #1483 の進入）。
///
/// 並びがそのまま画面の上から下になる。**移動の行は選択があるときだけ、進入の行は常に**——
/// 出す条件が行ごとに違うので、組み立てを [`FileOperationDialog::show_create_dir`] の中へ
/// 書かずにここへ出しておく（[`compress_rows`] と同じ理由で、読み取り側と対で直せるように）。
fn create_dir_rows(
    offer_move: bool,
    move_initially_checked: bool,
    enter_initially_checked: bool,
) -> Vec<ExtraRowKind> {
    let mut rows = Vec::new();
    if offer_move {
        rows.push(ExtraRowKind::MoveSelection(move_initially_checked));
    }
    rows.push(ExtraRowKind::EnterCreatedDir(enter_initially_checked));
    rows
}

/// 複製の名前入力が載せる任意行（#2677 の複製数）。読み取りは [`duplicate_count_value`]。
fn duplicate_rows() -> Vec<ExtraRowKind> {
    vec![ExtraRowKind::CopyCount("1".to_string())]
}

/// 確定した任意行から複製数欄の文字列を取り出す（[`duplicate_rows`] の対）。
fn duplicate_count_value(extra: Vec<ExtraRowKind>) -> String {
    extra
        .into_iter()
        .find_map(|kind| match kind {
            ExtraRowKind::CopyCount(text) => Some(text),
            _ => None,
        })
        .unwrap_or_default()
}

/// 圧縮ダイアログが載せる任意行（#866 の形式 / #1454 の圧縮レベル / #1650 のパスワード /
/// #1478 の個別圧縮）。
///
/// 並びがそのまま画面の上から下になる。組み立てと読み取り（[`compress_choice`]）を隣に
/// 置いてあるのは、行を 1 つ足すときに**両方**を直させるため。
fn compress_rows(
    initial_format: ArchiveFormat,
    initial_level: CompressionLevel,
) -> Vec<ExtraRowKind> {
    vec![
        ExtraRowKind::Format(initial_format),
        ExtraRowKind::Level {
            selected: initial_level,
            // 実際の候補は `sync_level_row` が形式に合わせて入れる。ここで初期形式ぶんを
            // 組み立てると、同じ規則が 2 か所になる。
            choices: Vec::new(),
        },
        ExtraRowKind::Password(String::new()),
        // 形式・レベルと違い、**前回の状態は覚えない**（`ExtraRowKind::SeparateArchives` 参照）。
        ExtraRowKind::SeparateArchives(false),
    ]
}

/// 圧縮レベル行が、いま選ばれている形式に対して**どうあるべきか**（#1454）。
///
/// 返すのは `(候補, 選ばせる段階)`。候補が空なら欄は無効（圧縮を持たない形式）で、
/// そのとき選ばせる段階も `None` になる。
///
/// Win32 の呼び出しから切り離してあるのは、規則そのもの——「候補は形式が決める」
/// 「選択はできるだけ保つ」「圧縮が無ければ欄ごと無効」——をテストで縛るため。
/// [`sync_level_row`](DialogState::sync_level_row) はこの答えをコントロールへ写すだけにする。
fn level_row_state(
    format: ArchiveFormat,
    selected: CompressionLevel,
) -> (&'static [CompressionLevel], Option<CompressionLevel>) {
    (format.compression_levels(), format.nearest_level(selected))
}

/// 確定した任意行から圧縮ダイアログの答えを組み立てる（[`compress_rows`] の対）。
fn compress_choice(name: String, extra: Vec<ExtraRowKind>) -> CompressChoice {
    let mut format = None;
    let mut level = None;
    let mut password = String::new();
    let mut separate = false;
    for kind in extra {
        match kind {
            ExtraRowKind::Format(f) => format = Some(f),
            ExtraRowKind::Level { selected, .. } => level = Some(selected),
            ExtraRowKind::Password(p) => password = p,
            ExtraRowKind::SeparateArchives(checked) => separate = checked,
            ExtraRowKind::Size { .. }
            | ExtraRowKind::MoveSelection(_)
            | ExtraRowKind::SkipSingleRoot(_)
            | ExtraRowKind::EnterCreatedDir(_)
            | ExtraRowKind::ConflictPolicy(_)
            | ExtraRowKind::DestName(_)
            | ExtraRowKind::CopyCount(_)
            | ExtraRowKind::LinkMode(_)
            | ExtraRowKind::RelativeLink(_)
            | ExtraRowKind::VerifyAfterCopy(_)
            | ExtraRowKind::VerifyBeforeSourceDelete(_) => {}
        }
    }
    // 行が消える経路は無いが、既定（ZIP / 標準）へ倒して型で穴を塞いでおく。
    CompressChoice {
        name,
        format: format.unwrap_or_default(),
        level: level.unwrap_or_default(),
        password,
        separate,
    }
}

/// 任意行の確定値から「選択項目を移動する」の答えを取り出す（#1412）。行が無ければ偽。
fn move_selection_value(kinds: &[ExtraRowKind]) -> bool {
    kinds
        .iter()
        .any(|kind| matches!(kind, ExtraRowKind::MoveSelection(true)))
}

/// 任意行の確定値から「作成後にこのフォルダーを開く」の答えを取り出す（#1483）。
fn enter_created_dir_value(kinds: &[ExtraRowKind]) -> bool {
    kinds
        .iter()
        .any(|kind| matches!(kind, ExtraRowKind::EnterCreatedDir(true)))
}

/// コピー / 移動の宛先入力ダイアログが載せる任意行（#2017 / #1473）。
///
/// 並びは「名前（別名でコピー / 移動のときだけ）→ 衝突時 → 検証（`initial_verify` が `Some` のとき）」。
/// `initial_verify` はコピーなら [`TransferVerifyRow::Copy`]（コピー後に検証）、移動なら
/// [`TransferVerifyRow::Move`]（出所を消す前に検証、#2621）で、その値が検証チェックの初期値。
/// `None` では行を出さない。
///
/// 名前の行は `rename_from` が
/// あるときだけ出す——素の `C` / `M` に名前欄が出ると、打ち間違いで意図しない改名が起きる
/// 余地ができる。組み立てと読み取り（[`conflict_policy_value`] / [`dest_name_value`]）を
/// 隣に置く（[`compress_rows`] と同じ理由）。
fn transfer_dest_rows(
    initial: Option<UnattendedPolicy>,
    rename_from: Option<&str>,
    initial_verify: Option<TransferVerifyRow>,
) -> Vec<ExtraRowKind> {
    let mut rows = Vec::with_capacity(3);
    if let Some(name) = rename_from {
        rows.push(ExtraRowKind::DestName(name.to_string()));
    }
    rows.push(ExtraRowKind::ConflictPolicy(initial));
    match initial_verify {
        Some(TransferVerifyRow::Copy(verify)) => rows.push(ExtraRowKind::VerifyAfterCopy(verify)),
        Some(TransferVerifyRow::Move(verify)) => {
            rows.push(ExtraRowKind::VerifyBeforeSourceDelete(verify));
        }
        None => {}
    }
    rows
}

/// 任意行の確定値から検証の答えを取り出す（[`transfer_dest_rows`] の対、#1387 / #2621）。
/// コピー・移動どちらの行でも値を返し、行が無ければ `None`。
fn verify_value(kinds: &[ExtraRowKind]) -> Option<bool> {
    kinds.iter().find_map(|kind| match kind {
        ExtraRowKind::VerifyAfterCopy(v) | ExtraRowKind::VerifyBeforeSourceDelete(v) => Some(*v),
        _ => None,
    })
}

/// 任意行の確定値から「宛先で名乗る名前」を取り出す（[`transfer_dest_rows`] の対、#1473）。
/// 行が無ければ `None`。**行があれば空文字列でも `Some`**——空をどう扱うかは呼び出し側の規則
/// （出所の名前のまま）で、ここで `None` へ畳むと「行が無かった」と区別できなくなる。
fn dest_name_value(kinds: &[ExtraRowKind]) -> Option<String> {
    kinds.iter().find_map(|kind| match kind {
        ExtraRowKind::DestName(name) => Some(name.clone()),
        _ => None,
    })
}

/// 任意行の確定値から「この転送の衝突方針」を取り出す（[`transfer_dest_rows`] の対）。
/// 行が無ければ「確認する」相当の `None`。
fn conflict_policy_value(kinds: &[ExtraRowKind]) -> Option<UnattendedPolicy> {
    kinds
        .iter()
        .find_map(|kind| match kind {
            ExtraRowKind::ConflictPolicy(p) => Some(*p),
            _ => None,
        })
        .flatten()
}

/// リンク作成の宛先入力ダイアログが載せる任意行（#1342）。「種類」コンボと「相対パスで作成」
/// チェックの 2 行固定。並びと組み立て・読み取り（[`link_mode_value`]）を隣に置く
/// （[`compress_rows`] と同じ理由）。
fn create_link_rows(initial: crate::domain::link::LinkMode) -> Vec<ExtraRowKind> {
    let (choice, relative) = match initial {
        crate::domain::link::LinkMode::Symbolic { relative } => {
            (LinkModeChoice::Symbolic, relative)
        }
        crate::domain::link::LinkMode::HardOrJunction => (LinkModeChoice::HardOrJunction, false),
    };
    vec![
        ExtraRowKind::LinkMode(choice),
        ExtraRowKind::RelativeLink(relative),
    ]
}

/// 任意行の確定値から「リンクの種類」を取り出す（[`create_link_rows`] の対、#1342）。
/// 「種類」コンボが `Symbolic` のときだけ「相対パスで作成」チェックの値を畳み込む。
/// 行が無ければ `Symbolic { relative: false }`。
fn link_mode_value(kinds: &[ExtraRowKind]) -> crate::domain::link::LinkMode {
    let choice = kinds.iter().find_map(|kind| match kind {
        ExtraRowKind::LinkMode(c) => Some(*c),
        _ => None,
    });
    let relative = kinds
        .iter()
        .any(|kind| matches!(kind, ExtraRowKind::RelativeLink(true)));
    match choice {
        Some(LinkModeChoice::HardOrJunction) => crate::domain::link::LinkMode::HardOrJunction,
        Some(LinkModeChoice::Symbolic) | None => {
            crate::domain::link::LinkMode::Symbolic { relative }
        }
    }
}

enum DialogMode {
    Normal,
    History { cursor: usize, saved_text: String },
    RegisteredFolder { cursor: usize, saved_text: String },
}

/// 入力欄の書き換えの出所（#2317）。循環のモードを抜けるかどうかを決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditSource {
    /// 履歴・登録フォルダーの循環（と、その `Esc` による復元）が書いた。モードは書いた側が決める。
    Cycling,
    /// 利用者の打鍵。
    User,
    /// 補完の候補の選択・確定。
    Completion,
}

impl DialogMode {
    /// 入力欄が書き換わった後のモード。循環以外の書き換えは循環を抜ける。
    ///
    /// 循環中の確定は入力欄の文字列ではなく循環で選んだ場所を返す（`on_command`）ので、抜けないと
    /// 利用者が打った文字列も、補完で選んだ候補も捨てられて、見えている宛先と違う場所へ運ばれる。
    fn after_edit(&mut self, source: EditSource) {
        if source != EditSource::Cycling {
            *self = DialogMode::Normal;
        }
    }
}

/// 入力欄のサブフォルダー補完（#2317）。
///
/// 状態と規則は [`PathCompletionSession`]、候補の窓は [`CandidatePopup`]、列挙は主窓
/// （[`AppMessage::DialogPathCompletion`] で頼み、[`WM_NF_PATH_COMPLETION_LISTING`] で届く）。
/// ここはそれらを入力欄のメッセージへつなぐだけ。
struct DialogCompletion {
    /// 列挙を頼む主窓。
    main: HWND,
    session: PathCompletionSession,
    /// 入力欄ができてから（`on_create`）作る。
    popup: Option<CandidatePopup>,
}

struct DialogState {
    window: HWND,
    edit_handle: HWND,
    edit_old_proc: Option<isize>,
    result_path: Option<String>,
    history: Vec<String>,
    mode: DialogMode,
    initial_input: String,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    registered_folder_manager: Arc<RegisteredFolderManager>,
    /// 任意行（#866 の形式選択 / #868 の分割サイズ / #1650 のパスワード）。宣言順に上から
    /// 並び、レイアウトはこの本数ぶん伸びる。空なら #866 以前と同じ見た目になる。
    extra_rows: Vec<ExtraRow>,
    /// 名前欄が空のままでは確定させない（#1871）。真にするのは新規フォルダー作成
    /// （[`FileOperationDialog::show_create_dir`]）だけ。
    require_name: bool,
    /// 改行を含むテキストの貼り付けを `" | "` 区切りの 1 行へ畳む（#1365）。真にするのは
    /// 新規フォルダー作成だけ——`|` と改行が「フォルダー名の区切り」になるのはそこだけで、
    /// 他の入力（パス・名前）では従来どおり入力欄の既定の貼り付けに任せる。
    join_pasted_lines: bool,
    /// 入力欄をプログラムで書き換えている最中か。書き換えで届く `EN_CHANGE` を打鍵と区別する
    /// （補完を始めない・履歴 / 登録フォルダーの循環を抜けない）。
    programmatic_edit: bool,
    /// サブフォルダー補完（#2317）。補完を有効にした入口だけ `Some`。
    completion: Option<DialogCompletion>,
    /// 単体リネームの補助（#2676）。開いた時点の名前（`Alt+F/W/E` の貼り付け元）。
    /// [`FileOperationDialog::show_rename`] だけが `Some` にし、そのときだけ「補助」ボタンと
    /// `Alt` キーが効く——複製名・タブ名・宛先などの入力には出さない。
    rename_assist: Option<String>,
    /// 開いてからまだ入力欄が編集されていないか（#2676）。真の間だけ、全選択への挿入を
    /// 「語幹の末尾へ」と読む（[`insertion_range`]）。打鍵と補助の適用で落ちる。
    assist_pristine: bool,
}

/// 確定（OK / Enter / Shift+Enter）を受け付けてよいか（#1871）。
///
/// `require_name` が偽なら常に受け付ける——空を弾くのは新規フォルダー作成だけで、
/// リネームや展開先は従来どおり呼び出し側が扱う。
fn accepts_confirmation(require_name: bool, name: &str) -> bool {
    !require_name || !name.is_empty()
}

impl DialogState {
    unsafe fn get_state_ptr(window: HWND) -> *const RefCell<DialogState> {
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<DialogState> }
    }

    fn get_edit_text(edit_handle: HWND) -> String {
        unsafe {
            let len = GetWindowTextLengthW(edit_handle);
            let mut buffer = vec![0u16; (len + 1) as usize];
            let _ = GetWindowTextW(edit_handle, &mut buffer);
            String::from_utf16_lossy(&buffer[..len as usize])
        }
    }

    fn set_edit_text(edit_handle: HWND, text: &str) {
        let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));
            let len = text.encode_utf16().count();
            let _ = SendMessageW(
                edit_handle,
                EM_SETSEL,
                Some(WPARAM(len)),
                Some(LPARAM(len as isize)),
            );
        }
    }

    /// 入力欄をプログラムで書き換える（履歴・登録フォルダーの循環、`Esc` の復元）。
    ///
    /// 借用を外してから書くので `EN_CHANGE` は `on_message` まで届く（OK の有効・無効を
    /// 合わせるため）。打鍵とは見なさないよう、書いている間だけ `programmatic_edit` を立てる。
    fn write_edit_programmatically(cell: &RefCell<DialogState>, text: &str) {
        let edit_handle = {
            let mut state = cell.borrow_mut();
            state.programmatic_edit = true;
            state.edit_handle
        };
        Self::set_edit_text(edit_handle, text);
        cell.borrow_mut().programmatic_edit = false;
    }

    /// 補完の効果を画面と主窓へ写す（#2317）。
    ///
    /// `self` を借りたまま書くので、`SetText` の書き換えの `EN_CHANGE` は `dialog_wnd_proc` の
    /// `try_borrow_mut` で弾かれて `on_message` に届かない（打鍵として補完へ戻らない）。その
    /// `EN_CHANGE` が担うはずの 2 つ——循環のモードを抜けることと OK の有効・無効——はここで行う。
    fn apply_completion(&mut self, window: HWND, effects: Vec<CompletionEffect>) {
        let (edit_handle, font) = (self.edit_handle, self.h_font);
        let Some(completion) = self.completion.as_mut() else {
            return;
        };
        let mut wrote = false;
        for effect in effects {
            match effect {
                CompletionEffect::SetText(text) => {
                    Self::set_edit_text(edit_handle, &text);
                    self.mode.after_edit(EditSource::Completion);
                    wrote = true;
                }
                CompletionEffect::Show { items, selected } => {
                    if let Some(popup) = completion.popup.as_mut() {
                        popup.show(&items, selected, font);
                    }
                }
                CompletionEffect::Select(index) => {
                    if let Some(popup) = completion.popup.as_ref() {
                        popup.select(index);
                    }
                }
                CompletionEffect::Hide => {
                    if let Some(popup) = completion.popup.as_ref() {
                        popup.hide();
                    }
                }
                // 主窓へは同期で送る。主窓の受け側は列挙を投げるだけで、このダイアログへは
                // 送り返さない（結果は後で `TreeExpandComplete` から届く）。
                CompletionEffect::Request(parent_text) => {
                    send_app_message(
                        completion.main,
                        AppMessage::DialogPathCompletion(DialogPathCompletionRequest::Start {
                            dialog: window,
                            parent_text,
                            location_aliases: completion.session.location_aliases(),
                        }),
                    );
                }
                CompletionEffect::Cancel => {
                    send_app_message(
                        completion.main,
                        AppMessage::DialogPathCompletion(DialogPathCompletionRequest::Cancel {
                            dialog: window,
                        }),
                    );
                }
            }
        }
        if wrote {
            self.sync_ok_enabled(window);
        }
    }

    /// 補助 1 回を入力欄へ当てる（#2676）。リネームの入口でなければ何もしない。
    ///
    /// `EM_REPLACESEL`（WPARAM = TRUE）で書くので `Ctrl+Z` で戻せる。呼び出し側は `self` を
    /// 借りたままなので、書き換えの `EN_CHANGE` は `dialog_wnd_proc` の借用に弾かれて
    /// `on_message` へ届かない。そこが担う「循環のモードを抜ける」をここで行う——抜けないと、
    /// 履歴を循環中に整形したとき、確定が整形後の文字列ではなく履歴の項目を返す。
    fn apply_assist(&mut self, window: HWND, action: AssistAction) {
        let Some(original) = self.rename_assist.as_deref() else {
            return;
        };
        let edit = self.edit_handle;
        let text = Self::get_edit_text(edit);
        let (mut start, mut end) = (0u32, 0u32);
        unsafe {
            let _ = SendMessageW(
                edit,
                EM_GETSEL,
                Some(WPARAM(&mut start as *mut u32 as usize)),
                Some(LPARAM(&mut end as *mut u32 as isize)),
            );
        }
        let plan = plan_assist(
            action,
            &text,
            (start as usize, end as usize),
            self.assist_pristine,
            original,
            &chrono::Local::now(),
        );
        if let Some(plan) = plan {
            let wide: Vec<u16> = plan.text.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    edit,
                    EM_SETSEL,
                    Some(WPARAM(plan.range.0)),
                    Some(LPARAM(plan.range.1 as isize)),
                );
                let _ = SendMessageW(
                    edit,
                    EM_REPLACESEL,
                    Some(WPARAM(1)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
                if let Some(caret) = plan.caret {
                    let _ = SendMessageW(
                        edit,
                        EM_SETSEL,
                        Some(WPARAM(caret)),
                        Some(LPARAM(caret as isize)),
                    );
                }
            }
            self.mode.after_edit(EditSource::User);
            self.assist_pristine = false;
            self.sync_ok_enabled(window);
        }
        unsafe {
            let _ = SetFocus(Some(edit));
        }
    }

    /// 「補助」ボタンの直下にメニューを出し、選ばれた補助を返す（#2676）。
    fn pick_assist(window: HWND) -> Option<AssistAction> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for (index, entry) in AssistAction::MENU.iter().enumerate() {
                let Some(action) = entry else {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    continue;
                };
                let label = crate::infrastructure::i18n::tr(action.label_key());
                let text = match action.alt_key() {
                    Some(key) => format!("{label}\tAlt+{}", key as char),
                    None => label,
                };
                let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    ID_ASSIST_MENU_FIRST + index,
                    PCWSTR(wide.as_ptr()),
                );
            }
            let mut rect = RECT::default();
            if let Ok(button) = GetDlgItem(Some(window), ID_RENAME_ASSIST) {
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
            AssistAction::from_menu_id(usize::try_from(chosen.0).ok()?)
        }
    }

    /// 候補が開いているか（#2317）。`↑` / `↓` / `Tab` / `Esc` の意味が変わる条件。
    fn completion_open(&self) -> bool {
        self.completion
            .as_ref()
            .is_some_and(|completion| completion.session.is_open())
    }

    /// 候補を閉じる（フォーカス喪失・ダイアログの移動や非活性化）。取得済みの一覧は残す。
    fn dismiss_completion(&mut self, window: HWND) {
        if let Some(effects) = self
            .completion
            .as_mut()
            .and_then(|completion| completion.session.dismiss())
        {
            self.apply_completion(window, effects);
        }
    }

    /// 候補が開いている間のキー（#2317）。消費したら `true`。
    ///
    /// `↑` / `↓` は候補の選択、`Tab`（`Shift` なし）は確定して次の階層へ、`Esc` は候補だけを
    /// 閉じる。閉じていれば何もせず `false`（従来の履歴・登録フォルダーの循環、フォーカス巡回、
    /// ダイアログの取り消しへ）。
    fn on_completion_key(&mut self, window: HWND, vk: u16) -> bool {
        let text = Self::get_edit_text(self.edit_handle);
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let Some(completion) = self.completion.as_mut() else {
            return false;
        };
        let effects = match vk {
            v if v == VK_DOWN.0 => completion.session.move_selection(true),
            v if v == VK_UP.0 => completion.session.move_selection(false),
            v if v == VK_TAB.0 && !shift => completion.session.accept(&text),
            v if v == VK_ESCAPE.0 => completion.session.dismiss(),
            _ => None,
        };
        let Some(effects) = effects else {
            return false;
        };
        self.apply_completion(window, effects);
        true
    }

    unsafe extern "system" fn edit_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let parent_hwnd =
            unsafe { HWND(GetWindowLongPtrW(window, GWLP_USERDATA) as *mut std::ffi::c_void) };
        let state_ptr = unsafe { Self::get_state_ptr(parent_hwnd) };
        if state_ptr.is_null() {
            unsafe {
                return DefWindowProcW(window, message, wparam, lparam);
            }
        }

        let old_proc = unsafe { GetPropW(window, w!("old_proc")).0 as isize };
        let call_old = |message: u32, wparam: WPARAM, lparam: LPARAM| unsafe {
            CallWindowProcW(
                Some(std::mem::transmute::<
                    isize,
                    unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                >(old_proc)),
                window,
                message,
                wparam,
                lparam,
            )
        };

        // 候補が開いている間だけ `Tab` と `Esc` を入力欄が受け取る（#2317）。モーダルループの
        // `IsDialogMessageW` はこれらを入力欄へ配らずに処理する（`Tab` はフォーカス巡回、`Esc` は
        // `IDCANCEL`）ので、`WM_KEYDOWN` の分岐だけを書いても一度も通らない（#1410 と同型）。
        if message == WM_GETDLGCODE {
            let code = call_old(message, wparam, lparam);
            let msg = lparam.0 as *const MSG;
            let wants = !msg.is_null() && {
                let msg = unsafe { &*msg };
                let vk = msg.wParam.0 as u16;
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                msg.message == WM_KEYDOWN
                    && ((vk == VK_TAB.0 && !shift) || vk == VK_ESCAPE.0)
                    && unsafe { (*state_ptr).try_borrow() }
                        .is_ok_and(|state| state.completion_open())
            };
            return if wants {
                LRESULT(code.0 | DLGC_WANTMESSAGE as isize)
            } else {
                code
            };
        }

        // 新規フォルダー作成（#1365）: 複数行の貼り付けを `" | "` 区切りの 1 行へ畳んで入れる。
        // 1 行の入力欄は既定の貼り付けで改行以降を落とす／記号として入れるので、行ごとに
        // フォルダーを作る「改行区切りのリストを貼る」使い方が成り立たない。改行を含まない
        // テキストは既定の貼り付けに任せる（選択範囲の置き換え・取り消しの挙動を変えない）。
        if message == WM_PASTE
            && unsafe { (*state_ptr).try_borrow() }.is_ok_and(|state| state.join_pasted_lines)
            && let Some(text) =
                crate::presentation::itemviews::clipboard::get_clipboard_text(window)
            && crate::domain::bulk_dir_spec::contains_line_break(&text)
        {
            let joined = crate::domain::bulk_dir_spec::join_pasted_lines(&text);
            let wide: Vec<u16> = joined.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                // wParam = TRUE: 取り消し（Ctrl+Z）で貼り付け前へ戻せるようにする。
                let _ = SendMessageW(
                    window,
                    EM_REPLACESEL,
                    Some(WPARAM(1)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
            return LRESULT(0);
        }

        if message == WM_KILLFOCUS
            && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
        {
            state.dismiss_completion(parent_hwnd);
        }

        // 単体リネームの `Alt+F/W/E`（#2676）: 開いた時点の名前の全体 / 語幹 / 拡張子を貼る。
        // `Alt` + 英字は `WM_SYSKEYDOWN` で入力欄へ届く（ビット 29 が `Alt` 押下）。対になる
        // `WM_SYSCHAR` はキューに残っていて、放置するとニーモニック不一致で警告音が鳴るので捨てる。
        if message == WM_SYSKEYDOWN
            && lparam.0 & (1 << 29) != 0
            && unsafe { GetKeyState(VK_CONTROL.0 as i32) } >= 0
            && let Some(action) = AssistAction::from_alt_key(wparam.0 as u16)
            && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
            && state.rename_assist.is_some()
        {
            state.apply_assist(parent_hwnd, action);
            drop(state);
            let mut pending = MSG::default();
            unsafe {
                let _ = PeekMessageW(
                    &mut pending,
                    Some(window),
                    WM_SYSCHAR,
                    WM_SYSCHAR,
                    PM_REMOVE,
                );
            }
            return LRESULT(0);
        }

        if message == WM_KEYDOWN {
            let vk = wparam.0 as u16;

            if [VK_UP.0, VK_DOWN.0, VK_TAB.0, VK_ESCAPE.0].contains(&vk)
                && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
                && state.on_completion_key(parent_hwnd, vk)
            {
                drop(state);
                if vk == VK_TAB.0 || vk == VK_ESCAPE.0 {
                    // 対になる `WM_CHAR`（`\t` / ESC）は用済み。入力欄へ届くと警告音が鳴る。
                    let mut pending = MSG::default();
                    unsafe {
                        let _ =
                            PeekMessageW(&mut pending, Some(window), WM_CHAR, WM_CHAR, PM_REMOVE);
                    }
                }
                return LRESULT(0);
            }

            if vk == VK_RETURN.0 {
                unsafe {
                    let _ = SendMessageW(
                        parent_hwnd,
                        WM_COMMAND,
                        Some(WPARAM(crate::presentation::constants::id::ID_OK as usize)),
                        Some(LPARAM(0)),
                    );
                }
                return LRESULT(0);
            }

            if vk == VK_ESCAPE.0
                && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
            {
                let saved = match &state.mode {
                    DialogMode::Normal => None,
                    DialogMode::History { saved_text, .. } => Some(saved_text.clone()),
                    DialogMode::RegisteredFolder { saved_text, .. } => Some(saved_text.clone()),
                };
                if let Some(text) = saved {
                    state.mode = DialogMode::Normal;
                    drop(state);
                    Self::write_edit_programmatically(unsafe { &*state_ptr }, &text);
                    return LRESULT(0);
                }
            }

            if (vk == VK_UP.0 || vk == VK_DOWN.0)
                && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
            {
                let edit_handle = state.edit_handle;

                match &state.mode {
                    DialogMode::Normal => {
                        if vk == VK_UP.0 {
                            // 履歴モードへ遷移
                            if state.history.is_empty() {
                                return LRESULT(0);
                            }
                            let saved_text = Self::get_edit_text(edit_handle);
                            let first = state.history[0].clone();
                            let first_display = VirtualPath::from_string(&first).address_bar_path();
                            state.mode = DialogMode::History {
                                cursor: 0,
                                saved_text,
                            };
                            drop(state);
                            Self::write_edit_programmatically(
                                unsafe { &*state_ptr },
                                &first_display,
                            );
                        } else {
                            // 登録フォルダーモードへ遷移
                            let folders = state.registered_folder_manager.get();
                            if folders.is_empty() {
                                return LRESULT(0);
                            }
                            let saved_text = Self::get_edit_text(edit_handle);
                            let first = folders[0].path.clone();
                            let first_display = VirtualPath::from_string(&first).address_bar_path();
                            state.mode = DialogMode::RegisteredFolder {
                                cursor: 0,
                                saved_text,
                            };
                            drop(state);
                            Self::write_edit_programmatically(
                                unsafe { &*state_ptr },
                                &first_display,
                            );
                        }
                    }

                    DialogMode::History { cursor, saved_text } => {
                        let cursor = *cursor;
                        let saved_text = saved_text.clone();
                        let history_len = state.history.len();

                        if vk == VK_UP.0 {
                            // 古い履歴へ（末尾で停止）
                            if cursor + 1 < history_len {
                                let new_cursor = cursor + 1;
                                let path = state.history[new_cursor].clone();
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::History {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::write_edit_programmatically(unsafe { &*state_ptr }, &display);
                            }
                        } else {
                            // 新しい履歴へ、または Normal に戻る
                            if cursor == 0 {
                                state.mode = DialogMode::Normal;
                                drop(state);
                                Self::write_edit_programmatically(
                                    unsafe { &*state_ptr },
                                    &saved_text,
                                );
                            } else {
                                let new_cursor = cursor - 1;
                                let path = state.history[new_cursor].clone();
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::History {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::write_edit_programmatically(unsafe { &*state_ptr }, &display);
                            }
                        }
                    }

                    DialogMode::RegisteredFolder { cursor, saved_text } => {
                        let cursor = *cursor;
                        let saved_text = saved_text.clone();
                        let folders = state.registered_folder_manager.get();

                        if vk == VK_DOWN.0 {
                            // 次の登録フォルダーへ（末尾で停止）
                            if cursor + 1 < folders.len() {
                                let new_cursor = cursor + 1;
                                let path = folders[new_cursor].path.clone();
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::RegisteredFolder {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::write_edit_programmatically(unsafe { &*state_ptr }, &display);
                            }
                        } else {
                            // 前の登録フォルダーへ、または Normal に戻る
                            if cursor == 0 {
                                state.mode = DialogMode::Normal;
                                drop(state);
                                Self::write_edit_programmatically(
                                    unsafe { &*state_ptr },
                                    &saved_text,
                                );
                            } else {
                                let new_cursor = cursor - 1;
                                let path = folders[new_cursor].path.clone();
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::RegisteredFolder {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::write_edit_programmatically(unsafe { &*state_ptr }, &display);
                            }
                        }
                    }
                }

                return LRESULT(0);
            }
        }

        call_old(message, wparam, lparam)
    }

    /// 任意行の本体コントロールの矩形（実 DPI）。作成時も DPI 変更時も**同じ式**を通す。
    ///
    /// ラベルを持たない行（チェックボックス）はラベル列ぶんまで左へ広がる——文字を自分で
    /// 描くので、ラベル列を空けたままだと 64 論理 px ぶん右へずれた行に見える。
    fn extra_control_rect(index: usize, shape: &ExtraShape, dpi: u32) -> (i32, i32, i32, i32) {
        let s = |v: i32| v * dpi as i32 / 96;
        let x = if shape.has_label() {
            s(DIALOG_MARGIN_X) + s(EXTRA_LABEL_W) + s(EXTRA_LABEL_GAP)
        } else {
            s(DIALOG_MARGIN_X)
        };
        (
            x,
            s(extra_row_y_96(index)),
            s(DIALOG_WIDTH) - s(DIALOG_MARGIN_X) - x,
            s(shape.create_h()),
        )
    }

    /// 任意行のラベルの矩形（実 DPI）。
    fn extra_label_rect(index: usize, dpi: u32) -> (i32, i32, i32, i32) {
        let s = |v: i32| v * dpi as i32 / 96;
        (
            s(DIALOG_MARGIN_X),
            // ラベルは 1 行ぶん下げて本体の文字位置と目線を合わせる。
            s(extra_row_y_96(index)) + s(4),
            s(EXTRA_LABEL_W),
            s(EXTRA_CONTROL_H),
        )
    }

    /// `index` 行目を作る。ラベル（持つ行だけ）と本体の HWND を返す。
    unsafe fn create_extra_row(
        window: HWND,
        h_font: HFONT,
        dpi: u32,
        index: usize,
        kind: &ExtraRowKind,
    ) -> anyhow::Result<ExtraRowHandles> {
        let shape = kind.shape();
        let text = crate::infrastructure::i18n::tr(kind.text_key());
        let label = if shape.has_label() {
            let (label_x, label_y, label_w, label_h) = Self::extra_label_rect(index, dpi);
            Some(
                ControlBuilder::new(window, dpi)
                    .class(windows::core::w!("STATIC"))
                    .text(&text)
                    .style(WS_CHILD | WS_VISIBLE)
                    .rect_raw(label_x, label_y, label_w, label_h)
                    .id(id_extra_label(index))
                    .build()?,
            )
        } else {
            None
        };

        let (x, y, w, h) = Self::extra_control_rect(index, &shape, dpi);
        let mut builder = ControlBuilder::new(window, dpi)
            .rect_raw(x, y, w, h)
            .id(id_extra_control(index));
        builder = match &shape {
            // 編集可能（`CBS_DROPDOWN`）にするのはサイズ行だけ。形式は候補以外を受け付けない。
            ExtraShape::Combo { editable } => {
                let combo_kind = if *editable {
                    CBS_DROPDOWN
                } else {
                    CBS_DROPDOWNLIST
                };
                builder
                    .class(windows::core::w!("COMBOBOX"))
                    .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(combo_kind as u32))
            }
            // `ES_AUTOHSCROLL` が無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（#985）。
            // パスワードも名前も表示幅より長くなりうるため必須。
            ExtraShape::Edit { password, numeric } => {
                let mut style = WS_CHILD
                    | WS_VISIBLE
                    | WINDOW_STYLE(windows::Win32::UI::WindowsAndMessaging::ES_AUTOHSCROLL as u32);
                if *password {
                    style |= WINDOW_STYLE(ES_PASSWORD as u32);
                }
                // 数字以外の打鍵を EDIT 自身が拒む（貼り付けは通るので、値の検証は呼び出し側）。
                if *numeric {
                    style |=
                        WINDOW_STYLE(windows::Win32::UI::WindowsAndMessaging::ES_NUMBER as u32);
                }
                builder
                    .class(windows::core::w!("EDIT"))
                    .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                    .style(style)
            }
            // 文字はボタン自身が持つ（左のラベルは作らない）。`WS_TABSTOP` はクラス由来で
            // 付く（#1682）ので、ここでは指定しない。
            ExtraShape::Checkbox => builder
                .class(windows::core::w!("BUTTON"))
                .text(&text)
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32)),
        };
        let control = builder.build()?;

        unsafe {
            for h in label.into_iter().chain(std::iter::once(control)) {
                let _ = SendMessageW(
                    h,
                    WM_SETFONT,
                    Some(WPARAM(h_font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }

            for item in kind.items() {
                let text: Vec<u16> = item.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = SendMessageW(
                    control,
                    CB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(text.as_ptr() as isize)),
                );
            }
            if let Some(index) = kind.initial_index() {
                let _ = SendMessageW(control, CB_SETCURSEL, Some(WPARAM(index)), Some(LPARAM(0)));
            }
            // 文字列で初期化する種別（編集可能コンボ・パスワード）は候補の選択を使わない
            // （候補に無い値も初期値にできる＝手で打った任意サイズをそのまま出せる）。
            // `set_edit_text` を使わないのは、あちらが続けて送る `EM_SETSEL` が EDIT 専用で
            // COMBOBOX には効かないため（無視されるだけだが、効かないメッセージを送る形を残さない）。
            if let Some(text) = kind.initial_text() {
                let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = SetWindowTextW(control, PCWSTR(wide.as_ptr()));
            }
            if let Some(checked) = kind.initial_check() {
                Self::set_checked(control, checked);
            }
        }

        Ok((label, control))
    }

    /// 形式行が現在指している形式。形式行を持たないダイアログでは `None`。
    fn current_format(&self) -> Option<ArchiveFormat> {
        self.extra_rows.iter().find_map(|row| match row.kind {
            ExtraRowKind::Format(format) => Some(format),
            _ => None,
        })
    }

    /// パスワード行の可否を、いま選ばれている形式に合わせる（#1650）。
    ///
    /// 行を出し入れせず**無効化**で表すのは、出し入れするとダイアログの高さと下の行の位置が
    /// 形式を変えるたびに動くため。グレーアウトなら「この形式では使えない」ことが見えたまま
    /// レイアウトが静止する。
    ///
    /// **無効にするときは中身も消す。** 無効な `EDIT` は打ち直せないので、鍵を残したまま
    /// tar 系へ切り替えると、確定時の拒否（[`CompressOptions::new`]）に当たったあと
    /// 「パスワードを消す」も「対応形式を選ぶ」もその場でできない行き止まりになる
    /// （消すにはいったん形式を戻すしかない）。消しておけば tar 系はそのまま鍵なしで通り、
    /// 拒否が残るのは**欄が有効なまま名前欄へ tar の拡張子を打った**経路だけになる。
    ///
    /// 形式行を持たないダイアログ（分割・リネーム）では何もしない——パスワード行も無いので、
    /// 走査は空振りに終わる。
    ///
    /// [`CompressOptions::new`]: crate::domain::archive_format::CompressOptions::new
    fn sync_password_row_enabled(&mut self) {
        let Some(format) = self.current_format() else {
            return;
        };
        let enabled = format.supports_password();
        for row in self.extra_rows.iter_mut() {
            let ExtraRowKind::Password(text) = &mut row.kind else {
                continue;
            };
            unsafe {
                let _ = EnableWindow(row.control, enabled);
            }
            if !enabled {
                // 控えの `text` は確定時にしか読み直さないので、**空かどうかで判断しない**。
                // 打鍵はコントロール側にしか無く、控えが空でも欄には残っていることがある。
                text.clear();
                unsafe {
                    let _ = SetWindowTextW(row.control, w!(""));
                }
            }
        }
    }

    /// チェックボックスが今チェックされているか（#1412）。
    fn is_checked(control: HWND) -> bool {
        let state = unsafe { SendMessageW(control, BM_GETCHECK, None, None) };
        state.0 as usize == BST_CHECKED
    }

    /// チェックボックスのチェック状態を設定する（#1412）。
    fn set_checked(control: HWND, checked: bool) {
        let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
        unsafe {
            let _ = SendMessageW(control, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
        }
    }

    /// コンボの現在選択の位置。選択が無い（`CB_ERR` = -1）ときは `None`。
    fn selected_index(combo: HWND) -> Option<usize> {
        let index = unsafe { SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))) };
        usize::try_from(index.0).ok()
    }

    /// コンボの現在選択から形式を引く。選択が無い（`CB_ERR`）ときは `None`。
    fn selected_format(combo: HWND) -> Option<ArchiveFormat> {
        Self::selected_index(combo).and_then(|i| ArchiveFormat::ALL.get(i).copied())
    }

    /// 圧縮レベル行の候補を、いま選ばれている形式に合わせて入れ替える（#1454）。
    ///
    /// 形式によって選べる段階が違う（[`ArchiveFormat::compression_levels`]）ので、
    /// パスワード行のように有効・無効を切り替えるだけでは足りない——`.tar.gz` に
    /// 「無圧縮」が並んだままだと、選べてしまう。中身ごと差し替える。
    ///
    /// **選択はできるだけ保つ**（[`ArchiveFormat::nearest_level`]）。ZIP で「最高圧縮」に
    /// してから `.tar.xz` へ移ったとき、毎回「標準」へ戻されるのでは選び直しになる。
    /// 候補から外れたレベル（`.tar.gz` の「無圧縮」）は寄せた先が控えにも入る——
    /// このダイアログは見えているものをそのまま返す約束なので、控えだけ元の値を覚える形は
    /// 採らない。
    ///
    /// 圧縮を持たない TAR では候補が空になり、欄は無効化される。控えのレベルはそのまま残る
    /// ので、形式を戻せば元の選択が戻る。
    fn sync_level_row(&mut self) {
        let Some(format) = self.current_format() else {
            return;
        };
        for row in self.extra_rows.iter_mut() {
            let ExtraRowKind::Level { selected, choices } = &mut row.kind else {
                continue;
            };
            let (levels, kept) = level_row_state(format, *selected);
            if let Some(level) = kept {
                *selected = level;
            }
            unsafe {
                let _ = EnableWindow(row.control, !levels.is_empty());
            }
            if choices.as_slice() == levels {
                continue;
            }
            *choices = levels.to_vec();

            unsafe {
                let _ = SendMessageW(row.control, CB_RESETCONTENT, None, None);
            }
            for level in levels {
                let text: Vec<u16> = crate::infrastructure::i18n::tr(level.label_key())
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                unsafe {
                    let _ = SendMessageW(
                        row.control,
                        CB_ADDSTRING,
                        Some(WPARAM(0)),
                        Some(LPARAM(text.as_ptr() as isize)),
                    );
                }
            }
            if let Some(index) = kept.and_then(|level| levels.iter().position(|l| *l == level)) {
                unsafe {
                    let _ = SendMessageW(
                        row.control,
                        CB_SETCURSEL,
                        Some(WPARAM(index)),
                        Some(LPARAM(0)),
                    );
                }
            }
        }
    }

    /// 名前欄の中身に合わせて OK ボタンの有効・無効を合わせる（#1871）。
    ///
    /// **これは見え方であって関門ではない。** 実際に確定を止めるのは `on_command` の
    /// `ID_OK` 分岐（[`accepts_confirmation`]）で、こちらはボタンだけを見て「なぜ Enter が
    /// 効かないのか」が分かるようにするためのもの。`require_name` が偽のダイアログでは何も
    /// しない。
    fn sync_ok_enabled(&self, window: HWND) {
        if !self.require_name {
            return;
        }
        let name = Self::get_edit_text(self.edit_handle);
        unsafe {
            if let Ok(ok_btn) = GetDlgItem(Some(window), crate::presentation::constants::id::ID_OK)
            {
                let _ = EnableWindow(ok_btn, accepts_confirmation(self.require_name, &name));
            }
        }
    }

    /// 「補助」ボタンの矩形（実 DPI, #2676）。作成時も DPI 変更時も同じ式を通す。
    /// 縦位置と大きさは OK / Cancel と揃え、左端は入力欄と揃える。
    fn assist_button_rect(rows: usize, dpi: u32) -> (i32, i32, i32, i32) {
        let s = |v: i32| v * dpi as i32 / 96;
        (
            s(DIALOG_MARGIN_X),
            s(button_y_96(rows)),
            s(crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH),
            s(BUTTON_HEIGHT),
        )
    }

    unsafe fn create_controls(
        window: HWND,
        h_font: HFONT,
        dpi: u32,
        extra: &[ExtraRowKind],
        rename_assist: bool,
    ) -> anyhow::Result<(HWND, Vec<ExtraRowHandles>)> {
        let s = |v: i32| v * dpi as i32 / 96;

        // Edit Box（幅は DIALOG_WIDTH - DIALOG_MARGIN_X * 2 を個別スケールで計算）
        let edit_w = s(DIALOG_WIDTH) - s(DIALOG_MARGIN_X) * 2;
        // Tab 巡回から外れると、いったん他のコントロールへ移ったあとキーボードでここへ
        // 戻れない（形式コンボ #866 を足して初めて「戻る」操作が要るようになった）。
        // `WS_TABSTOP` は `ControlBuilder` がクラスから付ける（#1682）。
        let edit_h = ControlBuilder::new(window, dpi)
            .class(windows::core::w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WINDOW_STYLE(windows::Win32::UI::WindowsAndMessaging::ES_AUTOHSCROLL as u32),
            )
            .rect_raw(s(DIALOG_MARGIN_X), s(EDIT_Y), edit_w, s(EDIT_H))
            .build()?;

        unsafe {
            let _ = SendMessageW(
                edit_h,
                WM_SETFONT,
                Some(WPARAM(h_font.0 as usize)),
                Some(LPARAM(1)),
            );
        }

        // 行は宣言順に作る。Tab 巡回は生成順（Z オーダー）に従うので、名前欄 → 各行 →
        // OK/Cancel の順に回る。
        let mut extra_handles = Vec::with_capacity(extra.len());
        for (index, kind) in extra.iter().enumerate() {
            extra_handles
                .push(unsafe { Self::create_extra_row(window, h_font, dpi, index, kind)? });
        }

        use crate::presentation::constants::id;

        let button_y = s(button_y_96(extra.len()));
        // 単体リネームの「補助」（#2676）はボタン帯の左端。行を足さないので高さは変わらない。
        // OK / Cancel より先に作るので、Tab 巡回は 入力欄 → 補助 → OK → Cancel。
        if rename_assist {
            let (x, y, w, h) = Self::assist_button_rect(extra.len(), dpi);
            let button = ControlBuilder::new(window, dpi)
                .class(windows::core::w!("BUTTON"))
                .text(&crate::fl!("op-rename-assist-button"))
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(x, y, w, h)
                .id(ID_RENAME_ASSIST)
                .build()?;
            unsafe {
                let _ = SendMessageW(
                    button,
                    WM_SETFONT,
                    Some(WPARAM(h_font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }

        // OK/Cancel Buttons（右揃え）
        let x_positions = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH), 2, dpi);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_positions[0],
            button_y,
            x_positions[1],
            button_y,
            h_font,
            dpi,
        )?;

        DialogHelper::apply_font_to_controls(window, &[id::ID_OK, id::ID_CANCEL], h_font);
        Ok((edit_h, extra_handles))
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (h_font, initial_input, dpi) = (self.h_font, self.initial_input.clone(), self.dpi);
        let initial_extra: Vec<ExtraRowKind> =
            self.extra_rows.iter().map(|r| r.kind.clone()).collect();

        let controls_res = unsafe {
            Self::create_controls(
                window,
                h_font,
                dpi,
                &initial_extra,
                self.rename_assist.is_some(),
            )
        };
        let (edit_h, extra_handles) = match controls_res {
            Ok(v) => v,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                return LRESULT(-1);
            }
        };

        for (row, (label, control)) in self.extra_rows.iter_mut().zip(extra_handles) {
            row.label = label;
            row.control = control;
        }
        // 形式に依存する行（パスワード・圧縮レベル）を初期選択に合わせておく。
        self.sync_password_row_enabled();
        self.sync_level_row();

        self.window = window;
        self.edit_handle = edit_h;
        // 一括作成（#1365）はフォルダー構造のコピーを丸ごと貼り付ける。入力欄の既定の上限
        // （約 3 万字）は打鍵と同じく `EM_REPLACESEL` にも掛かり、超えた分を**名前の途中で**
        // 黙って落とす——切れた末尾の項目が別名のフォルダーとして作られる。0 で上限を外す。
        if self.join_pasted_lines {
            unsafe {
                let _ = SendMessageW(edit_h, EM_SETLIMITTEXT, Some(WPARAM(0)), Some(LPARAM(0)));
            }
        }
        if let Some(completion) = self.completion.as_mut() {
            completion.popup = Some(CandidatePopup::new(window, edit_h));
        }

        // Subclass Edit control
        let old_proc = unsafe {
            SetWindowLongPtrW(
                edit_h,
                GWLP_WNDPROC,
                Self::edit_subclass_proc as *const () as usize as isize,
            )
        };
        self.edit_old_proc = Some(old_proc);
        unsafe {
            let _ = SetPropW(
                edit_h,
                w!("old_proc"),
                Some(windows::Win32::Foundation::HANDLE(old_proc as *mut _)),
            );
            SetWindowLongPtrW(edit_h, GWLP_USERDATA, window.0 as isize);
        }

        let edit_handle = edit_h;

        let text_wide: Vec<u16> = initial_input
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));
            let _ = SendMessageW(edit_handle, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        // 初期フォーカスは名前の行があればそちら（#1473。利用者が変えたいのは名前のほう）、
        // 無ければ従来どおり入力欄。どちらも全選択にしておき、打ち始めれば置き換わる。
        let focus_target = initial_focus_row(self.extra_rows.iter().map(|r| &r.kind))
            .map(|index| self.extra_rows[index].control)
            .unwrap_or(edit_handle);
        unsafe {
            if focus_target != edit_handle {
                let _ = SendMessageW(focus_target, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
            let _ = SetFocus(Some(focus_target));
        }
        // 新規フォルダー作成は初期値が空なので、開いた時点で OK は無効から始まる（#1871）。
        self.sync_ok_enabled(window);

        LRESULT(0)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let s = |v: i32| v * new_dpi as i32 / 96;

        unsafe {
            use crate::presentation::constants::id as const_id;

            // ダイアログ本体を推奨サイズ・位置へ移動
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
                    0x0004 | 0x0010, // SWP_NOZORDER | SWP_NOACTIVATE
                ),
            );

            // フォントを新 DPI サイズで再生成して全コントロールへ適用
            if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
                if let Some(old) = self.owned_font.take() {
                    let _ = DeleteObject(old.into());
                }
                self.owned_font = Some(new_font);
                self.h_font = new_font;
                DialogHelper::apply_font_to_controls(
                    window,
                    &[const_id::ID_OK, const_id::ID_CANCEL, ID_RENAME_ASSIST],
                    new_font,
                );
                // EditBox にもフォントを適用する
                let _ = SendMessageW(
                    self.edit_handle,
                    WM_SETFONT,
                    Some(WPARAM(new_font.0 as usize)),
                    Some(LPARAM(1)),
                );
                // 任意行はコントロール ID で引ける（`apply_font_to_controls` に任せる）。
                let extra_ids: Vec<i32> = (0..self.extra_rows.len())
                    .flat_map(|i| [id_extra_label(i), id_extra_control(i)])
                    .collect();
                DialogHelper::apply_font_to_controls(window, &extra_ids, new_font);
            }

            // EditBox を再配置（GWLP_USERDATA には親 HWND が格納されているので触らない）
            let _ = MoveWindow(
                self.edit_handle,
                s(DIALOG_MARGIN_X),
                s(EDIT_Y),
                s(DIALOG_WIDTH) - s(DIALOG_MARGIN_X) * 2,
                s(EDIT_H),
                true,
            );

            // 任意行を再配置（作成時と**同じ式**で組み立てる。位置の決め方が 2 か所に割れると
            // 片方だけ直したときに DPI を跨いだ瞬間だけずれる）
            for (index, row) in self.extra_rows.iter().enumerate() {
                if let Some(label) = row.label {
                    let (lx, ly, lw, lh) = Self::extra_label_rect(index, new_dpi);
                    let _ = MoveWindow(label, lx, ly, lw, lh, true);
                }
                let (cx, cy, cw, ch) = Self::extra_control_rect(index, &row.kind.shape(), new_dpi);
                let _ = MoveWindow(row.control, cx, cy, cw, ch, true);
            }

            // OK/Cancel ボタンを再配置
            let button_y = s(button_y_96(self.extra_rows.len()));
            let btn_w = new_dpi as i32; // dialog_helper::BUTTON_WIDTH (96) * new_dpi / 96
            let btn_h = s(BUTTON_HEIGHT);
            let x_positions = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH), 2, new_dpi);

            if let Ok(ok_btn) = GetDlgItem(Some(window), const_id::ID_OK) {
                let _ = MoveWindow(ok_btn, x_positions[0], button_y, btn_w, btn_h, true);
            }
            if let Ok(cancel_btn) = GetDlgItem(Some(window), const_id::ID_CANCEL) {
                let _ = MoveWindow(cancel_btn, x_positions[1], button_y, btn_w, btn_h, true);
            }
            if self.rename_assist.is_some()
                && let Ok(assist_btn) = GetDlgItem(Some(window), ID_RENAME_ASSIST)
            {
                let (x, y, w, h) = Self::assist_button_rect(self.extra_rows.len(), new_dpi);
                let _ = MoveWindow(assist_btn, x, y, w, h, true);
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

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        use crate::presentation::constants::id as const_id;

        if id == const_id::ID_OK {
            // Shift を押しながらの確定は「選択項目を移動する」行を立ててから確定する（#1412）。
            //
            // **判定はここ（確定の合流点）に置く。** 入力欄のサブクラスで `WM_KEYDOWN` の
            // `VK_RETURN` を見る形にすると実行時に一度も通らない——モーダルループの
            // `IsDialogMessageW` が Enter を先に処理して、`WM_KEYDOWN` を入力欄へ配らずに
            // `WM_COMMAND`(ID_OK) を投げるためである（#1410 と同型。単体テストは純粋関数だけを
            // 見ていたので両端から気付けなかった）。ここなら Enter・Shift+Enter・OK ボタンの
            // クリックがすべて通る。
            //
            // 行を持たないダイアログ（リネーム・圧縮・分割・展開先）では
            // [`move_selection_row`] が `None` を返すので、Shift の有無で結末は変わらない。
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            if shift
                && let Some(index) = move_selection_row(self.extra_rows.iter().map(|r| &r.kind))
            {
                Self::set_checked(self.extra_rows[index].control, true);
            }
            // 履歴/登録フォルダー循環中は nav_path（display_path 形式）を返す
            let result = match &self.mode {
                DialogMode::History { cursor, .. } => self
                    .history
                    .get(*cursor)
                    .cloned()
                    .unwrap_or_else(|| Self::get_edit_text(self.edit_handle)),
                DialogMode::RegisteredFolder { cursor, .. } => self
                    .registered_folder_manager
                    .get()
                    .get(*cursor)
                    .map(|f| f.path.clone())
                    .unwrap_or_else(|| Self::get_edit_text(self.edit_handle)),
                DialogMode::Normal => Self::get_edit_text(self.edit_handle),
            };
            // 名前が要るのに空なら**確定しない**（#1871）。判定をここへ置くのは Shift+Enter と
            // 同じ理由で、Enter・Shift+Enter・OK クリックが通る唯一の合流点だからである。
            // 素通しすると空文字が `WritableFileSystem::create_dir` まで届き、FS ごとに
            // ばらばらの落ち方（ローカルは打っていない名前で `AlreadyExists`、WebDAV は 405）に
            // なる。FS 側にも関門があるが、ここで閉じなければジョブもトーストも起きない。
            if !accepts_confirmation(self.require_name, &result) {
                unsafe {
                    let _ = SetFocus(Some(self.edit_handle));
                }
                return LRESULT(0);
            }
            // 各行から読み直す。`CBN_SELCHANGE` を取りこぼしても確定値がずれない。
            for row in self.extra_rows.iter_mut() {
                let control = row.control;
                row.kind.refresh_from(control);
            }
            self.result_path = Some(result);
            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            // Cancel
            self.result_path = None;
            DialogHelper::restore_parent_and_close(window);
        } else if id == ID_RENAME_ASSIST && self.rename_assist.is_some() {
            // 取り消したときも入力欄へ戻す（ボタンにフォーカスを残すと Enter が補助を開き直す）。
            match Self::pick_assist(window) {
                Some(action) => self.apply_assist(window, action),
                None => unsafe {
                    let _ = SetFocus(Some(self.edit_handle));
                },
            }
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        let s = |v: i32| v * self.dpi as i32 / 96;
        Some(s(button_area_top_96(self.extra_rows.len())))
    }

    /// 形式コンボの選択変更を拾う（#866）。
    ///
    /// **通知コードは `on_command` にも届く（#1946）が、ここは `on_message` に残す**——
    /// 名前欄には制御 id を振っておらず `LPARAM` に載る HWND でしか見分けられないため、
    /// id と通知コードしか受け取らない `on_command` では書けない。`CBN_SELCHANGE` 以外は
    /// `None` を返して通常の経路へ流す。
    ///
    /// **名前欄を書き換えるのは形式行だけ**。サイズ行（#868）で候補を選んでも出力名は
    /// 変わらない——サイズはパート名に現れないので、名前へ反映するものが無い。
    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match message {
            // 主窓からの列挙結果（#2317）。載せ物は送信側のスタックにあり、送信中だけ読める。
            WM_NF_PATH_COMPLETION_LISTING => {
                let listing = unsafe { &*(lparam.0 as *const DialogPathListing) };
                let text = Self::get_edit_text(self.edit_handle);
                // 取得中にフォーカスが入力欄を離れていたら候補は開かない（`on_listing` の約束）。
                let focused = unsafe { GetFocus() } == self.edit_handle;
                if let Some(completion) = self.completion.as_mut() {
                    let effects = completion.session.on_listing(
                        &listing.parent_text,
                        listing.names.clone(),
                        &text,
                        focused,
                    );
                    self.apply_completion(window, effects);
                }
                return Some(LRESULT(0));
            }
            // 候補の行のクリック（#2317）。フォーカスは入力欄に残っている。
            WM_NF_PATH_COMPLETION_PICK => {
                if let Some(effects) = self
                    .completion
                    .as_mut()
                    .and_then(|completion| completion.session.accept_index(wparam.0))
                {
                    self.apply_completion(window, effects);
                }
                return Some(LRESULT(0));
            }
            // 候補の窓は入力欄の位置へ置いたまま追従しないので、ダイアログが動いたら・
            // 非活性になったら閉じる。
            WM_MOVE => {
                self.dismiss_completion(window);
                return None;
            }
            WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                self.dismiss_completion(window);
                return None;
            }
            WM_COMMAND => {}
            _ => return None,
        }
        let notify = ((wparam.0 >> 16) & 0xFFFF) as u32;
        // 名前欄の編集を拾って OK の有効・無効を合わせる（#1871）。名前欄には制御 id を
        // 振っていないので、`LPARAM` に載る HWND で見分ける。`None` を返して通常の
        // `WM_COMMAND` 経路へも流す——ここで吸うと `ID_OK` 等が届かなくなる。
        if notify == EN_CHANGE && lparam.0 == self.edit_handle.0 as isize {
            self.sync_ok_enabled(window);
            if self.programmatic_edit {
                self.mode.after_edit(EditSource::Cycling);
            } else {
                self.mode.after_edit(EditSource::User);
                self.assist_pristine = false;
                let text = Self::get_edit_text(self.edit_handle);
                if let Some(completion) = self.completion.as_mut() {
                    let effects = completion.session.on_user_edit(&text);
                    self.apply_completion(window, effects);
                }
            }
            return None;
        }
        if notify != CBN_SELCHANGE {
            return None;
        }
        let index = extra_row_index((wparam.0 & 0xFFFF) as i32)?;
        let row = self.extra_rows.get_mut(index)?;
        let control = row.control;
        row.kind.refresh_from(control);
        let ExtraRowKind::Format(selected) = row.kind else {
            return Some(LRESULT(0));
        };

        // パスワード行の可否（#1650）と圧縮レベルの候補（#1454）は形式で決まる。
        // 形式を変えた直後に反映する。
        self.sync_password_row_enabled();
        self.sync_level_row();

        // 名前欄の拡張子を選んだ形式へ追従させる。ユーザーが名前部分を編集していても
        // 拡張子だけを差し替えるので、入力内容は失われない。
        let edit_handle = self.edit_handle;
        let current = Self::get_edit_text(edit_handle);
        let updated = selected.replace_extension(&current);
        if updated != current {
            Self::set_edit_text(edit_handle, &updated);
        }

        Some(LRESULT(0))
    }
}

impl FileOperationDialog {
    pub fn new(
        parent: HWND,
        _history_manager: Arc<HistoryManager>,
        registered_folder_manager: Arc<RegisteredFolderManager>,
    ) -> Self {
        Self {
            parent,
            registered_folder_manager,
            path_completion: None,
            location_aliases: false,
        }
    }

    /// 補完がフォルダーエイリアスの親（#1461）も展開するようにする。**確定でもエイリアスを
    /// 展開する入口（移動先・コピー / 移動 / 展開 / リンクの宛先ダイアログ、#2706）だけ**が
    /// 付ける。展開しない入口に付けると、候補に出た場所と確定で開く場所が食い違う。
    pub fn with_location_aliases(mut self) -> Self {
        self.location_aliases = true;
        self
    }

    /// 入力欄にサブフォルダーの補完を付ける（#2317）。`main` は列挙を頼む主窓。
    ///
    /// 付けるのはフォルダーの場所を打つ入口（移動先・コピー / 移動の宛先・展開先・リンクの
    /// 宛先）だけ。開く側は `WindowState` の借用を持たない区間（#1940 の区間 2）にいること——
    /// 打鍵のたびに主窓へ同期で送り、主窓はそこで `&mut WindowState` を作る。
    pub fn with_path_completion(mut self, main: HWND) -> Self {
        self.path_completion = Some(main);
        self
    }

    pub fn show(
        &self,
        title: &str,
        initial_path: &str,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<String>> {
        Ok(self
            .show_inner(
                title,
                initial_path,
                history,
                h_font,
                Vec::new(),
                false,
                None,
            )?
            .map(|(name, _)| name))
    }

    /// 単体リネームとして表示する（#2676）。
    ///
    /// [`show`](Self::show) と違うのは、ボタン帯の左端に「補助」ボタン（日付・日時の挿入、
    /// 現在名の部分の貼り付け、「コピー」や数字の除去）が付き、入力欄で `Alt+F/W/E`
    /// （開いた時点の名前の全体 / 拡張子以外 / 拡張子のみ）が効くことだけ。戻り値は入力欄の
    /// 文字列そのもの。
    pub fn show_rename(
        &self,
        title: &str,
        current_name: &str,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<String>> {
        Ok(self
            .show_inner(
                title,
                current_name,
                history,
                h_font,
                Vec::new(),
                false,
                Some(current_name.to_string()),
            )?
            .map(|(name, _)| name))
    }

    /// 新規フォルダー作成として表示する（#1412 / #1483）。
    ///
    /// `offer_move` が真のときだけ「選択項目をこのフォルダーへ移動する」チェックボックスを
    /// 1 行足す。`move_initially_checked` はその初期値で、専用コマンド
    /// （`IDM_DIR_NEW_WITH_SELECTION`）から開いたときに真になる。
    ///
    /// 「作成後にこのフォルダーを開く」（#1483）は**常に出す**。中で作業を始めたいかどうかは
    /// 選択の有無と関係が無く、`enter_initially_checked` は前回の選択（設定
    /// `last_create_dir_enter_created`）である。
    ///
    /// 戻り値は `(名前, 移動するか, 開くか)`。移動の行が無い（`offer_move` が偽）なら 2 つめは
    /// 常に偽——Shift+Enter もその場合は素の Enter と同じ結末になる。
    pub fn show_create_dir(
        &self,
        title: &str,
        history: Vec<String>,
        h_font: HFONT,
        offer_move: bool,
        move_initially_checked: bool,
        enter_initially_checked: bool,
    ) -> anyhow::Result<Option<(String, bool, bool)>> {
        let rows = create_dir_rows(offer_move, move_initially_checked, enter_initially_checked);
        Ok(self
            .show_inner(title, "", history, h_font, rows, true, None)?
            .map(|(name, extra)| {
                (
                    name,
                    move_selection_value(&extra),
                    enter_created_dir_value(&extra),
                )
            }))
    }

    /// 複製数の欄付きで表示する（単一項目の複製専用、#2677）。
    ///
    /// 戻り値は「入力された名前」と「複製数欄の文字列」の組。文字列のまま返すのは分割サイズ
    /// （[`show_with_size`](Self::show_with_size)）と同じ理由で、解釈できない値の扱い（トーストで
    /// 知らせる）は呼び出し側の責任。
    pub fn show_duplicate(
        &self,
        title: &str,
        initial_name: &str,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<(String, String)>> {
        Ok(self
            .show_inner(
                title,
                initial_name,
                history,
                h_font,
                duplicate_rows(),
                false,
                // 単体リネームの補助（#2676）は複製には付けない（他の呼び出しと同じ）。#2693 と
                // #2691 が別々に通って組み合わさったときに欠けた引数。
                None,
            )?
            .map(|(name, extra)| (name, duplicate_count_value(extra))))
    }

    /// 分割サイズのコンボ付きで表示する（分割専用、#868）。
    ///
    /// 戻り値は「入力されたパートの基底名」と「サイズ欄の文字列」の組。文字列のまま返すのは、
    /// プリセットを選んでも手で打っても同じ 1 本のパーサー
    /// （[`parse_split_size`](crate::domain::split_size::parse_split_size)）で解釈するため。
    /// 解釈できない綴りの扱い（トーストで知らせる）は呼び出し側の責任。
    pub fn show_with_size(
        &self,
        title: &str,
        initial_name: &str,
        initial_size: &str,
        choices: &[String],
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<(String, String)>> {
        let kind = ExtraRowKind::Size {
            text: initial_size.to_string(),
            choices: choices.to_vec(),
        };
        Ok(self
            .show_inner(
                title,
                initial_name,
                history,
                h_font,
                vec![kind],
                false,
                None,
            )?
            .map(|(name, extra)| {
                let size = extra
                    .into_iter()
                    .find_map(|kind| match kind {
                        ExtraRowKind::Size { text, .. } => Some(text),
                        _ => None,
                    })
                    .unwrap_or_default();
                (name, size)
            }))
    }

    /// 形式コンボ・圧縮レベルコンボ・パスワード欄付きで表示する（圧縮専用、#866 / #1650 /
    /// #1454）。
    ///
    /// `initial_level` はそのまま選べるとは限らない（形式ごとに候補が違う）。選べない
    /// レベルは開いた時点で最も近いものへ寄る（[`ArchiveFormat::nearest_level`]）。
    ///
    /// 名前と形式が食い違う（手で `.7z` と打ちながらコンボは ZIP のまま、など）場合の
    /// 調停は [`ArchiveFormat::resolve_for_name`] が担当する——ここでは**見えているものを
    /// そのまま**返す。パスワードと形式の突き合わせも同じ理由で呼び出し側
    /// （[`CompressOptions::new`](crate::domain::archive_format::CompressOptions::new)）が行う。
    pub fn show_compress(
        &self,
        title: &str,
        initial_name: &str,
        initial_format: ArchiveFormat,
        initial_level: CompressionLevel,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<CompressChoice>> {
        Ok(self
            .show_inner(
                title,
                initial_name,
                history,
                h_font,
                compress_rows(initial_format, initial_level),
                false,
                None,
            )?
            .map(|(name, extra)| compress_choice(name, extra)))
    }

    /// 展開先の入力欄に「単一フォルダーの階層を作らない」チェックを添えて表示する（#1364）。
    ///
    /// 戻り値は「入力された展開先」と確定時のチェック状態の組。**書庫の中身を見て決めるのは
    /// ここではない**——剥がせる書庫かどうかは展開側（`SingleRootProbe`）が判定するので、
    /// ここが返すのは利用者の意思だけである。
    ///
    /// 部分展開（アーカイブ内の選択を取り出す経路）はこの入口を使わない。あちらは利用者が
    /// 項目を名指ししているので、選んだフォルダーを黙って剥がすのは意図に反する。
    pub fn show_extract(
        &self,
        title: &str,
        initial_path: &str,
        initially_checked: bool,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<(String, bool)>> {
        Ok(self
            .show_inner(
                title,
                initial_path,
                history,
                h_font,
                vec![ExtraRowKind::SkipSingleRoot(initially_checked)],
                false,
                None,
            )?
            .map(|(path, extra)| {
                let checked = extra
                    .iter()
                    .any(|kind| matches!(kind, ExtraRowKind::SkipSingleRoot(true)));
                (path, checked)
            }))
    }

    /// コピー / 移動の宛先入力に、その転送 1 回だけの同名衝突の方針コンボを添えて表示する
    /// （#2017）。初期値は呼び出し側が設定 `[file_operations] unattended` から渡す。
    ///
    /// 戻り値の 2 つめは確定時にコンボで選ばれていた方針（`None`＝確認する）で、**ここが
    /// 返すのは利用者の意思だけ**——設定へは書き戻さない（1 回きり）。1 ペインのコピー / 移動と、
    /// 2 ペインで `ask_transfer_destination` をオンにしたときの両方がこの入口を使う。
    ///
    /// `show_input_dialog`（複製名・展開先など）と別の入口にしてあるのは `show_create_dir` と
    /// 同じ理由で、この行を**この用途にだけ**載せるため。
    ///
    /// `rename_from` があれば「名前」の行（#1473 別名でコピー / 移動）が衝突時コンボの上に
    /// 並び、初期値はその出所名、**初期フォーカスもその行**（利用者が変えたいのは名前のほう
    /// で、宛先は反対ペインのままが多い）。戻り値の `new_name` は確定時の名前欄の文字列で、
    /// 行が無ければ `None`。空や出所と同じ名前をどう扱うかは呼び出し側の規則。
    ///
    /// `initial_verify` が `Some` なら、検証チェックが衝突時コンボの下に並び、初期値はその値。
    /// コピー（[`TransferVerifyRow::Copy`]、設定 `verify_after_copy`）は「コピー後に検証する」
    /// （#1387）、移動（[`TransferVerifyRow::Move`]、設定 `verify_after_move`）は「出所を消す前に
    /// 検証する」（#2621）。`None` では行を出さない。戻り値の `verify` は確定時のチェック状態で、
    /// 行が無ければ `None`。
    #[allow(clippy::too_many_arguments)]
    pub fn show_transfer_dest(
        &self,
        title: &str,
        initial_path: &str,
        initial_policy: Option<UnattendedPolicy>,
        rename_from: Option<&str>,
        initial_verify: Option<TransferVerifyRow>,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<TransferDestChoice>> {
        Ok(self
            .show_inner(
                title,
                initial_path,
                history,
                h_font,
                transfer_dest_rows(initial_policy, rename_from, initial_verify),
                false,
                None,
            )?
            .map(|(dest, extra)| TransferDestChoice {
                dest,
                policy: conflict_policy_value(&extra),
                new_name: dest_name_value(&extra),
                verify: verify_value(&extra),
            }))
    }

    /// リンク作成の宛先入力（#1342）。「種類」コンボと「相対パスで作成」チェックを添える。
    pub fn show_create_link(
        &self,
        title: &str,
        initial_path: &str,
        initial_mode: crate::domain::link::LinkMode,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<CreateLinkChoice>> {
        Ok(self
            .show_inner(
                title,
                initial_path,
                history,
                h_font,
                create_link_rows(initial_mode),
                false,
                None,
            )?
            .map(|(dest, extra)| CreateLinkChoice {
                dest,
                mode: link_mode_value(&extra),
            }))
    }

    #[allow(clippy::too_many_arguments)]
    fn show_inner(
        &self,
        title: &str,
        initial_path: &str,
        history: Vec<String>,
        h_font: HFONT,
        initial_extra: Vec<ExtraRowKind>,
        require_name: bool,
        rename_assist: Option<String>,
    ) -> anyhow::Result<Option<(String, Vec<ExtraRowKind>)>> {
        let class_name = w!("NextFilerFileOperationDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let scale = |v: i32| v * dpi as i32 / 96;

        // Create state
        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            edit_handle: HWND(std::ptr::null_mut()),
            edit_old_proc: None,
            result_path: None,
            history,
            mode: DialogMode::Normal,
            initial_input: initial_path.to_string(),
            h_font,
            owned_font: None,
            dpi,
            registered_folder_manager: self.registered_folder_manager.clone(),
            // HWND は `on_create` で埋まる。ここでは行の並びと初期値だけを持たせる。
            extra_rows: initial_extra
                .iter()
                .cloned()
                .map(|kind| ExtraRow {
                    label: None,
                    control: HWND(std::ptr::null_mut()),
                    kind,
                })
                .collect(),
            require_name,
            // 名前を必須にするのも貼り付けを畳むのも新規フォルダー作成だけ（同じ入口の 2 つの性質）。
            join_pasted_lines: require_name,
            programmatic_edit: false,
            completion: self.path_completion.map(|main| DialogCompletion {
                main,
                session: if self.location_aliases {
                    PathCompletionSession::with_location_aliases()
                } else {
                    PathCompletionSession::default()
                },
                popup: None,
            }),
            rename_assist,
            assist_pristine: true,
        }));

        // Raw pointer to pass to CreateWindow
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale(DIALOG_WIDTH),
                height: scale(dialog_height(initial_extra.len())),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        // Message loop
        DialogHelper::run_modal_loop(self.parent, handle);

        // Re-acquire Rc to get result
        let state = unsafe { Rc::from_raw(state_ptr) };
        // 補完の後始末（#2317）: 取得中の列挙を取り消して主窓の控えを空にする。`on_destroy` では
        // できない——OK / Enter / Esc / × はどれも `dialog_wnd_proc` が状態を借りたまま
        // `DestroyWindow` する（`on_command` / `on_close`）ので、そこで届く `WM_DESTROY` は借用に
        // 弾かれて `on_destroy` まで来ない。ループを抜けたここはどの閉じ方でも必ず通る。
        {
            let mut state = state.borrow_mut();
            if let Some(effects) = state
                .completion
                .as_mut()
                .map(|completion| completion.session.reset())
            {
                state.apply_completion(handle, effects);
            }
            state.completion = None;
        }
        let state = state.borrow();
        // 任意行の確定値を宣言順のまま返す。行が無い経路の呼び出し側は空の `Vec` を捨てる。
        let extra: Vec<ExtraRowKind> = state.extra_rows.iter().map(|r| r.kind.clone()).collect();
        let res = state.result_path.clone().map(|name| (name, extra));
        Ok(res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 循環中に利用者が打つ・補完で候補を選ぶと循環を抜ける（抜けないと確定が循環で選んだ場所を
    /// 返し、見えている宛先と違う場所へ運ぶ）。循環自身の書き換えではモードを保つ。
    #[test]
    fn edits_other_than_cycling_leave_the_cycling_mode() {
        let cycling = || DialogMode::History {
            cursor: 1,
            saved_text: "x".into(),
        };
        for source in [EditSource::User, EditSource::Completion] {
            let mut mode = cycling();
            mode.after_edit(source);
            assert!(matches!(mode, DialogMode::Normal), "{source:?}");
            let mut mode = DialogMode::RegisteredFolder {
                cursor: 0,
                saved_text: String::new(),
            };
            mode.after_edit(source);
            assert!(matches!(mode, DialogMode::Normal), "{source:?}");
        }
        let mut mode = cycling();
        mode.after_edit(EditSource::Cycling);
        assert!(matches!(mode, DialogMode::History { cursor: 1, .. }));
    }

    /// 名前が要るダイアログ（新規フォルダー作成）は**空のままでは確定しない**（#1871）。
    ///
    /// 空白だけの名前は弾かない——S3 や POSIX の SFTP には実在しうる名前で、「どの FS にも
    /// 存在し得ない」という関門の根拠が空にしか当てはまらないため。
    #[test]
    fn a_dialog_that_requires_a_name_does_not_confirm_an_empty_one() {
        assert!(!accepts_confirmation(true, ""));
        assert!(accepts_confirmation(true, "New Folder"));
        assert!(accepts_confirmation(true, " "));
    }

    /// 名前を要らないダイアログ（リネーム・圧縮・分割・展開先）の挙動は変えない（#1871）。
    ///
    /// ここを一律で弾く形にすると、空の扱いを呼び出し側が決めている経路
    /// （`submit_single_rename` は空・無変更を無視する）と二重になる。
    #[test]
    fn the_other_dialogs_confirm_whatever_is_typed() {
        assert!(accepts_confirmation(false, ""));
        assert!(accepts_confirmation(false, "a.zip"));
    }

    /// レイアウトの導出定数は、任意行が無いときに #866 以前の値（51 / 63 / 105）へ戻る。
    /// ここがずれると、圧縮・分割以外の全ダイアログ（リネーム・新規作成・展開先）の見た目が変わる。
    #[test]
    fn layout_without_the_extra_row_matches_the_pre_866_values() {
        assert_eq!(button_area_top_96(0), 51);
        assert_eq!(button_y_96(0), 63);
        assert_eq!(dialog_height(0), 105);
    }

    /// 「補助」ボタン（#2676）はボタン帯の左端に OK / Cancel と同じ高さで並び、行を足さない
    /// （リネームのダイアログの高さは補助の有無で変わらない）。OK に重ならないことも見る。
    #[test]
    fn the_assist_button_sits_left_in_the_button_row() {
        for dpi in [96, 144] {
            let (x, y, w, h) = DialogState::assist_button_rect(0, dpi);
            let s = |v: i32| v * dpi as i32 / 96;
            assert_eq!(y, s(button_y_96(0)));
            assert_eq!(h, s(BUTTON_HEIGHT));
            assert_eq!(x, s(DIALOG_MARGIN_X));
            let ok_x = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH), 2, dpi)[0];
            assert!(x + w < ok_x, "{dpi} DPI で補助ボタンが OK に重なる");
        }
        // 任意行の ID 空間（ラベル 300〜、本体 400〜。本体の基底から先は 100 本ぶん）の外に
        // 置く。中にあると `CBN_SELCHANGE` の行判別やフォントの再適用が補助ボタンを行と取り違える。
        let row_space_end = ID_EXTRA_CONTROL_BASE + (ID_EXTRA_CONTROL_BASE - ID_EXTRA_LABEL_BASE);
        assert!(ID_RENAME_ASSIST >= row_space_end);
    }

    /// メニューの項目 ID は並びの位置から往復する。区切り線と範囲外は補助にならない。
    #[test]
    fn assist_menu_ids_round_trip() {
        for (index, entry) in AssistAction::MENU.iter().enumerate() {
            assert_eq!(
                AssistAction::from_menu_id(ID_ASSIST_MENU_FIRST + index),
                *entry
            );
        }
        assert_eq!(AssistAction::from_menu_id(0), None);
        assert_eq!(
            AssistAction::from_menu_id(ID_ASSIST_MENU_FIRST + AssistAction::MENU.len()),
            None
        );
    }

    /// `Alt+F/W/E` は貼り付けの 3 種だけに当たり、メニューの表記と同じ表から引く。
    #[test]
    fn alt_keys_name_only_the_paste_actions() {
        assert_eq!(
            AssistAction::from_alt_key(u16::from(b'F')),
            Some(AssistAction::Paste(NamePart::Whole))
        );
        assert_eq!(
            AssistAction::from_alt_key(u16::from(b'W')),
            Some(AssistAction::Paste(NamePart::Stem))
        );
        assert_eq!(
            AssistAction::from_alt_key(u16::from(b'E')),
            Some(AssistAction::Paste(NamePart::Extension))
        );
        // ボタンのニーモニック（`Alt+A`）は入力欄で横取りしない。
        assert_eq!(AssistAction::from_alt_key(u16::from(b'A')), None);
    }

    fn fixed_now() -> chrono::DateTime<chrono::Local> {
        use chrono::TimeZone;
        chrono::Local
            .with_ymd_and_hms(2026, 10, 17, 9, 8, 7)
            .unwrap()
    }

    /// 挿入は全選択（開いた直後）で名前を消さず語幹の末尾へ入り、書式は一括リネームの
    /// 日時トークンと同じ綴りになる。
    #[test]
    fn inserting_into_a_freshly_opened_name_keeps_the_name() {
        let now = fixed_now();
        let text = "report.txt";
        let all = (0, 10);
        assert_eq!(
            plan_assist(AssistAction::InsertDate, text, all, true, text, &now),
            Some(AssistEdit {
                range: (6, 6),
                text: "2026-10-17".to_string(),
                caret: None
            })
        );
        assert_eq!(
            plan_assist(AssistAction::InsertDateTime, text, all, true, text, &now)
                .map(|edit| edit.text),
            Some("20261017_090807".to_string())
        );
        // キャレット位置へはそのまま。貼り付け元は入力欄ではなく開いた時点の名前。
        assert_eq!(
            plan_assist(
                AssistAction::Paste(NamePart::Stem),
                "x",
                (0, 0),
                true,
                "report.txt",
                &now
            ),
            Some(AssistEdit {
                range: (0, 0),
                text: "report".to_string(),
                caret: None
            })
        );
        // 全選択して `Alt+F` は元の名前に戻す（語幹の末尾へ挿さない）。
        assert_eq!(
            plan_assist(
                AssistAction::Paste(NamePart::Whole),
                "typed.txt",
                (0, 9),
                true,
                "report.txt",
                &now
            ),
            Some(AssistEdit {
                range: (0, 9),
                text: "report.txt".to_string(),
                caret: None
            })
        );
        // 利用者が編集した後の全選択は、日付の挿入でもふつうに置き換える。
        assert_eq!(
            plan_assist(AssistAction::InsertDate, text, all, false, text, &now).map(|e| e.range),
            Some((0, 10))
        );
        // 拡張子の無い名前の「拡張子のみ」は何もしない。
        assert_eq!(
            plan_assist(
                AssistAction::Paste(NamePart::Extension),
                "x",
                (1, 1),
                true,
                "noext",
                &now
            ),
            None
        );
    }

    /// 整形は入力欄の今の文字列全体を置き換え、キャレットを語幹の末尾へ置く。変わらなければ何もしない。
    #[test]
    fn stripping_replaces_the_whole_text_and_parks_the_caret_at_the_stem_end() {
        let now = fixed_now();
        let text = "report - コピー (2).txt";
        assert_eq!(
            plan_assist(
                AssistAction::StripCopy,
                text,
                (0, 0),
                true,
                "orig.txt",
                &now
            ),
            Some(AssistEdit {
                range: (0, text.encode_utf16().count()),
                text: "report.txt".to_string(),
                caret: Some(6)
            })
        );
        assert_eq!(
            plan_assist(
                AssistAction::StripLeadingDigits,
                "001_a.jpg",
                (0, 0),
                true,
                "",
                &now
            )
            .map(|edit| edit.text),
            Some("a.jpg".to_string())
        );
        assert_eq!(
            plan_assist(
                AssistAction::StripTrailingDigits,
                "a.jpg",
                (0, 0),
                true,
                "",
                &now
            ),
            None
        );
    }

    /// 任意行があるぶんだけ、ボタン帯とダイアログ高さが**行数に比例して**下がる。
    ///
    /// 1 本のときだけを固定していると、複数行にしたときに 2 本目以降が下の要素を押し下げない
    /// （＝ボタンに重なる）実装でも緑のままになる。
    #[test]
    fn the_extra_rows_shift_everything_below_them_by_the_same_amount() {
        let unit = EXTRA_ROW_GAP + EXTRA_CONTROL_H;
        for rows in 0..=3 {
            let delta = unit * rows as i32;
            assert_eq!(extra_rows_h(rows), delta);
            assert_eq!(button_area_top_96(rows), button_area_top_96(0) + delta);
            assert_eq!(button_y_96(rows), button_y_96(0) + delta);
            assert_eq!(dialog_height(rows), dialog_height(0) + delta);
        }
    }

    /// 各行は入力欄の下端より下に置かれ、重ならず、ボタン帯の区切り線に食い込まない。
    #[test]
    fn the_extra_rows_sit_between_the_edit_and_the_button_area() {
        const ROWS: usize = 3; // 圧縮ダイアログ（形式 + 圧縮レベル + パスワード）
        assert!(extra_row_y_96(0) >= EDIT_Y + EDIT_H);
        for index in 0..ROWS {
            assert!(
                extra_row_y_96(index) + EXTRA_CONTROL_H <= button_area_top_96(ROWS),
                "{index} 行目がボタン帯へ食い込む"
            );
            if index > 0 {
                assert!(
                    extra_row_y_96(index) >= extra_row_y_96(index - 1) + EXTRA_CONTROL_H,
                    "{index} 行目が直前の行に重なる"
                );
            }
        }
    }

    /// コントロール ID から行番号を引き戻せる（`CBN_SELCHANGE` の行判別）。ラベルの ID を
    /// 本体の ID と取り違えないことも含めて固定する。
    #[test]
    fn control_ids_round_trip_to_their_row_index() {
        for index in 0..4 {
            assert_eq!(extra_row_index(id_extra_control(index)), Some(index));
            assert_ne!(id_extra_label(index), id_extra_control(index));
        }
    }

    /// 用途ごとのコントロールの作り分け。サイズ行（#868）だけが編集可能なコンボで、初期値は
    /// 候補の選択ではなく文字列で入る（候補に無い任意サイズも初期値にできる）。形式行（#866）は
    /// その逆で、パスワード行（#1650）は伏せ字の EDIT。
    #[test]
    fn each_row_kind_builds_its_own_control() {
        crate::tests::i18n::init_i18n();
        let format = ExtraRowKind::Format(ArchiveFormat::SevenZ);
        assert!(matches!(
            format.shape(),
            ExtraShape::Combo { editable: false }
        ));
        assert_eq!(format.initial_text(), None);
        assert_eq!(
            format.initial_index(),
            ArchiveFormat::ALL
                .iter()
                .position(|f| *f == ArchiveFormat::SevenZ)
        );
        assert_eq!(format.items().len(), ArchiveFormat::ALL.len());
        assert_eq!(format.text_key(), "op-compress-format-label");
        assert_eq!(format.initial_check(), None);

        let size = ExtraRowKind::Size {
            text: "10 MB".to_string(),
            choices: vec!["1440 KB".to_string(), "10 MB".to_string()],
        };
        assert!(matches!(size.shape(), ExtraShape::Combo { editable: true }));
        assert_eq!(size.initial_text(), Some("10 MB"));
        assert_eq!(size.initial_index(), None);
        assert_eq!(size.items(), vec!["1440 KB", "10 MB"]);
        assert_eq!(size.text_key(), "op-split-size-label");
        assert_eq!(size.initial_check(), None);

        // 圧縮レベル行（#1454）は形式行と同じ選ぶだけのコンボだが、候補は行が持つ。
        let level = ExtraRowKind::Level {
            selected: CompressionLevel::Best,
            choices: ArchiveFormat::TarGz.compression_levels().to_vec(),
        };
        assert!(matches!(
            level.shape(),
            ExtraShape::Combo { editable: false }
        ));
        assert_eq!(level.initial_text(), None);
        assert_eq!(
            level.initial_index(),
            ArchiveFormat::TarGz
                .compression_levels()
                .iter()
                .position(|l| *l == CompressionLevel::Best)
        );
        assert_eq!(
            level.items(),
            ArchiveFormat::TarGz
                .compression_levels()
                .iter()
                .map(|l| crate::infrastructure::i18n::tr(l.label_key()))
                .collect::<Vec<_>>(),
            "候補は形式が出す段階を弱い順にそのまま並べる"
        );
        assert_eq!(level.text_key(), "op-compress-level-label");
        assert_eq!(level.initial_check(), None);

        let password = ExtraRowKind::Password("hunter2".to_string());
        assert!(matches!(
            password.shape(),
            ExtraShape::Edit {
                password: true,
                numeric: false
            }
        ));
        assert_eq!(password.initial_text(), Some("hunter2"));
        assert_eq!(password.initial_index(), None);
        assert!(password.items().is_empty());
        assert_eq!(password.text_key(), "op-compress-password-label");
        assert_eq!(password.initial_check(), None);

        // 移動の可否（#1412）はチェックボックス。文字列でも候補でもなくチェック状態で初期化する。
        let move_selection = ExtraRowKind::MoveSelection(true);
        assert!(matches!(move_selection.shape(), ExtraShape::Checkbox));
        assert_eq!(move_selection.initial_text(), None);
        assert_eq!(move_selection.initial_index(), None);
        assert!(move_selection.items().is_empty());
        assert_eq!(move_selection.text_key(), "op-create-dir-move-selection");
        assert_eq!(move_selection.initial_check(), Some(true));

        // 進入の可否（#1483）もチェックボックス。
        let enter = ExtraRowKind::EnterCreatedDir(true);
        assert!(matches!(enter.shape(), ExtraShape::Checkbox));
        assert_eq!(enter.initial_text(), None);
        assert_eq!(enter.initial_index(), None);
        assert!(enter.items().is_empty());
        assert_eq!(enter.text_key(), "op-create-dir-enter-created");
        assert_eq!(enter.initial_check(), Some(true));
        assert_eq!(
            ExtraRowKind::EnterCreatedDir(false).initial_check(),
            Some(false)
        );

        // 個別圧縮（#1478）もチェックボックス。**初期値を真で見ている**のは、既定（偽）と
        // 同じ値で固定すると「初期値を読まない」変異が素通りするため。
        let separate = ExtraRowKind::SeparateArchives(true);
        assert!(matches!(separate.shape(), ExtraShape::Checkbox));
        assert_eq!(separate.initial_text(), None);
        assert_eq!(separate.initial_index(), None);
        assert!(separate.items().is_empty());
        assert_eq!(separate.text_key(), "op-compress-separate");
        assert_eq!(separate.initial_check(), Some(true));
        assert_eq!(
            ExtraRowKind::SeparateArchives(false).initial_check(),
            Some(false)
        );

        // 衝突時（#2017）は形式・レベルと同じ選ぶだけのコンボだが、候補は
        // `UnattendedPolicy::CHOICES` から作る。
        let conflict = ExtraRowKind::ConflictPolicy(Some(UnattendedPolicy::Overwrite));
        assert!(matches!(
            conflict.shape(),
            ExtraShape::Combo { editable: false }
        ));
        assert_eq!(conflict.initial_text(), None);
        assert_eq!(
            conflict.initial_index(),
            UnattendedPolicy::CHOICES
                .iter()
                .position(|c| *c == Some(UnattendedPolicy::Overwrite))
        );
        assert_eq!(conflict.items().len(), UnattendedPolicy::CHOICES.len());
        assert_eq!(conflict.text_key(), "op-transfer-conflict-label");
        assert_eq!(conflict.initial_check(), None);
    }

    /// 新規フォルダー作成の行は、移動（選択があるときだけ）→ 進入（常に）の順（#1412 / #1483）。
    ///
    /// 「常に」の側をここで縛るのが要点——`offer_move` に巻き込んで出す実装にすると、選択が
    /// 無いまま `K` を押した利用者にはチェックボックスが一度も現れず、記憶した設定を切り替える
    /// 手立てが無くなる。
    #[test]
    fn the_create_dir_dialog_always_offers_entering_the_new_folder() {
        let with_selection = create_dir_rows(true, true, false);
        assert_eq!(with_selection.len(), 2);
        assert!(matches!(
            with_selection[0],
            ExtraRowKind::MoveSelection(true)
        ));
        assert!(matches!(
            with_selection[1],
            ExtraRowKind::EnterCreatedDir(false)
        ));

        let without_selection = create_dir_rows(false, true, true);
        assert_eq!(
            without_selection.len(),
            1,
            "選択が無いときに出るのは進入の行だけ"
        );
        assert!(matches!(
            without_selection[0],
            ExtraRowKind::EnterCreatedDir(true)
        ));
    }

    /// `Shift+Enter` の意味づけは移動の行にしか無い（#1412）。進入の行（#1483）を足しても
    /// 移らないことを、行が増えるたびに縛り直す。
    ///
    /// 位置で見ているので、**進入の行が先頭に来ても**引かれるのは移動の行でなければならない。
    #[test]
    fn shift_enter_still_names_only_the_move_row() {
        let rows = create_dir_rows(true, false, false);
        assert_eq!(move_selection_row(&rows), Some(0));

        let enter_only = create_dir_rows(false, false, false);
        assert_eq!(
            move_selection_row(&enter_only),
            None,
            "進入の行だけのダイアログで Shift+Enter が意味を持ってはいけない"
        );

        // 進入の行が確定値に混ざっても、移動の答えは移動の行だけから作られる。
        assert!(!move_selection_value(&[ExtraRowKind::EnterCreatedDir(
            true
        )]));
        assert!(!enter_created_dir_value(&[ExtraRowKind::MoveSelection(
            true
        )]));
    }

    /// 圧縮ダイアログの行は「形式 → 圧縮レベル → パスワード → 個別圧縮」の 4 本
    /// （#866 / #1454 / #1650 / #1478）。
    ///
    /// 並びは画面の上から下そのものなので、入れ替わると欄とラベルの対応が変わる。
    #[test]
    fn the_compress_dialog_stacks_format_level_and_password() {
        let rows = compress_rows(ArchiveFormat::SevenZ, CompressionLevel::Best);
        assert_eq!(rows.len(), 4);
        assert!(matches!(
            rows[0],
            ExtraRowKind::Format(ArchiveFormat::SevenZ)
        ));
        assert!(matches!(
            rows[1],
            ExtraRowKind::Level {
                selected: CompressionLevel::Best,
                ..
            }
        ));
        assert!(matches!(&rows[2], ExtraRowKind::Password(p) if p.is_empty()));
        // 形式・レベルと違い、個別圧縮は**常に外れた状態で開く**（設定へ覚えない）。
        assert!(matches!(rows[3], ExtraRowKind::SeparateArchives(false)));

        // レベル行の候補は開いてから形式に合わせて入る（ここで作ると規則が 2 か所になる）。
        assert!(
            matches!(&rows[1], ExtraRowKind::Level { choices, .. } if choices.is_empty()),
            "候補の決定は sync_level_row の 1 か所だけであるべき"
        );
    }

    /// 形式を切り替えたときにレベル行がどうなるか（#1454）。`sync_level_row` はこの答えを
    /// コントロールへ写すだけなので、規則の側をここで固定する。
    #[test]
    fn the_level_row_follows_the_format() {
        // 圧縮を持たない形式では候補が空＝欄を無効にし、選ばせる段階も無い。
        let (levels, kept) = level_row_state(ArchiveFormat::Tar, CompressionLevel::Best);
        assert!(levels.is_empty(), "TAR に候補があってはいけない");
        assert_eq!(kept, None);

        // 選べる段階はそのまま保つ（毎回既定へ戻されると選び直しになる）。
        let (levels, kept) = level_row_state(ArchiveFormat::TarXz, CompressionLevel::Best);
        assert_eq!(levels, CompressionLevel::WITHOUT_STORE);
        assert_eq!(kept, Some(CompressionLevel::Best));

        // 選べない段階（tar 系の無圧縮）は最も近い段階へ寄る。
        let (levels, kept) = level_row_state(ArchiveFormat::TarGz, CompressionLevel::Store);
        assert_eq!(levels, CompressionLevel::WITHOUT_STORE);
        assert_eq!(kept, Some(CompressionLevel::Fastest));

        // 寄せた先は必ず候補の中にある（どの形式・どの段階から来ても）。
        for format in ArchiveFormat::ALL {
            for selected in CompressionLevel::ALL {
                let (levels, kept) = level_row_state(*format, *selected);
                match kept {
                    Some(level) => assert!(
                        levels.contains(&level),
                        "{format:?}/{selected:?}: 候補に無い {level:?} を選ばせようとしている"
                    ),
                    None => assert!(
                        levels.is_empty(),
                        "{format:?}/{selected:?}: 候補があるのに何も選ばせない"
                    ),
                }
            }
        }
    }

    /// 確定した行から答えを組み立てる向き（#1454）。**どの行がどのフィールドになるか**を
    /// 固定する——3 つのうち 2 つが文字列と列挙で、取り違えても型検査は通る。
    #[test]
    fn the_compress_answer_takes_each_field_from_its_own_row() {
        let choice = compress_choice(
            "backup.7z".to_string(),
            vec![
                ExtraRowKind::Format(ArchiveFormat::SevenZ),
                ExtraRowKind::Level {
                    selected: CompressionLevel::Store,
                    choices: CompressionLevel::ALL.to_vec(),
                },
                ExtraRowKind::Password("hunter2".to_string()),
                ExtraRowKind::SeparateArchives(true),
            ],
        );
        assert_eq!(choice.name, "backup.7z");
        assert_eq!(choice.format, ArchiveFormat::SevenZ);
        assert_eq!(choice.level, CompressionLevel::Store);
        assert_eq!(choice.password, "hunter2");
        assert!(choice.separate, "個別圧縮のチェックが答えへ届かない");

        // 行が欠けた組み立て（起こらないはずの形）は既定へ倒す。空の鍵＝暗号化しない。
        let fallback = compress_choice("plain.zip".to_string(), Vec::new());
        assert_eq!(fallback.format, ArchiveFormat::default());
        assert_eq!(fallback.level, CompressionLevel::default());
        assert!(fallback.password.is_empty());
        assert!(!fallback.separate, "行が無ければまとめて 1 つ");
    }

    /// 宛先入力ダイアログが載せる行は「衝突時」コンボの 1 本だけ（#2017）。
    ///
    /// 候補・並び・初期位置は `UnattendedPolicy::CHOICES` をそのまま引く——ここで別の並びを
    /// 作ると、設定ダイアログの「無人モード」コンボと選択肢の対応がずれる。
    #[test]
    fn the_transfer_dest_dialog_stacks_the_conflict_row() {
        let rows = transfer_dest_rows(Some(UnattendedPolicy::KeepNewer), None, None);
        assert_eq!(rows.len(), 1);
        assert!(matches!(
            rows[0],
            ExtraRowKind::ConflictPolicy(Some(UnattendedPolicy::KeepNewer))
        ));
        assert!(matches!(
            rows[0].shape(),
            ExtraShape::Combo { editable: false }
        ));
        assert_eq!(rows[0].items().len(), UnattendedPolicy::CHOICES.len());
        assert_eq!(
            rows[0].initial_index(),
            UnattendedPolicy::CHOICES
                .iter()
                .position(|c| *c == Some(UnattendedPolicy::KeepNewer))
        );
        assert_eq!(
            transfer_dest_rows(None, None, None)[0].initial_index(),
            Some(0),
            "「確認する」は CHOICES の先頭"
        );
        assert_eq!(rows[0].initial_text(), None);
        assert_eq!(rows[0].initial_check(), None);
    }

    /// 確定した行から答えを取り出す向き（[`transfer_dest_rows`] の対、#2017）。
    #[test]
    fn the_transfer_answer_takes_the_policy_from_its_row() {
        assert_eq!(
            conflict_policy_value(&[ExtraRowKind::ConflictPolicy(Some(UnattendedPolicy::Skip))]),
            Some(UnattendedPolicy::Skip)
        );
        assert_eq!(
            conflict_policy_value(&[ExtraRowKind::ConflictPolicy(None)]),
            None,
            "行はあるが「確認する」が選ばれている"
        );
        assert_eq!(
            conflict_policy_value(&[]),
            None,
            "行が無ければ「確認する」相当"
        );
        assert_eq!(
            conflict_policy_value(&[ExtraRowKind::SkipSingleRoot(true)]),
            None,
            "無関係な行しか無いときも「確認する」相当"
        );
    }

    /// 衝突時コンボは Shift+Enter の意味づけを持たない（#2017）。
    ///
    /// 修飾を引くのは [`move_selection_row`] の 1 本だけなので、コンボ行が増えても
    /// 宛先入力ダイアログの Shift+Enter が別物へ化けてはいけない。
    #[test]
    fn the_conflict_row_does_not_claim_shift_enter() {
        assert_eq!(
            move_selection_row(transfer_dest_rows(None, None, None).iter()),
            None
        );
    }

    /// 個別圧縮のチェックは Shift+Enter の意味づけを持たない（#1478）。
    ///
    /// 修飾を引くのは [`move_selection_row`] の 1 本だけで、そこが**行の種別を名指しで**見ている。
    /// 行の有無や位置で判っていると、チェックボックスを持つ行が増えた瞬間に
    /// 圧縮ダイアログの Shift+Enter が別物へ化ける。
    #[test]
    fn the_separate_archives_row_does_not_claim_shift_enter() {
        assert_eq!(
            move_selection_row(&compress_rows(
                ArchiveFormat::Zip,
                CompressionLevel::default()
            )),
            None
        );
        assert_eq!(
            move_selection_row(&[ExtraRowKind::SeparateArchives(true)]),
            None
        );
        assert_eq!(
            move_selection_row(&[ExtraRowKind::MoveSelection(false)]),
            Some(0)
        );
    }

    /// チェックボックスの行だけがラベル列を使わず、行の幅をまるごと使う（#1412）。
    ///
    /// ラベルを作らない種別で左端がずれたままだと、文字を自分で描くぶん 64 論理 px 右へ
    /// 押し出された行に見える。作成時と DPI 変更時が**同じ式**を通ることも併せて固定する。
    #[test]
    fn only_the_checkbox_row_spans_the_label_column() {
        assert!(ExtraShape::Combo { editable: false }.has_label());
        assert!(
            ExtraShape::Edit {
                password: true,
                numeric: false
            }
            .has_label()
        );
        assert!(
            ExtraShape::Edit {
                password: false,
                numeric: false
            }
            .has_label()
        );
        assert!(!ExtraShape::Checkbox.has_label());

        for dpi in [96, 144] {
            let s = |v: i32| v * dpi / 96;
            let (cx, _, cw, _) =
                DialogState::extra_control_rect(0, &ExtraShape::Checkbox, dpi as u32);
            assert_eq!(cx, s(DIALOG_MARGIN_X));
            assert_eq!(cw, s(DIALOG_WIDTH) - s(DIALOG_MARGIN_X) - cx);

            let (px, _, _, _) = DialogState::extra_control_rect(
                0,
                &ExtraShape::Edit {
                    password: true,
                    numeric: false,
                },
                dpi as u32,
            );
            assert!(px > cx, "ラベルを持つ行はラベル列のぶん右から始まる");
            let (nx, _, _, _) = DialogState::extra_control_rect(
                0,
                &ExtraShape::Edit {
                    password: false,
                    numeric: false,
                },
                dpi as u32,
            );
            assert_eq!(nx, px, "名前の行は伏せ字かどうかに関わらず同じ矩形");
        }
    }

    /// 「選択項目を移動する」行の引き当てと確定値の読み取り（#1412）。
    ///
    /// 行が無いダイアログで真になってはいけない——Shift+Enter の意味づけも戻り値も同じ
    /// 述語を引くので、ここが緩むとリネームの Shift+Enter が別物へ化ける。
    #[test]
    fn the_move_selection_row_is_found_only_when_it_is_there() {
        let without = [
            ExtraRowKind::Format(ArchiveFormat::Zip),
            ExtraRowKind::Password(String::new()),
        ];
        assert_eq!(move_selection_row(&without), None);
        assert!(!move_selection_value(&without));
        assert_eq!(move_selection_row(&[]), None);
        assert!(!move_selection_value(&[]));

        let unchecked = [ExtraRowKind::MoveSelection(false)];
        assert_eq!(move_selection_row(&unchecked), Some(0));
        assert!(!move_selection_value(&unchecked));

        let checked = [ExtraRowKind::MoveSelection(true)];
        assert_eq!(move_selection_row(&checked), Some(0));
        assert!(move_selection_value(&checked));

        // 行の位置は決め打ちしない（圧縮のように前へ別の行が並ぶ用途が足されても引ける）。
        let after_others = [
            ExtraRowKind::Format(ArchiveFormat::Zip),
            ExtraRowKind::MoveSelection(true),
        ];
        assert_eq!(move_selection_row(&after_others), Some(1));
        assert!(move_selection_value(&after_others));
    }

    /// COMBOBOX だけは作成時の高さが「開いたときの高さ」として解釈される（EDIT は行の高さ
    /// そのまま）。ここを揃えてしまうと、コンボのドロップダウンが 1 行ぶんしか開かない。
    #[test]
    fn only_the_combo_asks_for_the_dropped_down_height() {
        assert_eq!(
            ExtraShape::Combo { editable: false }.create_h(),
            EXTRA_COMBO_DROPPED_H
        );
        assert_eq!(
            ExtraShape::Combo { editable: true }.create_h(),
            EXTRA_COMBO_DROPPED_H
        );
        assert_eq!(
            ExtraShape::Edit {
                password: true,
                numeric: false
            }
            .create_h(),
            EXTRA_CONTROL_H
        );
        assert_eq!(
            ExtraShape::Edit {
                password: false,
                numeric: false
            }
            .create_h(),
            EXTRA_CONTROL_H
        );
    }

    /// 名前の行は `rename_from` があるときだけ、衝突時コンボの上に並ぶ（#1473）。
    ///
    /// 落ちる条件: `None` で名前の行が出る（素の `C` / `M` に名前欄が漏れ、打ち間違いで改名が
    /// 起きる余地ができる）、または `Some` で並びが「名前 → 衝突時」でない（`400+index` の id を
    /// 前提にした実機の観測と、初期フォーカスの行がずれる）。
    #[test]
    fn transfer_dest_rows_add_the_name_row_only_when_renaming() {
        let plain = transfer_dest_rows(Some(UnattendedPolicy::Skip), None, None);
        assert_eq!(plain.len(), 1);
        assert!(matches!(
            plain[0],
            ExtraRowKind::ConflictPolicy(Some(UnattendedPolicy::Skip))
        ));
        assert_eq!(
            initial_focus_row(&plain),
            None,
            "名前の行が無ければ入力欄へ"
        );

        let renaming = transfer_dest_rows(None, Some("a.txt"), None);
        assert_eq!(renaming.len(), 2);
        assert!(matches!(&renaming[0], ExtraRowKind::DestName(name) if name == "a.txt"));
        assert!(matches!(renaming[1], ExtraRowKind::ConflictPolicy(None)));
        assert_eq!(
            initial_focus_row(&renaming),
            Some(0),
            "初期フォーカスは名前の行"
        );

        let name = ExtraRowKind::DestName("a.txt".to_string());
        assert!(matches!(
            name.shape(),
            ExtraShape::Edit {
                password: false,
                numeric: false
            }
        ));
        assert_eq!(name.initial_text(), Some("a.txt"));
        assert_eq!(name.initial_index(), None);
        assert_eq!(name.initial_check(), None);
        assert!(name.items().is_empty());
        assert_eq!(name.text_key(), "op-transfer-as-name-label");
    }

    /// 検証の行はコピー（`op-transfer-verify`）にも移動（`op-transfer-verify-move`）にも、
    /// 衝突時コンボの後ろに初期値どおりに並ぶ（#1387 / #2621）。`None` には出さない。
    ///
    /// 落ちる条件: 移動で行が出ない、コピーと移動で文言キーが混ざる、`None` で行が出る、
    /// 初期値が渡した値と食い違う、名前の行があっても並びが「名前 → 衝突時 → 検証」でなくなる。
    #[test]
    fn transfer_dest_rows_has_verify_for_copy_and_move() {
        for initial in [true, false] {
            let copy = transfer_dest_rows(None, None, Some(TransferVerifyRow::Copy(initial)));
            assert_eq!(copy.len(), 2);
            assert!(matches!(copy[0], ExtraRowKind::ConflictPolicy(None)));
            assert!(matches!(copy[1], ExtraRowKind::VerifyAfterCopy(v) if v == initial));
            assert_eq!(copy[1].initial_check(), Some(initial));
            assert!(matches!(copy[1].shape(), ExtraShape::Checkbox));
            assert_eq!(copy[1].text_key(), "op-transfer-verify");

            let renaming =
                transfer_dest_rows(None, Some("a.txt"), Some(TransferVerifyRow::Copy(initial)));
            assert_eq!(renaming.len(), 3);
            assert!(matches!(renaming[2], ExtraRowKind::VerifyAfterCopy(v) if v == initial));

            let moving = transfer_dest_rows(None, None, Some(TransferVerifyRow::Move(initial)));
            assert_eq!(moving.len(), 2);
            assert!(matches!(moving[0], ExtraRowKind::ConflictPolicy(None)));
            assert!(matches!(moving[1], ExtraRowKind::VerifyBeforeSourceDelete(v) if v == initial));
            assert_eq!(moving[1].initial_check(), Some(initial));
            assert!(matches!(moving[1].shape(), ExtraShape::Checkbox));
            assert_eq!(moving[1].text_key(), "op-transfer-verify-move");

            let renaming_move =
                transfer_dest_rows(None, Some("a.txt"), Some(TransferVerifyRow::Move(initial)));
            assert_eq!(renaming_move.len(), 3);
            assert!(
                matches!(renaming_move[2], ExtraRowKind::VerifyBeforeSourceDelete(v) if v == initial)
            );
        }
        let none = transfer_dest_rows(None, None, None);
        assert!(
            !none.iter().any(|kind| matches!(
                kind,
                ExtraRowKind::VerifyAfterCopy(_) | ExtraRowKind::VerifyBeforeSourceDelete(_)
            )),
            "検証の行が出ている"
        );
    }

    /// 検証の確定値は、行があればそのチェック状態、無ければ `None`（#1387）。
    ///
    /// 落ちる条件: 行が無いのに `Some` を返す、または偽を `None` へ畳む（呼び出し側が
    /// 「移動で行が無い」と「外された」を区別できなくなる）。
    #[test]
    fn verify_value_round_trips_the_row() {
        for v in [true, false] {
            assert_eq!(
                verify_value(&transfer_dest_rows(
                    None,
                    None,
                    Some(TransferVerifyRow::Copy(v))
                )),
                Some(v)
            );
            assert_eq!(
                verify_value(&transfer_dest_rows(
                    None,
                    None,
                    Some(TransferVerifyRow::Move(v))
                )),
                Some(v)
            );
        }
        assert_eq!(verify_value(&transfer_dest_rows(None, None, None)), None);
        assert_eq!(verify_value(&[]), None);
    }

    /// 名前欄の確定値は、行が無ければ `None`、行があれば空でも `Some`（#1473）。
    ///
    /// 落ちる条件: 行が無いのに `Some` を返す、または空文字列を `None` へ畳む（呼び出し側が
    /// 「行が無かった」と「空にされた」を区別できなくなる）。
    #[test]
    fn dest_name_value_is_none_without_the_row() {
        assert_eq!(dest_name_value(&transfer_dest_rows(None, None, None)), None);
        assert_eq!(dest_name_value(&[]), None);
        assert_eq!(
            dest_name_value(&transfer_dest_rows(None, Some("a.txt"), None)),
            Some("a.txt".to_string())
        );
        assert_eq!(
            dest_name_value(&[ExtraRowKind::DestName(String::new())]),
            Some(String::new())
        );
        assert_eq!(
            conflict_policy_value(&transfer_dest_rows(
                Some(UnattendedPolicy::KeepBoth),
                Some("a"),
                None
            )),
            Some(UnattendedPolicy::KeepBoth),
            "名前の行が前に並んでも衝突時の値は引ける"
        );
    }

    #[test]
    fn duplicate_rows_are_a_numeric_count_edit_starting_at_one() {
        // #2677: 複製の名前入力が載せるのは複製数の 1 行だけ。数字だけの EDIT で、ラベルを持ち、
        // 初期値は 1（触らずに確定すれば従来どおり 1 個）。読み取りは打たれた文字列のまま。
        // 落ちる条件: 行数がずれる、数字の制限が外れる、初期値が 1 でない、読み戻しが別の行を拾う。
        let rows = duplicate_rows();
        assert_eq!(rows.len(), 1);
        assert!(matches!(
            rows[0].shape(),
            ExtraShape::Edit {
                password: false,
                numeric: true
            }
        ));
        assert!(rows[0].shape().has_label());
        assert_eq!(rows[0].text_key(), "op-duplicate-count-label");
        assert_eq!(rows[0].initial_text(), Some("1"));
        assert_eq!(rows[0].initial_check(), None);
        assert_eq!(
            duplicate_count_value(vec![
                ExtraRowKind::DestName("x".to_string()),
                ExtraRowKind::CopyCount("12".to_string()),
            ]),
            "12"
        );
        assert_eq!(duplicate_count_value(Vec::new()), "");
    }

    /// リンク作成の宛先入力は「種類」コンボと「相対パスで作成」チェックの 2 行固定（#1342）。
    ///
    /// 落ちる条件: 行数がずれる、コンボが編集可能（`CBS_DROPDOWN`）になる、候補数が
    /// `LinkModeChoice::ALL` と合わない、初期選択が渡した `initial` と食い違う。
    #[test]
    fn create_link_rows_are_a_combo_and_a_checkbox() {
        let rows = create_link_rows(crate::domain::link::LinkMode::Symbolic { relative: false });
        assert_eq!(rows.len(), 2);
        assert!(matches!(
            rows[0],
            ExtraRowKind::LinkMode(LinkModeChoice::Symbolic)
        ));
        assert!(matches!(
            rows[0].shape(),
            ExtraShape::Combo { editable: false }
        ));
        assert_eq!(rows[0].items().len(), 2);
        assert_eq!(rows[0].initial_index(), Some(0));
        assert!(matches!(rows[1], ExtraRowKind::RelativeLink(false)));
        assert!(matches!(rows[1].shape(), ExtraShape::Checkbox));
        assert_eq!(rows[1].initial_check(), Some(false));

        let hard = create_link_rows(crate::domain::link::LinkMode::HardOrJunction);
        assert_eq!(hard[0].initial_index(), Some(1));
    }

    /// 「相対パスで作成」チェックは、コンボが `Symbolic` のときだけ `LinkMode` へ畳まれる
    /// （#1342）。`HardOrJunction` のときはチェックの値を無視する。
    #[test]
    fn link_mode_value_folds_the_relative_checkbox_into_symbolic() {
        assert_eq!(
            link_mode_value(&[
                ExtraRowKind::LinkMode(LinkModeChoice::Symbolic),
                ExtraRowKind::RelativeLink(true),
            ]),
            crate::domain::link::LinkMode::Symbolic { relative: true }
        );
        assert_eq!(
            link_mode_value(&[
                ExtraRowKind::LinkMode(LinkModeChoice::HardOrJunction),
                ExtraRowKind::RelativeLink(true),
            ]),
            crate::domain::link::LinkMode::HardOrJunction
        );
        assert_eq!(
            link_mode_value(&[]),
            crate::domain::link::LinkMode::Symbolic { relative: false }
        );
    }

    /// リンク作成の行は、選択項目移動（#1412）と同じチェックボックスの形を借りていても
    /// Shift+Enter の意味づけは持たない（[`move_selection_row`] が名指しで引く行だけが特別）。
    #[test]
    fn create_link_rows_have_no_shift_enter_meaning() {
        let rows = create_link_rows(crate::domain::link::LinkMode::HardOrJunction);
        assert_eq!(move_selection_row(&rows), None);
    }
}
