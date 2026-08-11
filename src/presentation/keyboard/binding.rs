//! chord（修飾キー + 仮想キー）→ Command ID（`IDM_*`）の束縛テーブル（#878）。
//!
//! かつて 3 層（横取り判定 `key_mapping::should_handle_*` / 順序依存パイプライン
//! `handler::dispatch` / 用途別 `match`）へ分散していた「どのキーがどの動作か」を、本テーブル
//! 1 か所へ集約する。[`dispatch`](super::handler::KeyboardHandler) はキー入力から chord を作り、
//! [`command_for`] で Command ID を引いて `WM_COMMAND` 経路（[`command_handler`]）へ合流させる。
//! 横取り判定も [`intercept_in_view`] としてこのテーブルから導出する。
//!
//! これにより「キーの追加・変更が束縛テーブル 1 か所の編集で済む」状態にし、#41（キー
//! カスタマイズ）をこのテーブルの設定ファイル化として実装した。
//!
//! ## 設定ファイルによるカスタマイズ（#41）
//!
//! [`BINDINGS`] は既定の割当（不変の単一ソース）。起動時に [`init_from_config`] が
//! `config.toml` の `[keybindings]`（`"chord" = "コマンド名"`）を既定へ重ね、実効束縛表を
//! [`RESOLVED`] へ 1 度だけ格納する。[`command_for`] / [`intercept_in_view`] は実効表
//! （[`table`]、未初期化時は [`BINDINGS`]）を引く。マージとバリデーションは [`merge`]、
//! chord 文字列のパースは [`parse`] にある。コマンド名 → `(scope, IDM)` の対応は
//! [`COMMAND_CATALOG`] が持つ。
//!
//! [`command_handler`]: crate::presentation::command_handler
//!
//! ## テーブルに載せないキー（特殊段）
//!
//! 次はモード遷移やテキスト消費・フォーカス文脈カスケードで固定 chord→command に馴染まない
//! ため、[`dispatch`](super::handler::KeyboardHandler) 側の特殊段として残す:
//! `/`・`:`・`S`（Omnibar 起動）、インクリメンタルサーチ（英字のテキスト入力）、
//! `Enter`・`Esc`・`Tab`・`Backspace`。また `Shift+Q`（クラウド管理）・`F11`（プレビュー）・
//! `Tab`・`1`〜`4`・`Ctrl+タブ操作` は [`GlobalKeyHandler`] が横取りする（本テーブルの
//! `Ctrl+タブ操作` 束縛は `dispatch` 到達後の実行先の定義）。
//!
//! [`GlobalKeyHandler`]: super::handlers::global::GlobalKeyHandler
//!
//! ## 物理配列の注意（#41 UI 向け設計メモ）
//!
//! [`KEY_COLON`](super::constants::KEY_COLON) / [`KEY_CARET`](super::constants::KEY_CARET) は
//! 仮想キーコード（`VK_OEM_*`）で表現しており、JIS 物理配列前提の刻印（`:` / `^`）を持つ。
//! 同じ `VK_OEM_1` は ANSI 配列では `;` の物理キーに対応するため、#41 のキーカスタマイズ UI で
//! ユーザーへ提示する際は「仮想キーコード」と「物理配列に依存する刻印」を分けて扱う必要がある
//! （本テーブルが持つのは仮想キーコード）。

pub mod merge;
pub mod parse;

use super::constants::*;
use crate::domain::config::AppConfig;
use crate::presentation::command_registry;
use crate::presentation::components::menu;
use std::sync::OnceLock;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DELETE, VK_END, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_HOME, VK_INSERT, VK_LEFT, VK_NEXT,
    VK_PRIOR, VK_RIGHT, VK_SPACE,
};

/// フォーカス文脈。同じ chord がフォーカス位置で別コマンドになる現状を表現する。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// リストビューにフォーカスがある。
    List,
    /// ツリービューにフォーカスがある。
    Tree,
    /// フォーカス非依存（リスト / ツリー両方）。実行先コントローラがフォーカス（`last_focused_pane`）
    /// に応じて対象を選ぶコマンド（削除 / コピー / 移動 / 名前の変更 等）や、表示モード・タブ操作・
    /// `L` / `\` のようにフォーカスに依らないコマンドに使う。
    Any,
}

/// 修飾キー + 仮想キーの組。`ctrl` / `shift` / `alt` は押下有無。
///
/// `alt` 併用キーは `WM_KEYDOWN` ではなく `WM_SYSKEYDOWN` で届くため、受け口は
/// [`KeyEventFilter`](crate::presentation::key_event_filter) 側に別経路がある（#1037）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    /// 仮想キーコード（`VK_*` / [`constants`](super::constants) の `KEY_*`）。
    pub key: u16,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Chord {
    /// 修飾なし。
    const fn plain(key: u16) -> Self {
        Self {
            key,
            ctrl: false,
            shift: false,
            alt: false,
        }
    }
    /// `Shift` のみ。
    const fn shift(key: u16) -> Self {
        Self {
            key,
            ctrl: false,
            shift: true,
            alt: false,
        }
    }
    /// `Ctrl` のみ。
    const fn ctrl(key: u16) -> Self {
        Self {
            key,
            ctrl: true,
            shift: false,
            alt: false,
        }
    }
    /// `Alt` のみ。
    const fn alt(key: u16) -> Self {
        Self {
            key,
            ctrl: false,
            shift: false,
            alt: true,
        }
    }
}

/// 1 束縛: chord × フォーカス文脈 → Command ID（`menu::IDM_*`）。
#[derive(Clone, Debug)]
pub struct Binding {
    pub chord: Chord,
    pub scope: Scope,
    pub command: usize,
}

const fn b(chord: Chord, scope: Scope, command: usize) -> Binding {
    Binding {
        chord,
        scope,
        command,
    }
}

/// ショートカット一覧（#906）でコマンドを束ねる見出し。
///
/// 一覧の並びはこの enum の宣言順で、各カテゴリ内は [`COMMAND_CATALOG`] の宣言順になる。
/// キー割当を持たない分類軸（メニューの節・コマンドパレットの並び）とは独立に、
/// 「キーを覚えるときの探しやすさ」だけで決める。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Category {
    /// 移動・履歴・登録フォルダー・ピン留め。
    Navigation,
    /// ファイル / フォルダーへの操作。
    FileOps,
    /// 選択とマーク。
    Selection,
    /// 表示モード・ペイン・更新・プレビュー。
    View,
    /// タブ操作。
    Tab,
    /// 上のどれにも属さない入力モード・ヘルプ。
    Misc,
}

impl Category {
    /// 見出しの i18n キー（`shortcut-category-*`）。
    pub fn title_key(self) -> &'static str {
        match self {
            Self::Navigation => "shortcut-category-navigation",
            Self::FileOps => "shortcut-category-file-ops",
            Self::Selection => "shortcut-category-selection",
            Self::View => "shortcut-category-view",
            Self::Tab => "shortcut-category-tab",
            Self::Misc => "shortcut-category-misc",
        }
    }

    /// 一覧に出す順（宣言順）。
    pub const ALL: &'static [Category] = &[
        Self::Navigation,
        Self::FileOps,
        Self::Selection,
        Self::View,
        Self::Tab,
        Self::Misc,
    ];
}

/// 1 コマンドの定義: `Command ID` → `(scope, カテゴリ)`。
///
/// `[keybindings]`（#41）でユーザーが値に書けるコマンドの一覧でもある。`scope` は各コマンド
/// 固有で、設定では変更できない（chord のみ差し替え可能）。
///
/// **名前も表示名もここには持たない**——どちらも
/// [`command_registry`](crate::presentation::command_registry) を `command` で引く（#876 の単一
/// レジストリ方針）。ユーザーが設定ファイルへ書くコマンド名は `Command::name` そのもので、
/// パレットに併記される名前と同一である（#1355。かつては snake_case の別名をここに持っており、
/// 同じコマンドが `nav_back`（設定）と `go-back`（パレット）の 2 つの名前で呼ばれていた）。
pub struct CommandSpec {
    /// このコマンドが属するフォーカス文脈。
    pub scope: Scope,
    /// Command ID（`menu::IDM_*`）。
    pub command: usize,
    /// ショートカット一覧での見出し分け（#906）。
    pub category: Category,
}

const fn c(scope: Scope, command: usize, category: Category) -> CommandSpec {
    CommandSpec {
        scope,
        command,
        category,
    }
}

/// 全キー束縛の **既定** 単一ソース（#41 でユーザーがこれを上書きできる）。
///
/// スコープ規則（#878 の忠実再現）:
/// - **Any**: 実行先がフォーカス依存で対象を選ぶ、またはフォーカス非依存のコマンド。
/// - **List**: リストフォーカス時のみ。ツリーでは横取りされるが未束縛のため no-op（現状の
///   「握り潰し」と等価）。`Space` / `Home` / `End` はツリーでブロックされる現状に対応。
/// - **Tree**: ツリーフォーカス時のみで、リストとは別動作（`I` / `A` / `T`）。
pub const BINDINGS: &[Binding] = &[
    // ===== フォーカス非依存（Any）=====
    // ファイル操作（実行先が last_focused_pane で対象を選ぶ、または常に active pane 対象）。
    b(Chord::plain(KEY_K), Scope::Any, menu::IDM_DIR_NEW),
    b(Chord::plain(KEY_N), Scope::Any, menu::IDM_FILE_NEW),
    b(Chord::plain(KEY_X), Scope::Any, menu::IDM_FILE_EXECUTE),
    b(Chord::plain(KEY_B), Scope::Any, menu::IDM_FILE_DUPLICATE),
    b(Chord::plain(KEY_D), Scope::Any, menu::IDM_EDIT_DELETE),
    b(Chord::plain(VK_DELETE.0), Scope::Any, menu::IDM_EDIT_DELETE),
    // 完全削除（#862）。`Shift+Delete` は Explorer 準拠、`Shift+D` はあふw 準拠。どちらも
    // shift 完全一致で先に確定するため、shift フォールバックで通常削除へ落ちなくなる。
    b(
        Chord::shift(VK_DELETE.0),
        Scope::Any,
        menu::IDM_EDIT_DELETE_PERMANENT,
    ),
    b(
        Chord::shift(KEY_D),
        Scope::Any,
        menu::IDM_EDIT_DELETE_PERMANENT,
    ),
    b(Chord::plain(KEY_C), Scope::Any, menu::IDM_EDIT_COPY),
    b(Chord::plain(KEY_M), Scope::Any, menu::IDM_EDIT_MOVE),
    b(Chord::plain(KEY_R), Scope::Any, menu::IDM_EDIT_RENAME),
    // `F2` は Windows 標準の名前変更キー。Explorer と同じく**その場編集**（#899）へ束縛する。
    // `R`・メニューのダイアログ経路は併存で、インラインを開始できないとき（ツリー・複数選択・
    // `..`）は `IDM_EDIT_RENAME` と同じ動作へフォールバックする。
    b(
        Chord::plain(VK_F2.0),
        Scope::Any,
        menu::IDM_EDIT_RENAME_INLINE,
    ),
    b(
        Chord::plain(KEY_Q),
        Scope::Any,
        menu::IDM_TOGGLE_REGISTERED_FOLDER,
    ),
    b(Chord::plain(KEY_CARET), Scope::Any, menu::IDM_PIN_FOLDER),
    b(Chord::plain(KEY_Z), Scope::Any, menu::IDM_EDIT_UNDO),
    b(Chord::plain(KEY_Y), Scope::Any, menu::IDM_EDIT_REDO),
    // 登録ビューアで開く（#855）。FD / あふ流の `V` = View。`X`（関連付け実行）・`E`（編集）
    // とは独立した閲覧専用アプリの枠で、対象はフォーカス中の単一ファイル。
    //
    // この `V` はもともとパスのテキストコピー（#863）が持っていた。#855 は #863 より先に
    // 起票されており、`V` = View は FD / あふ系ファイラーの手癖そのものなので本来の割当へ
    // 戻した。パスコピー（`copy_path` / `copy_name`）は既定キーを失うが、コマンドパレット・
    // コンテキストメニューから実行でき、`[keybindings]` で好きな chord へ割り当て直せる
    // （カタログには残してある）。
    b(Chord::plain(KEY_V), Scope::Any, menu::IDM_FILE_VIEW),
    // ユーザー定義外部コマンドのランチャー（#867）。`X`（関連付け実行）の対として
    // 「登録した外部ツールで実行」を `Shift+X` に置く。明示束縛が必須で、無いと shift
    // フォールバックで `X`（実行）へ落ちる（`Shift+O` / `Shift+D` と同じ事情）。
    b(
        Chord::shift(KEY_X),
        Scope::Any,
        menu::IDM_TOOLS_USER_COMMANDS,
    ),
    // 2 ペインのパス同期（#869）。`Shift+O` は明示束縛が必須で、無いと Shift フォールバックで
    // `O`（逆方向）へ落ちる。
    b(
        Chord::plain(KEY_O),
        Scope::Any,
        menu::IDM_PANE_SYNC_TO_OTHER,
    ),
    b(
        Chord::shift(KEY_O),
        Scope::Any,
        menu::IDM_PANE_SYNC_FROM_OTHER,
    ),
    // 表示モード / Omnibar。
    b(Chord::plain(KEY_1), Scope::Any, menu::IDM_VIEW_SINGLE_PANE),
    b(Chord::plain(KEY_2), Scope::Any, menu::IDM_VIEW_DUAL_PANE),
    b(Chord::plain(KEY_3), Scope::Any, menu::IDM_VIEW_TREE),
    b(Chord::plain(KEY_4), Scope::Any, menu::IDM_OMNIBAR_EDIT),
    // 最新の情報に更新（#1044）。Explorer / 一般的なファイラー標準の `F5`。実行先は
    // メニュー「表示 > 最新の情報に更新」と同じ `IDM_VIEW_REFRESH`（アクティブペインの再列挙）で、
    // ツリーフォーカス時も対象はアクティブペインなので `Any`。
    b(Chord::plain(VK_F5.0), Scope::Any, menu::IDM_VIEW_REFRESH),
    // Quick Look ポップアップの表示切替（#40）。Total Commander / あふ / FD の `F3`（View）に
    // 倣う。`Space` は既に選択トグル（`IDM_SELECT_TOGGLE`）で、あふ / FD 系の操作感の芯なので
    // 奪わない。プレビュー対象は右ペイン版（`F11`）と同じくアクティブペインの選択なので、
    // ツリーフォーカス時にも効くよう `Any`。
    b(Chord::plain(VK_F3.0), Scope::Any, menu::IDM_VIEW_QUICK_LOOK),
    // ショートカット一覧（#906）。Windows 共通のヘルプキー `F1`。一覧はこのテーブル自身から
    // 組み立てるので、ここを含む割当を変えても表示は自動で追随する。フォーカスに依らず開ける
    // よう `Any`（ツリーでも同じダイアログ）。
    b(Chord::plain(VK_F1.0), Scope::Any, menu::IDM_HELP_SHORTCUTS),
    // ナビゲーション。
    b(Chord::plain(KEY_L), Scope::Any, menu::IDM_NAV_GOTO),
    b(
        Chord::shift(KEY_L),
        Scope::Any,
        menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
    ),
    b(Chord::plain(KEY_BACKSLASH), Scope::Any, menu::IDM_NAV_ROOT),
    // 履歴の戻る / 進む（#1037）。Explorer / ブラウザ標準の `Alt+←` / `Alt+→`。実行先は
    // マウスのサイドボタン（#900）と同じ `IDM_NAV_BACK` / `IDM_NAV_FORWARD` で、対象は
    // アクティブペイン。Alt 併用のため `WM_SYSKEYDOWN` 経由で届く（[`intercept_alt_in_view`]）。
    b(Chord::alt(VK_LEFT.0), Scope::Any, menu::IDM_NAV_BACK),
    b(Chord::alt(VK_RIGHT.0), Scope::Any, menu::IDM_NAV_FORWARD),
    // タブ操作（Ctrl 併用。GlobalKeyHandler が横取りして dispatch へ転送する）。
    b(Chord::ctrl(VK_INSERT.0), Scope::Any, menu::IDM_TAB_NEW),
    b(Chord::ctrl(VK_F4.0), Scope::Any, menu::IDM_TAB_CLOSE),
    b(Chord::ctrl(VK_PRIOR.0), Scope::Any, menu::IDM_TAB_PREV),
    b(Chord::ctrl(VK_NEXT.0), Scope::Any, menu::IDM_TAB_NEXT),
    // ===== リストフォーカス専用（List）=====
    b(
        Chord::plain(VK_SPACE.0),
        Scope::List,
        menu::IDM_SELECT_TOGGLE,
    ),
    b(
        Chord::plain(VK_HOME.0),
        Scope::List,
        menu::IDM_SELECT_ALL_TOGGLE,
    ),
    // パターン一括マーク（#860）。`G` で入力、`End` は直前パターンのトグル、`Shift+Home` は反転。
    // `Shift+Home` は明示束縛が必須で、無いと shift フォールバックで `Home`（全マークトグル）へ落ちる。
    // `End` は旧 `IDM_NAV_END_RESERVED`（抑止のみの予約）を置き換える。List 専用なのでツリーでは
    // 未束縛だが、`intercept_in_view` は scope を見ないため既定の末尾移動の抑止は保たれる。
    b(Chord::plain(KEY_G), Scope::List, menu::IDM_MARK_PATTERN),
    b(
        Chord::plain(VK_END.0),
        Scope::List,
        menu::IDM_MARK_PATTERN_TOGGLE,
    ),
    b(Chord::shift(VK_HOME.0), Scope::List, menu::IDM_MARK_INVERT),
    // フォルダ比較マーク（#861）。逆ペインとの差分をまとめてマークする。List 専用
    // （ツリーには比較相手にあたる「逆ペイン」が無い）。
    b(Chord::plain(KEY_W), Scope::List, menu::IDM_COMPARE_MARK),
    b(Chord::plain(KEY_E), Scope::List, menu::IDM_FILE_EDIT),
    b(Chord::plain(KEY_I), Scope::List, menu::IDM_FILE_INFO),
    b(Chord::plain(KEY_A), Scope::List, menu::IDM_FILE_PROPERTIES),
    b(Chord::plain(KEY_T), Scope::List, menu::IDM_FILE_TIMESTAMP),
    b(Chord::plain(KEY_P), Scope::List, menu::IDM_FILE_COMPRESS),
    b(Chord::plain(KEY_U), Scope::List, menu::IDM_FILE_EXTRACT),
    b(
        Chord::shift(KEY_C),
        Scope::List,
        menu::IDM_TRANSFER_REGISTERED_COPY,
    ),
    b(
        Chord::shift(KEY_M),
        Scope::List,
        menu::IDM_TRANSFER_REGISTERED_MOVE,
    ),
    // ===== ツリーフォーカス専用（Tree、リストと別動作）=====
    b(Chord::plain(KEY_I), Scope::Tree, menu::IDM_TREE_INFO),
    b(Chord::plain(KEY_A), Scope::Tree, menu::IDM_TREE_ATTRIBUTES),
    b(Chord::plain(KEY_T), Scope::Tree, menu::IDM_TREE_TIMESTAMP),
];

/// 設定ファイル `[keybindings]` の値に書けるコマンド名の正典（#41）。
///
/// [`BINDINGS`] に現れる **各コマンド 1 件**（`delete` のように 2 chord を持つコマンドも
/// カタログ上は 1 件）。`I` / `A` / `T` はリスト版とツリー版で別コマンド（別 IDM）のため
/// `info` / `tree_info` のように別名で個別に載せる。名前は snake_case で安定させる。
///
/// **ドキュメント同期**: ここの `name` はユーザー向けに `config.toml.example` の
/// `[keybindings]` 節（コマンド名一覧）へ手書きで複製されている。名前の追加・変更・削除時は
/// そちらも追随すること（`catalog_names_documented_in_example` テストが example との
/// 一致を機械的に検証する）。`docs/specs/operations/keyboard.md` は一覧を持たず
/// example を参照するのみ。
pub const COMMAND_CATALOG: &[CommandSpec] = &[
    // ===== フォーカス非依存（Any）=====
    c(Scope::Any, menu::IDM_DIR_NEW, Category::FileOps),
    c(Scope::Any, menu::IDM_FILE_NEW, Category::FileOps),
    c(Scope::Any, menu::IDM_FILE_EXECUTE, Category::FileOps),
    c(Scope::Any, menu::IDM_FILE_VIEW, Category::FileOps),
    c(Scope::Any, menu::IDM_TOOLS_USER_COMMANDS, Category::FileOps),
    c(Scope::Any, menu::IDM_FILE_DUPLICATE, Category::FileOps),
    c(Scope::Any, menu::IDM_EDIT_DELETE, Category::FileOps),
    c(
        Scope::Any,
        menu::IDM_EDIT_DELETE_PERMANENT,
        Category::FileOps,
    ),
    c(Scope::Any, menu::IDM_EDIT_COPY, Category::FileOps),
    c(Scope::Any, menu::IDM_EDIT_MOVE, Category::FileOps),
    c(Scope::Any, menu::IDM_EDIT_RENAME, Category::FileOps),
    c(Scope::Any, menu::IDM_EDIT_RENAME_INLINE, Category::FileOps),
    c(
        Scope::Any,
        menu::IDM_TOGGLE_REGISTERED_FOLDER,
        Category::Navigation,
    ),
    c(Scope::Any, menu::IDM_PIN_FOLDER, Category::Navigation),
    c(Scope::Any, menu::IDM_EDIT_UNDO, Category::FileOps),
    c(Scope::Any, menu::IDM_EDIT_REDO, Category::FileOps),
    // パス / 名前のテキストコピー（#863）。#855 で `V` / `Shift+V` をビューアへ明け渡した
    // ため**既定キーを持たない**が、カタログには残す（`[keybindings]` で割り当て直せる）。
    c(Scope::Any, menu::IDM_COPY_PATH, Category::FileOps),
    c(Scope::Any, menu::IDM_COPY_NAME, Category::FileOps),
    c(Scope::Any, menu::IDM_PANE_SYNC_TO_OTHER, Category::View),
    c(Scope::Any, menu::IDM_PANE_SYNC_FROM_OTHER, Category::View),
    c(Scope::Any, menu::IDM_VIEW_SINGLE_PANE, Category::View),
    c(Scope::Any, menu::IDM_VIEW_DUAL_PANE, Category::View),
    c(Scope::Any, menu::IDM_VIEW_TREE, Category::View),
    c(Scope::Any, menu::IDM_OMNIBAR_EDIT, Category::Navigation),
    c(Scope::Any, menu::IDM_VIEW_REFRESH, Category::View),
    c(Scope::Any, menu::IDM_VIEW_QUICK_LOOK, Category::View),
    c(Scope::Any, menu::IDM_NAV_GOTO, Category::Navigation),
    c(
        Scope::Any,
        menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
        Category::Navigation,
    ),
    c(Scope::Any, menu::IDM_NAV_ROOT, Category::Navigation),
    c(Scope::Any, menu::IDM_NAV_BACK, Category::Navigation),
    c(Scope::Any, menu::IDM_NAV_FORWARD, Category::Navigation),
    c(Scope::Any, menu::IDM_TAB_NEW, Category::Tab),
    c(Scope::Any, menu::IDM_TAB_CLOSE, Category::Tab),
    c(Scope::Any, menu::IDM_TAB_PREV, Category::Tab),
    c(Scope::Any, menu::IDM_TAB_NEXT, Category::Tab),
    c(Scope::Any, menu::IDM_HELP_SHORTCUTS, Category::Misc),
    // ===== リストフォーカス専用（List）=====
    c(Scope::List, menu::IDM_SELECT_TOGGLE, Category::Selection),
    c(
        Scope::List,
        menu::IDM_SELECT_ALL_TOGGLE,
        Category::Selection,
    ),
    c(Scope::List, menu::IDM_MARK_PATTERN, Category::Selection),
    c(
        Scope::List,
        menu::IDM_MARK_PATTERN_TOGGLE,
        Category::Selection,
    ),
    c(Scope::List, menu::IDM_MARK_INVERT, Category::Selection),
    c(Scope::List, menu::IDM_COMPARE_MARK, Category::Selection),
    c(Scope::List, menu::IDM_FILE_EDIT, Category::FileOps),
    c(Scope::List, menu::IDM_FILE_INFO, Category::FileOps),
    c(Scope::List, menu::IDM_FILE_PROPERTIES, Category::FileOps),
    c(Scope::List, menu::IDM_FILE_TIMESTAMP, Category::FileOps),
    c(Scope::List, menu::IDM_FILE_COMPRESS, Category::FileOps),
    c(Scope::List, menu::IDM_FILE_EXTRACT, Category::FileOps),
    // 分割 / 結合（#868）。使う頻度が低いので**既定キーを持たない**が、`copy_path` /
    // `copy_name` と同じくカタログには載せる（`[keybindings]` で好きなキーを割り当てられる）。
    // 常設の入口はツールメニューとコマンドパレット。
    c(Scope::List, menu::IDM_FILE_SPLIT, Category::FileOps),
    c(Scope::List, menu::IDM_FILE_JOIN, Category::FileOps),
    c(
        Scope::List,
        menu::IDM_TRANSFER_REGISTERED_COPY,
        Category::FileOps,
    ),
    c(
        Scope::List,
        menu::IDM_TRANSFER_REGISTERED_MOVE,
        Category::FileOps,
    ),
    // ===== ツリーフォーカス専用（Tree、リストと別動作）=====
    //
    // 一覧では「フォルダーツリー」という別カテゴリを作らず、リスト版と同じ
    // [`Category::FileOps`] に並べる。`scope` が `Any` でないコマンドには一覧側が
    // 「どこにフォーカスがあるとき効くか」の注記を付けるため、`I` / `A` / `T` がリスト版と
    // ツリー版の 2 行として、注記付きで並ぶ形になる（同じキーが文脈で別動作になる、という
    // 一番伝えたい事実がそのまま出る）。
    c(Scope::Tree, menu::IDM_TREE_INFO, Category::FileOps),
    c(Scope::Tree, menu::IDM_TREE_ATTRIBUTES, Category::FileOps),
    c(Scope::Tree, menu::IDM_TREE_TIMESTAMP, Category::FileOps),
];

/// #1355 以前に `config.toml` の `[keybindings]` で使えた旧コマンド名。
///
/// コマンド名を [`command_registry`](crate::presentation::command_registry) の一意な名前へ
/// 一本化した際、綴りまで変わった 24 件。既存の設定ファイルを黙って壊さないため、
/// [`spec_for_name`] は現行名で引けなかったときだけここも見る。
///
/// `delete_permanent` のように区切り文字しか違わない旧名はここに要らない——引き当ては
/// [`command_registry::by_name`] が `-` / `_` を無視して行うため、自動的に一致する。
/// **この表は増やさない**（新しいコマンドは最初から現行名で書く）。
const DEPRECATED_COMMAND_NAMES: &[(&str, usize)] = &[
    (
        "toggle_registered_folder",
        menu::IDM_TOGGLE_REGISTERED_FOLDER,
    ),
    ("pane_sync_to_other", menu::IDM_PANE_SYNC_TO_OTHER),
    ("pane_sync_from_other", menu::IDM_PANE_SYNC_FROM_OTHER),
    ("view_single_pane", menu::IDM_VIEW_SINGLE_PANE),
    ("view_dual_pane", menu::IDM_VIEW_DUAL_PANE),
    ("view_tree", menu::IDM_VIEW_TREE),
    ("omnibar_edit", menu::IDM_OMNIBAR_EDIT),
    ("quick_look", menu::IDM_VIEW_QUICK_LOOK),
    ("nav_goto", menu::IDM_NAV_GOTO),
    (
        "registered_folders_dialog",
        menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
    ),
    ("nav_root", menu::IDM_NAV_ROOT),
    ("nav_back", menu::IDM_NAV_BACK),
    ("nav_forward", menu::IDM_NAV_FORWARD),
    ("tab_new", menu::IDM_TAB_NEW),
    ("tab_close", menu::IDM_TAB_CLOSE),
    ("tab_prev", menu::IDM_TAB_PREV),
    ("tab_next", menu::IDM_TAB_NEXT),
    ("shortcuts_help", menu::IDM_HELP_SHORTCUTS),
    ("info", menu::IDM_FILE_INFO),
    ("registered_copy", menu::IDM_TRANSFER_REGISTERED_COPY),
    ("registered_move", menu::IDM_TRANSFER_REGISTERED_MOVE),
    ("tree_info", menu::IDM_TREE_INFO),
    ("tree_attributes", menu::IDM_TREE_ATTRIBUTES),
    ("tree_timestamp", menu::IDM_TREE_TIMESTAMP),
];

/// `config.toml` の `[keybindings]` に書かれたコマンド名から [`CommandSpec`] を引く（#41）。
///
/// 現行のコマンド名（[`command_registry::by_name`]）で引き、見つからなければ
/// [`DEPRECATED_COMMAND_NAMES`] を見る。どちらも区切り（`-` / `_`）と大文字小文字を無視する
/// ——旧名を新しい綴り方に直しただけの `nav-back` のような書き方を弾かないため。
/// キー割当を持てないコマンド（[`COMMAND_CATALOG`] に無い id）は `None`——名前が実在しても
/// scope が決まらないため。
pub fn spec_for_name(name: &str) -> Option<&'static CommandSpec> {
    let id = command_registry::by_name(name).map(|c| c.id).or_else(|| {
        let q = command_registry::normalize_word(name);
        DEPRECATED_COMMAND_NAMES
            .iter()
            .find(|(old, _)| command_registry::normalize_word(old) == q)
            .map(|&(_, id)| id)
    })?;
    COMMAND_CATALOG.iter().find(|s| s.command == id)
}

/// [`CommandSpec`] のコマンド名（設定ファイル・ショートカット一覧で使う識別子）。
///
/// レジストリ未掲載の id は空文字を返すが、`every_catalog_command_is_in_the_registry` が
/// その状態を許さない。
pub fn name_of(spec: &CommandSpec) -> &'static str {
    command_registry::by_id(spec.command).map_or("", |c| c.name)
}

/// 実効束縛表。[`init_from_config`] が起動時に 1 度だけ設定する。未設定時は [`BINDINGS`]
/// （既定）を使う（テストや設定なし起動）。
static RESOLVED: OnceLock<Vec<Binding>> = OnceLock::new();

/// 実効束縛表を引く。[`RESOLVED`] が設定済みならそれを、無ければ既定 [`BINDINGS`] を返す。
///
/// ショートカット一覧（#906）はここを読むので、`config.toml` で再割当されたキーが
/// そのまま一覧に出る（既定表 [`BINDINGS`] を直接読むと設定が反映されない）。
pub fn effective() -> &'static [Binding] {
    RESOLVED.get().map(|v| v.as_slice()).unwrap_or(BINDINGS)
}

/// [`effective`] の内部向け別名（本モジュール内の呼び出し箇所を短く保つため）。
fn table() -> &'static [Binding] {
    effective()
}

/// `[keybindings]` が名指ししたユーザー定義コマンドのエイリアス（#1344）。slot 順。
///
/// [`RESOLVED`] と対で [`init_from_config`] が設定する。押下時の解決に使う
/// （[`user_command_alias`]）。
static USER_ALIASES: OnceLock<Vec<String>> = OnceLock::new();

/// 起動時に `config.toml` の `[keybindings]` を既定へ重ね、実効束縛表を確定する（#41）。
///
/// [`main`](crate) の config ロード直後に 1 度だけ呼ぶ。2 度目以降の呼び出しは無視される
/// （[`OnceLock`] のため）。マージ結果の警告は [`merge::build_effective`] が `log::warn!` する。
pub fn init_from_config(config: &AppConfig) {
    let merge::Effective {
        table,
        user_aliases,
    } = merge::build_effective(config);
    let _ = RESOLVED.set(table);
    let _ = USER_ALIASES.set(user_aliases);
}

/// 名指し帯（[`menu::USER_ALIAS_CMD_FIRST`]）の id から、`[keybindings]` に書かれていた
/// ユーザー定義コマンドのエイリアスを引く（#1344）。帯の外の id は `None`。
///
/// **ここが返すのはエイリアス文字列までで、どの登録かは決めない。** 実行側がその時点の
/// 設定から引き直すことで、設定ダイアログでの並べ替えに追随する。
pub fn user_command_alias(command: usize) -> Option<&'static str> {
    let slot = menu::user_alias_cmd_slot(command)?;
    USER_ALIASES.get()?.get(slot).map(String::as_str)
}

/// `chord` の完全一致を、`scope` 専用 → `Any` の順で、与えられた束縛表から引く。
fn lookup_exact(table: &[Binding], chord: Chord, scope: Scope) -> Option<usize> {
    table
        .iter()
        .find(|b| b.chord == chord && b.scope == scope)
        .or_else(|| {
            table
                .iter()
                .find(|b| b.chord == chord && b.scope == Scope::Any)
        })
        .map(|b| b.command)
}

/// `chord`（フォーカス `scope`）に束縛された Command ID を引く。
///
/// 完全一致が無ければ、修飾を段階的に外して再試行する（**修飾フォールバック**）:
/// `完全一致 → Shift を外す → Ctrl を外す → 両方外す`。これにより旧 dispatch の忠実再現:
/// - **Shift フォールバック**: `Shift+C/M/L` のような shift 専用束縛は完全一致で先に確定しつつ、
///   その他のコマンドキー（`K` 等）は shift を無視する。例: `Shift+K` は `K`（新規フォルダー）へ、
///   ツリーの `Shift+C` は List 専用の登録転送に一致せず `C`（コピー）へ。
/// - **Ctrl フォールバック**: 旧 dispatch は非英字コマンドキー（`Space/Home/End/Delete/1..4/\`）を
///   vkey のみで処理し Ctrl を無視していた。`Ctrl+Delete`＝削除・`Ctrl+Space`＝選択トグル・
///   `Ctrl+1`＝単一ペイン等をそのまま維持する。英字の `Ctrl` 併用は本関数の手前で検索が消費する
///   ため到達せず、`Ctrl` 専用のタブ操作（`Ctrl+Insert` 等）は完全一致で先に確定するため壊れない。
///
/// フォールバックは修飾を**外すだけ**で足さないため、単独キー（`Insert` 単独等）が `Ctrl` 専用束縛
/// （`Ctrl+Insert`）を誤って引くことはない。
///
/// **`Alt` は外さない**（#1037）。外すと `Alt+K` が `K`（新規フォルダー）に化け、メニューバーの
/// ニーモニック（`Alt`+英字）を全部奪ってしまう。同じ理由で、`Ctrl+Alt`+英字（国際配列の AltGr）が
/// 素の英字コマンドへ落ちることも無くなる。
pub fn command_for(chord: Chord, scope: Scope) -> Option<usize> {
    command_for_in(table(), chord, scope)
}

/// [`command_for`] の本体。引く束縛表を明示的に受け取る（テスト・[`init_from_config`] 前の
/// マージ結果検証で、グローバルな [`RESOLVED`] を触らずに引けるようにするため）。
fn command_for_in(table: &[Binding], chord: Chord, scope: Scope) -> Option<usize> {
    let relaxations = [
        chord,
        Chord {
            shift: false,
            ..chord
        },
        Chord {
            ctrl: false,
            ..chord
        },
        Chord {
            ctrl: false,
            shift: false,
            ..chord
        },
    ];
    relaxations
        .into_iter()
        .find_map(|c| lookup_exact(table, c, scope))
}

/// このキーをリスト / ツリービューのフォーカス時に横取り（コントロール既定を抑止して dispatch へ
/// 送る）すべきか。**非 Ctrl・非 Alt 束縛が 1 つでもあるキー**を対象にする。
///
/// Ctrl 専用束縛（タブ操作の `Insert` / `F4` / `PageUp` / `PageDown`）は除外する。これらの単独
/// 押下はコントロールのページ移動等に使わせ、Ctrl 併用は [`GlobalKeyHandler`] が横取りするため。
///
/// Alt 専用束縛（履歴移動の `←` / `→`、#1037）も除外する。本関数を引くのは `WM_KEYDOWN` 経路
/// （[`should_handle_in_list_view`]）で、そこには Alt 併用キーが来ない。含めてしまうと修飾なしの
/// `←` / `→` までコントロール既定（列移動・展開/折りたたみ）から奪ってしまう。Alt 併用側の
/// 横取りは [`intercept_alt_in_view`] が担う。
///
/// [`GlobalKeyHandler`]: super::handlers::global::GlobalKeyHandler
/// [`should_handle_in_list_view`]: super::key_mapping::should_handle_in_list_view
pub fn intercept_in_view(vkey: u16) -> bool {
    table()
        .iter()
        .any(|b| b.chord.key == vkey && !b.chord.ctrl && !b.chord.alt)
}

/// Omnibar / アドレスバーに入力中でも実行してよいコマンド（#906）。
///
/// 束縛テーブルへ到達するのは [`KeyEventFilter`] がリスト / ツリーへ振り分けたときだけで、
/// アドレスバー編集中や Omnibar の各モード（フィルタ / 検索 / マーク / コマンド）では専用
/// ハンドラが受けて終わる。ここに載せたコマンドだけは [`GlobalKeyHandler`] が**フォーカス判定
/// より手前**で拾い、それらの入力欄でも効くようにする。
///
/// ヘルプは「今どこにいるか分からなくなったとき」に引くものなので、入力欄で手が止まった
/// ときこそ効いてほしい。逆に更新（`F5`）やその場編集（`F2`）をここへ足すと、パスを打っている
/// 最中に一覧が動いたり編集が始まったりするため載せない。
///
/// # 唯一の例外: ビュー内インラインリネーム（#899 / #1050）
///
/// 名前をその場編集している最中だけは、[`KeyEventFilter`] がこの段より**さらに手前**で
/// 打ち切る。モーダルの生成でフォーカスが移った瞬間に EDIT が `WM_KILLFOCUS`
/// （`wparam` ≠ NULL）を受け、`inline_edit` の**確定経路**へ入ってしまうため（実測: EDIT が
/// 破棄される。名前を打った状態なら**その改名が確定する**）。ヘルプを見ようとしただけで改名が
/// 走るのは、`F1` が効かないことより悪い。非アクティブ化と同じ「park」で凌ぐ手もあるが、
/// ダイアログを閉じた後の復帰先はメインウィンドウなので、park の戻し役
/// （`refocus_if_parked`＝一覧の `WM_SETFOCUS` が起点）に載らない。
///
/// [`KeyEventFilter`]: crate::presentation::key_event_filter
pub const FOCUS_INDEPENDENT_COMMANDS: &[usize] = &[menu::IDM_HELP_SHORTCUTS];

/// この `chord` が入力欄にフォーカスがあっても横取りしてよいコマンドを引くなら、その
/// Command ID（#906）。
///
/// **ファンクションキーに限る。** [`FOCUS_INDEPENDENT_COMMANDS`] のコマンドは #41 で任意の
/// chord へ再割当できてしまうため、コマンドの照合だけでは足りない。`shortcuts_help` を `K` や
/// `Space` へ割り当てた利用者が、アドレスバーにその文字を打てなくなる。文字を生まないキー
/// （`F1`〜`F24`）に絞れば、再割当しても入力欄の打鍵を奪わない——その場合ヘルプはリスト /
/// ツリーからだけ開く（従来どおりの経路）ことになる。
pub fn focus_independent_command_for(chord: Chord) -> Option<usize> {
    if !is_function_key(chord.key) {
        return None;
    }
    let command = command_for(chord, Scope::Any)?;
    FOCUS_INDEPENDENT_COMMANDS
        .contains(&command)
        .then_some(command)
}

/// `F1`〜`F24`（文字を生まないキー）か。
fn is_function_key(vkey: u16) -> bool {
    (VK_F1.0..=VK_F1.0 + 23).contains(&vkey)
}

/// このキーを **`Alt` 併用**（`WM_SYSKEYDOWN`）でリスト / ツリービューから横取りすべきか（#1037）。
///
/// [`intercept_in_view`] の Alt 版で、Alt 束縛のあるキーだけを対象にする。該当キーは
/// [`KeyEventFilter`](crate::presentation::key_event_filter) がメインウィンドウへ転送し、
/// [`dispatch`](super::handler::KeyboardHandler) が `alt` 込みの chord で
/// [`command_for`] を引く（scope 別の解決はそちらの担当）。
pub fn intercept_alt_in_view(vkey: u16) -> bool {
    table().iter().any(|b| b.chord.key == vkey && b.chord.alt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_command_keys_resolve_in_both_scopes() {
        // フォーカス非依存キーはリスト / ツリー双方で同じ Command ID。
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(KEY_K), scope),
                Some(menu::IDM_DIR_NEW)
            );
            assert_eq!(
                command_for(Chord::plain(KEY_D), scope),
                Some(menu::IDM_EDIT_DELETE)
            );
            assert_eq!(
                command_for(Chord::plain(VK_DELETE.0), scope),
                Some(menu::IDM_EDIT_DELETE)
            );
        }
    }

    /// 完全削除（#862）。`Shift+Delete` / `Shift+D` は shift 完全一致で恒久削除へ確定し、
    /// 修飾なしの `Delete` / `D` は従来どおりごみ箱送りのまま。
    #[test]
    fn shift_delete_maps_to_permanent_delete() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::shift(VK_DELETE.0), scope),
                Some(menu::IDM_EDIT_DELETE_PERMANENT)
            );
            assert_eq!(
                command_for(Chord::shift(KEY_D), scope),
                Some(menu::IDM_EDIT_DELETE_PERMANENT)
            );
            assert_eq!(
                command_for(Chord::plain(VK_DELETE.0), scope),
                Some(menu::IDM_EDIT_DELETE)
            );
            assert_eq!(
                command_for(Chord::plain(KEY_D), scope),
                Some(menu::IDM_EDIT_DELETE)
            );
        }
    }

    #[test]
    fn scope_specific_keys_differ_by_focus() {
        // I / A / T はリストとツリーで別コマンド。
        assert_eq!(
            command_for(Chord::plain(KEY_I), Scope::List),
            Some(menu::IDM_FILE_INFO)
        );
        assert_eq!(
            command_for(Chord::plain(KEY_I), Scope::Tree),
            Some(menu::IDM_TREE_INFO)
        );
        assert_eq!(
            command_for(Chord::plain(KEY_A), Scope::List),
            Some(menu::IDM_FILE_PROPERTIES)
        );
        assert_eq!(
            command_for(Chord::plain(KEY_A), Scope::Tree),
            Some(menu::IDM_TREE_ATTRIBUTES)
        );
    }

    #[test]
    fn list_only_keys_are_unbound_in_tree() {
        // E / P / U / Space / Home はリスト専用。ツリーでは未束縛（＝握り潰し no-op）。
        for key in [KEY_E, KEY_P, KEY_U, VK_SPACE.0, VK_HOME.0] {
            assert!(command_for(Chord::plain(key), Scope::List).is_some());
            assert_eq!(command_for(Chord::plain(key), Scope::Tree), None);
        }
    }

    #[test]
    fn shift_fallback_preserves_ignored_shift() {
        // Shift 専用束縛のないキーは shift を無視する（Shift+K = 新規フォルダー）。
        assert_eq!(
            command_for(Chord::shift(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    #[test]
    fn shift_specific_bindings_win_over_fallback() {
        // Shift+C / Shift+M はリストで登録転送。ツリーでは List 専用に一致せず C/M（コピー/移動）へ。
        assert_eq!(
            command_for(Chord::shift(KEY_C), Scope::List),
            Some(menu::IDM_TRANSFER_REGISTERED_COPY)
        );
        assert_eq!(
            command_for(Chord::shift(KEY_M), Scope::List),
            Some(menu::IDM_TRANSFER_REGISTERED_MOVE)
        );
        assert_eq!(
            command_for(Chord::shift(KEY_C), Scope::Tree),
            Some(menu::IDM_EDIT_COPY)
        );
        assert_eq!(
            command_for(Chord::shift(KEY_M), Scope::Tree),
            Some(menu::IDM_EDIT_MOVE)
        );
    }

    /// パターン一括マーク（#860）。`G` / `End` / `Shift+Home` はリスト専用で、ツリーでは未束縛。
    #[test]
    fn mark_keys_are_bound_in_the_list_scope_only() {
        for (chord, id) in [
            (Chord::plain(KEY_G), menu::IDM_MARK_PATTERN),
            (Chord::plain(VK_END.0), menu::IDM_MARK_PATTERN_TOGGLE),
            (Chord::shift(VK_HOME.0), menu::IDM_MARK_INVERT),
        ] {
            assert_eq!(command_for(chord, Scope::List), Some(id));
            assert_eq!(command_for(chord, Scope::Tree), None);
        }
    }

    /// フォルダ比較マーク（#861）。`W` はリスト専用（ツリーには比較相手の逆ペインが無い）。
    #[test]
    fn compare_mark_key_is_bound_in_the_list_scope_only() {
        assert_eq!(
            command_for(Chord::plain(KEY_W), Scope::List),
            Some(menu::IDM_COMPARE_MARK)
        );
        assert_eq!(command_for(Chord::plain(KEY_W), Scope::Tree), None);
    }

    /// `Shift+Home`（マーク反転）は明示束縛。無いと shift フォールバックで `Home`
    /// （全マークトグル）へ落ち、反転が全解除になってしまう。
    #[test]
    fn shift_home_does_not_fall_back_to_select_all_toggle() {
        assert_eq!(
            command_for(Chord::shift(VK_HOME.0), Scope::List),
            Some(menu::IDM_MARK_INVERT)
        );
        assert_eq!(
            command_for(Chord::plain(VK_HOME.0), Scope::List),
            Some(menu::IDM_SELECT_ALL_TOGGLE)
        );
    }

    /// `End` はリスト専用束縛になったが、横取り判定は scope を見ないため、ツリーでも
    /// コントロール既定の末尾移動は抑止されたまま（旧 `IDM_NAV_END_RESERVED` の役割）。
    #[test]
    fn end_is_still_intercepted_in_the_view() {
        assert!(intercept_in_view(VK_END.0));
    }

    /// 履歴の戻る / 進む（#1037）。`Alt+←` / `Alt+→` はフォーカス非依存で、修飾なしの
    /// `←` / `→` はコントロール既定（列移動・展開/折りたたみ）のまま未束縛。
    #[test]
    fn alt_arrows_are_bound_to_history_navigation() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::alt(VK_LEFT.0), scope),
                Some(menu::IDM_NAV_BACK)
            );
            assert_eq!(
                command_for(Chord::alt(VK_RIGHT.0), scope),
                Some(menu::IDM_NAV_FORWARD)
            );
            assert_eq!(command_for(Chord::plain(VK_LEFT.0), scope), None);
            assert_eq!(command_for(Chord::plain(VK_RIGHT.0), scope), None);
        }
        // WM_KEYDOWN 経路の横取りには載せない（載せると素の ←/→ をコントロールから奪う）。
        // Alt 併用（WM_SYSKEYDOWN）側だけが横取り対象。
        assert!(!intercept_in_view(VK_LEFT.0));
        assert!(!intercept_in_view(VK_RIGHT.0));
        assert!(intercept_alt_in_view(VK_LEFT.0));
        assert!(intercept_alt_in_view(VK_RIGHT.0));
        // Alt 束縛の無いコマンドキーは Alt 経路の横取り対象にならない。
        assert!(!intercept_alt_in_view(KEY_K));
    }

    /// 修飾フォールバックは `Alt` を**外さない**（#1037）。外すと `Alt`+英字がメニューバーの
    /// ニーモニックを奪い、`Ctrl+Alt`+英字（国際配列の AltGr）も素の英字コマンドへ化ける。
    #[test]
    fn alt_is_never_relaxed_away() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(command_for(Chord::alt(KEY_K), scope), None);
            assert_eq!(command_for(Chord::alt(VK_DELETE.0), scope), None);
            let ctrl_alt_k = Chord {
                key: KEY_K,
                ctrl: true,
                shift: false,
                alt: true,
            };
            assert_eq!(command_for(ctrl_alt_k, scope), None);
        }
    }

    /// 最新の情報に更新（#1044）。`F5` はフォーカス非依存で、修飾フォールバックにより
    /// `Ctrl+F5` / `Shift+F5` も同じ更新コマンドへ落ちる（Explorer と同じ体感）。
    /// 横取り対象でもあること（リストの既定へ素通しさせない）を併せて押さえる。
    #[test]
    fn f5_is_bound_to_refresh_in_both_scopes() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(VK_F5.0), scope),
                Some(menu::IDM_VIEW_REFRESH)
            );
            assert_eq!(
                command_for(Chord::ctrl(VK_F5.0), scope),
                Some(menu::IDM_VIEW_REFRESH)
            );
            assert_eq!(
                command_for(Chord::shift(VK_F5.0), scope),
                Some(menu::IDM_VIEW_REFRESH)
            );
        }
        assert!(intercept_in_view(VK_F5.0));
    }

    /// Quick Look（#40）。`F3` はフォーカス非依存で、対象は右ペイン版（`F11`）と同じく
    /// アクティブペインの選択。横取り対象でもあること（ビューの既定へ素通しさせない）を併せて押さえる。
    #[test]
    fn f3_is_bound_to_quick_look_in_both_scopes() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(VK_F3.0), scope),
                Some(menu::IDM_VIEW_QUICK_LOOK)
            );
        }
        assert!(intercept_in_view(VK_F3.0));
    }

    /// ショートカット一覧（#906）。`F1` は Windows 共通のヘルプキーで、フォーカスに依らず
    /// 同じダイアログを開く。横取り対象でもあること（ビューの既定へ素通しさせない）を併せて押さえる。
    #[test]
    fn f1_is_bound_to_the_shortcut_help_in_both_scopes() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(VK_F1.0), scope),
                Some(menu::IDM_HELP_SHORTCUTS)
            );
        }
        assert!(intercept_in_view(VK_F1.0));
        // `Ctrl`+英字（インクリメンタルサーチ予約）に抵触しない選択であることの明示。
        assert!(!parse::is_reserved(Chord::plain(VK_F1.0)));
    }

    /// テキスト入力中でも効かせるコマンド（#906）。`F1` だけが [`GlobalKeyHandler`] の
    /// フォーカス非依存段へ抜け、他のファンクションキー束縛は抜けない。
    ///
    /// [`GlobalKeyHandler`]: super::handlers::global::GlobalKeyHandler
    #[test]
    fn only_the_help_key_is_focus_independent() {
        assert_eq!(
            focus_independent_command_for(Chord::plain(VK_F1.0)),
            Some(menu::IDM_HELP_SHORTCUTS)
        );
        // 修飾フォールバックで Ctrl / Shift 併用も同じコマンドへ落ちる。
        assert_eq!(
            focus_independent_command_for(Chord::ctrl(VK_F1.0)),
            Some(menu::IDM_HELP_SHORTCUTS)
        );
        // 他のファンクションキー束縛は許可リストに無いので抜けない（入力欄で更新やその場編集が
        // 走らない）。
        for key in [VK_F2.0, VK_F3.0, VK_F5.0] {
            assert_eq!(focus_independent_command_for(Chord::plain(key)), None);
        }
        // 文字を生むキーは、たとえ許可リストのコマンドを引いても抜けない（#41 の再割当対策）。
        assert!(!is_function_key(KEY_K));
        assert!(!is_function_key(VK_SPACE.0));
        assert!(is_function_key(VK_F1.0));
    }

    /// 許可リストのコマンドは既定表に実在する（宙に浮いた id を持たない）。
    #[test]
    fn focus_independent_commands_are_bound() {
        for &command in FOCUS_INDEPENDENT_COMMANDS {
            assert!(
                BINDINGS.iter().any(|b| b.command == command),
                "許可リストの id={command} に対応する既定束縛が無い"
            );
        }
    }

    /// Quick Look の起動キーに `Space` を使わなかったこと（#40）の回帰。`Space` は あふ / FD 系の
    /// 選択トグルのままで、`Shift+Space` / `Ctrl+Space` も修飾フォールバックでそこへ落ちる。
    /// Quick Look がこのキーを奪っていたら落ちる。
    #[test]
    fn space_still_toggles_selection_after_quick_look() {
        for chord in [
            Chord::plain(VK_SPACE.0),
            Chord::shift(VK_SPACE.0),
            Chord::ctrl(VK_SPACE.0),
        ] {
            assert_eq!(
                command_for(chord, Scope::List),
                Some(menu::IDM_SELECT_TOGGLE)
            );
        }
    }

    #[test]
    fn shift_l_is_registered_dialog_in_both_scopes() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::shift(KEY_L), scope),
                Some(menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG)
            );
            assert_eq!(
                command_for(Chord::plain(KEY_L), scope),
                Some(menu::IDM_NAV_GOTO)
            );
        }
    }

    #[test]
    fn tab_ops_need_ctrl() {
        assert_eq!(
            command_for(Chord::ctrl(VK_INSERT.0), Scope::List),
            Some(menu::IDM_TAB_NEW)
        );
        // Ctrl なしのタブ操作キーは未束縛（コントロール既定へ）。修飾フォールバックは修飾を
        // 外すだけで足さないため、単独 Insert が Ctrl+Insert 束縛を誤って引くことはない。
        assert_eq!(command_for(Chord::plain(VK_INSERT.0), Scope::List), None);
        assert_eq!(command_for(Chord::plain(VK_PRIOR.0), Scope::List), None);
    }

    #[test]
    fn ctrl_fallback_preserves_non_alpha_commands() {
        // 旧 dispatch は非英字コマンドキーを vkey のみで処理し Ctrl を無視していた。
        // Ctrl+Delete=削除 / Ctrl+Space=選択トグル / Ctrl+Home=全選択 / Ctrl+1=単一ペイン /
        // Ctrl+\=ルート を維持する。
        let ctrl = |key| Chord {
            key,
            ctrl: true,
            shift: false,
            alt: false,
        };
        assert_eq!(
            command_for(ctrl(VK_DELETE.0), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
        assert_eq!(
            command_for(ctrl(VK_SPACE.0), Scope::List),
            Some(menu::IDM_SELECT_TOGGLE)
        );
        assert_eq!(
            command_for(ctrl(VK_HOME.0), Scope::List),
            Some(menu::IDM_SELECT_ALL_TOGGLE)
        );
        assert_eq!(
            command_for(ctrl(KEY_1), Scope::List),
            Some(menu::IDM_VIEW_SINGLE_PANE)
        );
        assert_eq!(
            command_for(ctrl(KEY_BACKSLASH), Scope::List),
            Some(menu::IDM_NAV_ROOT)
        );
        // Ctrl 専用のタブ操作は完全一致が優先され、フォールバックで別コマンドに化けない。
        assert_eq!(
            command_for(ctrl(VK_INSERT.0), Scope::List),
            Some(menu::IDM_TAB_NEW)
        );
        // Ctrl+Shift も修飾を外して束縛へ到達する。`Delete` は Shift 専用束縛（完全削除、#862）を
        // 持つため、Shift を外した `Ctrl+Delete` に一致が無く、次に Ctrl を外した `Shift+Delete`
        // ＝完全削除へ落ちる。Shift 付きが完全削除という規則と一致する（そもそも Ctrl+Shift+Delete
        // は OS が横取りするため実機では到達しない）。
        let ctrl_shift_delete = Chord {
            key: VK_DELETE.0,
            ctrl: true,
            shift: true,
            alt: false,
        };
        assert_eq!(
            command_for(ctrl_shift_delete, Scope::List),
            Some(menu::IDM_EDIT_DELETE_PERMANENT)
        );
        // Shift を持たない `Ctrl+Space` 等は従来どおり plain コマンドへ到達する。
        let ctrl_shift_space = Chord {
            key: VK_SPACE.0,
            ctrl: true,
            shift: true,
            alt: false,
        };
        assert_eq!(
            command_for(ctrl_shift_space, Scope::List),
            Some(menu::IDM_SELECT_TOGGLE)
        );
    }

    #[test]
    fn intercept_covers_command_keys_but_not_ctrl_tab_ops() {
        // 非 Ctrl 束縛のあるキーは横取り対象。
        for key in [
            KEY_K,
            KEY_D,
            KEY_C,
            KEY_A,
            KEY_I,
            KEY_E,
            KEY_Q,
            KEY_CARET,
            KEY_Z,
            KEY_L,
            KEY_BACKSLASH,
            KEY_1,
            VK_SPACE.0,
            VK_HOME.0,
            VK_END.0,
            VK_DELETE.0,
        ] {
            assert!(intercept_in_view(key), "key {key:#x} should be intercepted");
        }
        // Ctrl 専用のタブ操作キー（単独押下）は横取りしない。
        for key in [VK_PRIOR.0, VK_NEXT.0] {
            assert!(!intercept_in_view(key), "key {key:#x} must pass through");
        }
    }

    #[test]
    fn viewer_key_resolves_in_both_scopes() {
        // `V` はフォーカス非依存（#855）。対象の選び方はコントローラー側がフォーカスで決める。
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(KEY_V), scope),
                Some(menu::IDM_FILE_VIEW)
            );
            // `Shift+V` は明示束縛を持たないので、修飾フォールバックで `V` へ落ちる
            // （`Shift+K` → 新規フォルダーと同じ）。#863 の名前コピーは既定キーを失ったので、
            // ここで別コマンドへ分かれることは無い。
            assert_eq!(
                command_for(Chord::shift(KEY_V), scope),
                Some(menu::IDM_FILE_VIEW)
            );
        }
        // 横取り対象（リストの型入力へ流さない）。
        assert!(intercept_in_view(KEY_V));
    }

    #[test]
    fn path_copy_commands_have_no_default_binding() {
        // パス / 名前 / フォルダーパスのコピー（#863）はメニュー・パレット専用。
        //
        // `V` / `Shift+V` は #855 でビューアへ明け渡した。既定キーは無いが、カタログには
        // 残っているので `[keybindings]` で好きな chord へ割り当て直せる（そちらは
        // catalog_entries_point_at_real_commands と `catalog_names_documented_in_example`
        // が担保する）。ここは「既定表へ戻っていないこと」だけを見る。
        for command in [
            menu::IDM_COPY_PATH,
            menu::IDM_COPY_NAME,
            menu::IDM_COPY_PARENT_PATH,
        ] {
            assert!(
                !BINDINGS.iter().any(|b| b.command == command),
                "コマンド {command} に既定キーが復活している"
            );
        }
    }

    #[test]
    fn pane_sync_keys_resolve_in_both_scopes() {
        // O / Shift+O はフォーカス非依存（#869）。同期はアクティブペイン基準で、ツリーに
        // フォーカスがあっても同じコマンドになる。
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(KEY_O), scope),
                Some(menu::IDM_PANE_SYNC_TO_OTHER)
            );
            // Shift 専用束縛が完全一致で先に決まり、修飾フォールバックで O（逆方向）へ落ちない。
            assert_eq!(
                command_for(Chord::shift(KEY_O), scope),
                Some(menu::IDM_PANE_SYNC_FROM_OTHER)
            );
        }
        // 横取り対象（リストの型入力へ流さない）。
        assert!(intercept_in_view(KEY_O));
    }

    /// 既定表の **全件** を表として引き直す（#895）。上の各テストは意味のある代表 chord を
    /// 個別に押さえるが、ここは「表に載っている束縛は必ず自分自身を引き当てる」ことを全件で
    /// 保証する。同じ chord を後から重ねて先頭の束縛を影に隠してしまう追加をここで検出する。
    #[test]
    fn every_default_binding_resolves_to_itself() {
        for bnd in BINDINGS {
            let scopes: &[Scope] = match bnd.scope {
                // フォーカス非依存の束縛は、リスト / ツリーどちらのフォーカスでも同じコマンド。
                Scope::Any => &[Scope::List, Scope::Tree],
                Scope::List => &[Scope::List],
                Scope::Tree => &[Scope::Tree],
            };
            for scope in scopes {
                assert_eq!(
                    command_for(bnd.chord, *scope),
                    Some(bnd.command),
                    "既定束縛 {:?} (scope={:?}) が scope={:?} で自分自身を引けない",
                    bnd.chord,
                    bnd.scope,
                    scope
                );
            }
        }
    }

    /// 未割当 chord は Command を引かず、横取り対象にもならない（#895）。
    /// 横取りだけして dispatch に処理が無いと、キーが無反応で飲み込まれる（no-op）ことになる。
    #[test]
    fn unbound_chords_fall_through_to_the_control() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_BACK, VK_DOWN, VK_F6, VK_F7, VK_LEFT, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
        };
        for key in [
            VK_UP.0,
            VK_DOWN.0,
            VK_LEFT.0,
            VK_RIGHT.0,
            VK_RETURN.0,
            VK_TAB.0,
            VK_BACK.0,
            VK_F6.0,
            VK_F7.0,
            KEY_F,
        ] {
            for scope in [Scope::List, Scope::Tree] {
                assert_eq!(
                    command_for(Chord::plain(key), scope),
                    None,
                    "key {key:#x} は未割当のはず"
                );
            }
            assert!(
                !intercept_in_view(key),
                "key {key:#x} は横取りせずコントロール既定へ渡すべき"
            );
        }
    }

    /// `Ctrl`+英字はインクリメンタルサーチの予約（#895 / 既存方針の回帰ガード）。
    /// 既定表がこの領域を一切使わず、設定ファイルからも割り当てられないことを A–Z 全件で押さえる。
    #[test]
    fn ctrl_alpha_is_reserved_for_incremental_search() {
        for bnd in BINDINGS {
            assert!(
                !(bnd.chord.ctrl && (0x41..=0x5A).contains(&bnd.chord.key)),
                "既定束縛 {:?} が Ctrl+英字（インクリメンタルサーチ予約）を奪っている",
                bnd.chord
            );
        }
        for key in 0x41..=0x5Au16 {
            for shift in [false, true] {
                let chord = Chord {
                    key,
                    ctrl: true,
                    shift,
                    alt: false,
                };
                assert!(
                    parse::is_reserved(chord),
                    "{chord:?} は設定ファイルからも割り当て不可であるべき"
                );
            }
        }
    }

    #[test]
    fn catalog_covers_every_default_binding() {
        // 既定表の各束縛は (scope, command) がカタログに 1 件以上ある（設定でその
        // コマンド名を指定して再割当できる）。
        for bnd in BINDINGS {
            assert!(
                COMMAND_CATALOG
                    .iter()
                    .any(|s| s.scope == bnd.scope && s.command == bnd.command),
                "既定束縛 (scope={:?}, cmd={}) に対応するカタログ項目が無い",
                bnd.scope,
                bnd.command
            );
        }
    }

    #[test]
    fn catalog_entries_point_at_real_commands() {
        // カタログの各コマンドは実在する Command ID を指す（宙に浮いた名前を作らない）。
        //
        // **既定キーを持つことまでは要求しない**（#855）。`copy_path` / `copy_name` は
        // `V` / `Shift+V` をビューアへ明け渡して既定キーを失ったが、`[keybindings]` で
        // 割り当て直せるようカタログには残っている。ここで既定表への出現を強制すると、
        // 「既定キーを外す」＝「二度と割り当てられなくする」になってしまう。
        // 一覧（#906）側は `cheat_sheet::bound_entry` がキー無しの行を落とすので追随不要。
        for spec in COMMAND_CATALOG {
            assert!(
                menu::ALL_MENU_IDS.iter().any(|(_, id)| *id == spec.command),
                "カタログの Command ID {} が menu.rs に無い",
                spec.command
            );
        }
    }

    /// カタログの各コマンドはレジストリにコマンド名を持つ（#1355）。
    ///
    /// 名前はもうここには無く [`command_registry`] 側にしかない。未登録の id を載せると、
    /// `[keybindings]` から指す手段が無いコマンドが静かに増える。
    #[test]
    fn every_catalog_command_is_in_the_registry() {
        for spec in COMMAND_CATALOG {
            let name = name_of(spec);
            assert!(
                !name.is_empty(),
                "id={} が command_registry に無くコマンド名を引けない",
                spec.command
            );
            assert_eq!(
                spec_for_name(name).map(|s| s.command),
                Some(spec.command),
                "'{name}' が自分自身を引き当てない"
            );
        }
    }

    /// 同じコマンドを 2 度カタログへ載せていないこと。
    ///
    /// 名前の一意性はレジストリ側（`aliases_are_globally_unique`）が担保するので、ここは
    /// id の重複だけを見る（同じ id が 2 行あると scope の解決が宣言順まかせになる）。
    #[test]
    fn catalog_commands_are_unique() {
        for (i, a) in COMMAND_CATALOG.iter().enumerate() {
            for b in &COMMAND_CATALOG[i + 1..] {
                assert_ne!(
                    a.command, b.command,
                    "id={} がカタログに重複掲載されている",
                    a.command
                );
            }
        }
    }

    #[test]
    fn catalog_names_documented_in_example() {
        // #41 nit: `[keybindings]` の「使えるコマンド名一覧」は COMMAND_CATALOG の手書き複製。
        // 名前を追加/リネーム/削除した際に config.toml.example が静かに古くなるドリフトを、
        // 各カタログ名が example に空白区切りトークンとして現れることの検証で機械的に防ぐ。
        // （include_str! はこのソースファイルからの相対パスでコンパイル時に解決される。）
        let example = include_str!("../../../config.toml.example");
        let tokens: std::collections::HashSet<&str> = example.split_whitespace().collect();
        for spec in COMMAND_CATALOG {
            let name = name_of(spec);
            assert!(
                tokens.contains(name),
                "コマンド名 '{name}' が config.toml.example の一覧に無い（リネーム時は example も更新）"
            );
        }
    }

    // ===== 旧コマンド名の互換（#1355）=====

    /// #1355 以前の設定ファイルがそのまま動く。区切りを打ち直した綴りも同じく引ける。
    #[test]
    fn deprecated_names_still_resolve() {
        for &(old, id) in DEPRECATED_COMMAND_NAMES {
            assert_eq!(
                spec_for_name(old).map(|s| s.command),
                Some(id),
                "旧コマンド名 '{old}' が引けない"
            );
            let hyphenated = old.replace('_', "-");
            assert_eq!(
                spec_for_name(&hyphenated).map(|s| s.command),
                Some(id),
                "旧コマンド名 '{hyphenated}' が引けない"
            );
        }
    }

    /// 旧名が現行のコマンド名 / エイリアスを覆い隠さないこと。
    ///
    /// 旧名は現行名で引けなかったときだけ見るので優先順では負けるが、綴りが現行の語空間と
    /// 衝突していると「設定ファイルとパレットで同じ語が別コマンドを指す」ことになる。
    /// **コマンド名だけでなくエイリアスまで見る**——`info` のように旧名がそのまま現行の
    /// エイリアスになっている語が実在するため（同じコマンドを指すぶんには問題ない）。
    #[test]
    fn deprecated_names_do_not_shadow_current_names() {
        for &(old, id) in DEPRECATED_COMMAND_NAMES {
            let q = command_registry::normalize_word(old);
            for c in command_registry::COMMANDS {
                let hit = std::iter::once(c.name)
                    .chain(c.aliases.iter().copied())
                    .any(|w| command_registry::normalize_word(w) == q);
                assert!(
                    !hit || c.id == id,
                    "旧名 '{old}' が別コマンド '{}' の語空間と衝突している",
                    c.name
                );
            }
        }
    }

    /// 区切り文字だけの違いは互換表に載せない（[`command_registry::by_name`] が吸収する）。
    #[test]
    fn separator_only_renames_need_no_compatibility_entry() {
        assert_eq!(
            spec_for_name("delete_permanent").map(|s| s.command),
            Some(menu::IDM_EDIT_DELETE_PERMANENT)
        );
        assert_eq!(
            spec_for_name("delete-permanent").map(|s| s.command),
            Some(menu::IDM_EDIT_DELETE_PERMANENT)
        );
        for &(old, _) in DEPRECATED_COMMAND_NAMES {
            assert!(
                command_registry::by_name(old).is_none(),
                "'{old}' は区切り違いで引けるので互換表から外せる"
            );
        }
    }

    /// キー割当を持てないコマンド（カタログ非掲載）は引けない。
    #[test]
    fn registry_only_commands_are_not_bindable() {
        assert!(command_registry::by_name("about").is_some());
        assert!(
            spec_for_name("about").is_none(),
            "カタログに無いコマンドへキーを割り当てられてはいけない"
        );
    }

    #[test]
    fn no_default_binding_is_reserved() {
        // 最重要不変条件（#41）: 既定表のどの chord も予約キーに該当してはならない。
        // 該当すると merge が起動時にその既定束縛を自己排除し、既定キーが機能喪失する。
        // is_reserved に条件を足した場合・既定表にキーを足した場合の衝突をここで機械的に防ぐ。
        for bnd in BINDINGS {
            assert!(
                !parse::is_reserved(bnd.chord),
                "既定束縛 {:?} が予約キーに該当している",
                bnd.chord
            );
        }
    }

    #[test]
    fn no_key_has_both_scoped_and_any_for_same_chord() {
        // command_for の一意性保証: 同一 chord に scope 専用と Any が同居しない。
        for bs in BINDINGS {
            if bs.scope == Scope::Any {
                continue;
            }
            let clash = BINDINGS
                .iter()
                .any(|o| o.scope == Scope::Any && o.chord == bs.chord);
            assert!(!clash, "chord {:?} は scope 専用と Any が競合", bs.chord);
        }
    }
}
