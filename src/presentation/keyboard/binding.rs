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
//! [`BINDINGS`] は既定の割当（不変の単一ソース）。[`reload_from_config`] が
//! `config.toml` の `[keybindings]`（`"chord" = "コマンド名"`）を既定へ重ね、実効束縛表を
//! [`RUNTIME`] へ格納する（起動時と、設定ダイアログの OK のたび。#1409）。[`command_for`] / [`intercept_in_view`] は実効表
//! （[`table`]、未初期化時は [`BINDINGS`]）を引く。マージとバリデーションは [`merge`]、
//! chord 文字列のパースは [`parse`] にある。コマンド名 → `(scope, IDM)` の対応は
//! [`command_registry`] が持つ（#1530。かつては本モジュールの `COMMAND_CATALOG` という
//! 別表が持っており、そこに載っていない 49 コマンドはキーを割り当てられなかった）。
//!
//! [`command_handler`]: crate::presentation::command_handler
//!
//! ## テーブルに載せないキー（特殊段）
//!
//! 次はモード遷移やテキスト消費・フォーカス文脈カスケードで固定 chord→command に馴染まない
//! ため、[`dispatch`](super::handler::KeyboardHandler) 側の特殊段として残す:
//! `/`・`:`・`S`（Omnibar 起動）、インクリメンタルサーチ（英字のテキスト入力）、
//! `Enter`・`Esc`・`Tab`・`Backspace`。また `Tab`・`1`〜`3`・`Ctrl+タブ操作` は
//! [`GlobalKeyHandler`] が横取りする（本テーブルの `Ctrl+タブ操作` 束縛は `dispatch` 到達後の
//! 実行先の定義）。`Shift+Q`（クラウド管理）の直書きは #2585 で撤去した。
//!
//! インクリメンタルサーチの起動修飾は既定で `Shift`（正方向）/`Ctrl+Shift`（逆方向）だが、
//! `config.toml` の `[incremental_search]`（#1380）で `Ctrl`/`Alt` 等へ変更できる
//! （[`IncrementalSearchKeys`]）。予約範囲（[`parse::is_reserved_with`]）はこの実効値に追随する。
//! 正方向の既定は #2585 で `Ctrl` から `Shift` へ移し（#2584 の新割当表）、`Shift` 段にあった
//! 既定束縛を `Ctrl` 段へ退避した（[`LEGACY_SHIFT_FALLBACKS`]）。割り当てていない `Ctrl`+英字は
//! 素の英字へフォールバックせず、何もしない（[`relaxations`]）。
//!
//! [`GlobalKeyHandler`]: super::handlers::global::GlobalKeyHandler
//!
//! ## 物理配列の注意（#41 UI 向け設計メモ）
//!
//! [`KEY_COLON`](super::constants::KEY_COLON) / [`KEY_CARET`](super::constants::KEY_CARET) は
//! 仮想キーコード（`VK_OEM_*`）で表現しており、JIS 物理配列前提の刻印（`:` / `^`）を持つ。
//! 同じ `VK_OEM_1` は ANSI 配列では `;` の物理キーに対応するため、#41 のキーカスタマイズ UI で
//! ユーザーへ提示する際は「仮想キーコード」と「物理配列に依存する刻印」を分けて扱う必要がある
//! （本テーブルが持つのは仮想キーコード）。刻印だけでなく**物理位置もずれる**:
//! `VK_OEM_7` は JIS では上段の `^`、US ではホーム段の `'` である。
//!
//! ## 二段ストローク（#1351）
//!
//! `"X K" = "cmd"` のように 1 打目（プレフィックス）と 2 打目を空白で区切って書ける（2 打まで）。
//! [`Binding::then`] が `Some` の束縛がそれで、`chord` が 1 打目を表す。
//!
//! - 単打の引き当て（[`command_for`] / [`focus_independent_command_for`]）は `then` が `None` の
//!   束縛だけを見る。二段束縛が単打として動くことはない。
//! - プレフィックスかは [`is_prefix`]（完全一致のみ・修飾フォールバックなし）、2 打目の解決は
//!   [`sequence_command`]（[`command_for`] と同じ修飾フォールバック。`Alt` は外さない）。
//! - 横取りレーンは 1 打目の chord で判定するので、プレフィックスもその修飾のレーンで横取りされる。
//!   素通し集合キーの完全一致レーン（[`intercept_exact_in_view`]）は単打の完全一致に加えて
//!   プレフィックスの完全一致も拾う。
//! - 同じ 1 打目の単打束縛とは共存しない（プレフィックスが勝つ。[`merge`] が掃除する）。
//!
//! 1 打目を押した後の保留状態（2 打目待ち・取消・タイムアウト）は dispatch 側の責務（M3）。
//!
//! ## 配列別の既定（#1529）
//!
//! [`BINDINGS`] は JIS 前提の既定。配列で差が出るキーだけを [`layout_moves`] の差分表で
//! 載せ替える（既定表を配列ごとに丸ごと 2 本持たない）。配列は初回起動時に判定して
//! `config.toml` の `keyboard_layout` へ保存され、[`merge::build_effective`] が
//! `[keybindings]` を重ねる**前**に差分を当てる（利用者の明示指定が最後に勝つ）。
//! 差が出るのは実質 `^`（ピン留め）だけで、`:` は特殊段が `Shift` を見ないので US でも
//! `;` / `:` のどちらでも届き、`/` と `\` は US でも同じ刻印。

pub mod keymap_draft;
pub mod merge;
pub mod parse;

use super::constants::*;
use crate::domain::config::{AppConfig, KeyboardLayout};
use crate::presentation::command_registry;
use crate::presentation::components::menu;
use crate::presentation::components::toolbar::commands::{self, CommandBarLayout};
use std::sync::{Arc, RwLock};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DELETE, VK_DOWN, VK_END, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_HOME, VK_INSERT,
    VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_SPACE,
};

/// フォーカス文脈と一覧の見出し。定義はコマンド定義と同居させてある（#1530）ので、
/// ここでは束縛テーブル側の呼び出しを短く保つために再エクスポートする。
pub use crate::presentation::command_registry::{Category, Scope};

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
    /// `Ctrl+Shift`。
    const fn ctrl_shift(key: u16) -> Self {
        Self {
            key,
            ctrl: true,
            shift: true,
            alt: false,
        }
    }

    /// この chord の修飾が `m` と**完全一致**するか（ctrl/alt/shift 3 つとも一致）。
    fn modifiers_match(&self, m: Modifiers) -> bool {
        self.ctrl == m.ctrl && self.shift == m.shift && self.alt == m.alt
    }
}

/// `Ctrl`/`Shift`/`Alt` の押下有無（キーを含まない修飾だけの組。#1380）。
///
/// インクリメンタルサーチの起動修飾（[`IncrementalSearchKeys`]）が持つ値。[`Chord`] との違いは
/// キーを持たないこと——インクリメンタルサーチは修飾 + A〜Z の**どの英字でも**起動するため、
/// 特定のキーと結びつけない形で表す。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

/// 1 束縛: chord × フォーカス文脈 → Command ID（`menu::IDM_*`）。
#[derive(Clone, Debug)]
pub struct Binding {
    pub chord: Chord,
    pub scope: Scope,
    pub command: usize,
    /// 横取りの 5 レーン（`intercept_*_in_view`）のうち vkey 単位の 4 本（無修飾・`Shift`・
    /// `Ctrl`・`Alt`）が `scope` を見るか（#1351）。残る完全一致レーン（`intercept_exact_in_view`）
    /// はこの値に依らず、常に chord の完全一致を `scope` 専用 → `Any` の順で引く
    /// （`lookup_exact`）。
    ///
    /// 既定表と平らな `[keybindings]` は `false`（レーンは vkey 単位で scope を見ない——ツリーで
    /// `List` 専用の `Space` / `Home` を握り潰す現行挙動）。`[keybindings.list]` /
    /// `[keybindings.tree]` の束縛だけが `true` で、反対側のビューでは横取りせずコントロール既定へ
    /// 素通しする。`true` の束縛は `scope` が `Any` にならない。
    pub strict_scope: bool,
    /// 二段ストロークの 2 打目（#1351）。`Some` なら `chord` は**プレフィックス**（1 打目）で、
    /// 単打の引き当て（[`command_for`] 等）はこの束縛を見ない。引くのは [`sequence_command`] /
    /// [`is_prefix`] だけ。既定表は全て `None`。
    pub then: Option<Chord>,
}

const fn b(chord: Chord, scope: Scope, command: usize) -> Binding {
    Binding {
        chord,
        scope,
        command,
        strict_scope: false,
        then: None,
    }
}

impl Binding {
    /// 横取りレーンで、この束縛が `scope` のビューに対して有効か。`strict_scope` でなければ
    /// 常に真（従来どおり scope を見ない）。
    fn lane_applies(&self, scope: Scope) -> bool {
        !self.strict_scope || self.scope == scope
    }
}

/// 全キー束縛の **既定** 単一ソース（#41 でユーザーがこれを上書きできる）。
///
/// スコープ規則（#878 の忠実再現）:
/// - **Any**: 実行先がフォーカス依存で対象を選ぶ、またはフォーカス非依存のコマンド。
/// - **List**: リストフォーカス時のみ。ツリーでは横取りされるが未束縛のため no-op（現状の
///   「握り潰し」と等価）。`Space` / `Home` はツリーでブロックされる現状に対応。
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
    // 完全削除（#862）。`Shift+Delete` は Explorer 準拠で、shift 完全一致で先に確定するため
    // shift フォールバックで通常削除へ落ちない。英字側はあふw 準拠の `Shift+D` だったが、#2585 で
    // `Shift`+英字をインクリメンタルサーチへ明け渡したので `Ctrl+D` へ移した（削除の `D` を保つ）。
    b(
        Chord::shift(VK_DELETE.0),
        Scope::Any,
        menu::IDM_EDIT_DELETE_PERMANENT,
    ),
    b(
        Chord::ctrl(KEY_D),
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
    // 取り消し / やり直し。かつては単押しの `Z` / `Y` だったが、誤打で Undo が走るのを避けるため
    // 外し（#2586）、`Ctrl+Z` / `Ctrl+Y` へ一本化した（#2587）。
    b(Chord::ctrl(KEY_Z), Scope::Any, menu::IDM_EDIT_UNDO),
    b(Chord::ctrl(KEY_Y), Scope::Any, menu::IDM_EDIT_REDO),
    // OS クリップボードとの受け渡し（#872 / #873。キーは #2587）。ペイン間転送の `C` / `M` とは
    // 別動作で、Explorer と同じ文字を当てる。コピー / 切り取りは `FollowsFocus`（ツリーでは
    // 選んだノードが対象）、貼り付けの宛先はメニューと同じくアクティブペインのカレント。
    b(Chord::ctrl(KEY_C), Scope::Any, menu::IDM_CLIPBOARD_COPY),
    b(Chord::ctrl(KEY_X), Scope::Any, menu::IDM_CLIPBOARD_CUT),
    b(Chord::ctrl(KEY_V), Scope::Any, menu::IDM_CLIPBOARD_PASTE),
    // 登録ビューアーで開く（#855）。FD / あふ流の `V` = View。`X`（関連付け実行）・`E`（編集）
    // とは独立した閲覧専用アプリの枠で、対象はフォーカス中の単一ファイル。
    //
    // この `V` はもともとパスのテキストコピー（#863）が持っていた。#855 は #863 より先に
    // 起票されており、`V` = View は FD / あふ系ファイラーの手癖そのものなので本来の割当へ
    // 戻した。パスコピー（`copy_path` / `copy_name`）は既定キーを失うが、コマンドパレット・
    // コンテキストメニューから実行でき、`[keybindings]` で好きな chord へ割り当て直せる
    // （カタログには残してある）。
    b(Chord::plain(KEY_V), Scope::Any, menu::IDM_FILE_VIEW),
    // ユーザー定義外部コマンドのランチャー（#867）。#2585 までは `X`（関連付け実行）の対として
    // `Shift+X` に置いていた。`Shift`+英字をインクリメンタルサーチへ明け渡したので `Ctrl+U`
    // （User commands）へ移した——`Ctrl+X` は切り取り（#2587）へ渡す。
    b(
        Chord::ctrl(KEY_U),
        Scope::Any,
        menu::IDM_TOOLS_USER_COMMANDS,
    ),
    // 2 ペインのパス同期（#869）。逆向きは #2585 で `Shift+O` から `Ctrl+O` へ移した（`O` と対で
    // 覚えられる）。
    b(
        Chord::plain(KEY_O),
        Scope::Any,
        menu::IDM_PANE_SYNC_TO_OTHER,
    ),
    b(
        Chord::ctrl(KEY_O),
        Scope::Any,
        menu::IDM_PANE_SYNC_FROM_OTHER,
    ),
    // 表示モード。数字段は `1` / `2` / `3` の 3 つで意味が揃っている。
    //
    // アドレスバーへのフォーカス（`focus-address-bar`）は #1526 で既定キー `4` を手放した。
    // 同じ数字段にありながら表示モード切替と意味が異なり、`L`（移動先ダイアログ）とも目的が
    // 重なると #1379 の棚卸しで判断した。キーボードからの到達手段は `Tab` / `Shift+Tab` の
    // 巡回（#1532。立ち寄ると編集モードになる）とコマンドパレット（#1526 で `in_palette` を
    // 立てた）で、`[keybindings]` からは `focus-address-bar` として割り当て直せる（#1530）。
    b(Chord::plain(KEY_1), Scope::Any, menu::IDM_VIEW_SINGLE_PANE),
    b(Chord::plain(KEY_2), Scope::Any, menu::IDM_VIEW_DUAL_PANE),
    b(Chord::plain(KEY_3), Scope::Any, menu::IDM_VIEW_TREE),
    // 最新の情報に更新（#1044）。Explorer / 一般的なファイラー標準の `F5`。実行先は
    // メニュー「表示 > 最新の情報に更新」と同じ `IDM_VIEW_REFRESH`（アクティブペインの再列挙）で、
    // ツリーフォーカス時も対象はアクティブペインなので `Any`。
    b(Chord::plain(VK_F5.0), Scope::Any, menu::IDM_VIEW_REFRESH),
    // プレビューペインの表示切替（#795 / #1531）。Total Commander / あふ / FD の `F3`（View）に
    // 倣う。`Space` は既に選択トグル（`IDM_SELECT_TOGGLE`）で、あふ / FD 系の操作感の芯なので
    // 奪わない。プレビュー対象はアクティブペインの選択なので、ツリーフォーカス時にも効くよう `Any`。
    //
    // #1531 以前は `F3` が Quick Look ポップアップ、`F11` が右ペインで、生成経路が同じものを
    // 器違いで 2 キーに割いていた。ポップアップを廃してこの 1 キーへ寄せ、`F11` は予約からも
    // 外して未割当にした（`[keybindings]` で `"F11" = "preview"` と書けば従来の手癖に戻せる）。
    b(Chord::plain(VK_F3.0), Scope::Any, menu::IDM_VIEW_PREVIEW),
    // ショートカット一覧（#906）。Windows 共通のヘルプキー `F1`。一覧はこのテーブル自身から
    // 組み立てるので、ここを含む割当を変えても表示は自動で追随する。フォーカスに依らず開ける
    // よう `Any`（ツリーでも同じダイアログ）。
    b(Chord::plain(VK_F1.0), Scope::Any, menu::IDM_HELP_SHORTCUTS),
    // ターミナルをここで開く（#877 / #1494）。Dolphin の Tools > Open Terminal に倣った
    // `Shift+F4`。対象はアクティブペインのカレントフォルダーなので、ツリーにフォーカスがあっても
    // 同じ挙動でよく `Any`。
    //
    // #1379 の棚卸しで決めた「単押しの英数字は配らない・`Shift` 段とファンクション段から取る」の
    // 最初の適用で、**単押しの `F4` は空きのまま残す**。それが成り立つのは横取りの `Shift` レーン
    // （[`intercept_shift_in_view`]）があるからで、レーンが無いと単押し `F4` まで飲み込まれて
    // #1576 で素通しへ戻した意味が消える。
    b(
        Chord::shift(VK_F4.0),
        Scope::Any,
        menu::IDM_TOOLS_OPEN_TERMINAL,
    ),
    // 対ペインへのフォーカス一発切替（#1404）。`F6` は Windows 共通の「ペイン間移動」キー。
    // ツリーにフォーカスがあっても同じ挙動（対ペインへ移るだけ）でよいため `Any`。
    b(
        Chord::plain(VK_F6.0),
        Scope::Any,
        menu::IDM_PANE_FOCUS_OTHER,
    ),
    // ナビゲーション。
    b(Chord::plain(KEY_L), Scope::Any, menu::IDM_NAV_GOTO),
    // アドレスバーへのフォーカス（#2587）。#1526 で `4` を外したとき「代替キーは別途検討」と
    // していた分で、ブラウザー / Explorer と同じ `Ctrl+L`。
    b(Chord::ctrl(KEY_L), Scope::Any, menu::IDM_OMNIBAR_EDIT),
    // 検索モード（#2587）。`S` は残し、Explorer / ブラウザーと同じ `Ctrl+F` を 2 本目の入口にする。
    b(Chord::ctrl(KEY_F), Scope::Any, menu::IDM_OMNIBAR_SEARCH),
    // 登録フォルダー一覧。#2585 で `Shift+L` から `Ctrl+B`（Bookmarks）へ移した。`Ctrl+L` は
    // アドレスバーへ渡し（#2587）、`Alt+D` は「ディレクトリ(&D)」メニューのニーモニックなので使えない。
    b(
        Chord::ctrl(KEY_B),
        Scope::Any,
        menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
    ),
    b(Chord::plain(KEY_BACKSLASH), Scope::Any, menu::IDM_NAV_ROOT),
    // 履歴の戻る / 進む（#1037）。Explorer / ブラウザー標準の `Alt+←` / `Alt+→`。実行先は
    // マウスのサイドボタン（#900）と同じ `IDM_NAV_BACK` / `IDM_NAV_FORWARD` で、対象は
    // アクティブペイン。Alt 併用のため `WM_SYSKEYDOWN` 経由で届く（[`intercept_alt_in_view`]）。
    b(Chord::alt(VK_LEFT.0), Scope::Any, menu::IDM_NAV_BACK),
    b(Chord::alt(VK_RIGHT.0), Scope::Any, menu::IDM_NAV_FORWARD),
    // 履歴の一覧ポップアップ（#1389）。同じ完全一致レーン。
    b(
        Chord::alt(VK_DOWN.0),
        Scope::Any,
        menu::IDM_NAV_HISTORY_LIST,
    ),
    // 前後の有効ドライブへの巡回（#1491）。あふw と同じ `Ctrl+←` / `Ctrl+→`。
    //
    // 矢印は素通し集合（[`is_pass_through_key`]）なので、この 2 行が効くのは**完全一致レーン**
    // [`intercept_exact_in_view`]（#1575）を通ってのことで、`Ctrl` レーンではない。だから
    // 単押しの `←`/`→`・`Shift+←`（範囲選択）・`Ctrl+Shift+←` はどれも巻き込まず、
    // コントロール既定のまま残る（`pass_through_lane_only_steals_the_exact_drive_cycle_chords`）。
    //
    // `Ctrl` 段を選んだのは #1379 の 2 原則の両方に沿うため: 修飾 + 英字ではないので恒久予約
    // （原則 2）に触れず、稀少な単押し / `Shift` 段（原則 1 で配れない帯）も消費しない。
    //
    // [`is_pass_through_key`]: crate::presentation::keyboard::key_mapping::is_pass_through_key
    b(Chord::ctrl(VK_LEFT.0), Scope::Any, menu::IDM_NAV_PREV_DRIVE),
    b(
        Chord::ctrl(VK_RIGHT.0),
        Scope::Any,
        menu::IDM_NAV_NEXT_DRIVE,
    ),
    // タブ操作（Ctrl 併用。GlobalKeyHandler が横取りして dispatch へ転送する）。
    b(Chord::ctrl(VK_INSERT.0), Scope::Any, menu::IDM_TAB_NEW),
    b(Chord::ctrl(VK_F4.0), Scope::Any, menu::IDM_TAB_CLOSE),
    b(Chord::ctrl(VK_PRIOR.0), Scope::Any, menu::IDM_TAB_PREV),
    b(Chord::ctrl(VK_NEXT.0), Scope::Any, menu::IDM_TAB_NEXT),
    // 慣習の文字が空いているので 2 本目の入口として足す（#2587）。`Ctrl+Insert` / `Ctrl+F4` は残す。
    // `GlobalKeyHandler` の横取りは上の 4 キーだけで、こちらは一覧 / ツリーの `Ctrl` レーンで届く。
    b(Chord::ctrl(KEY_T), Scope::Any, menu::IDM_TAB_NEW),
    b(Chord::ctrl(KEY_W), Scope::Any, menu::IDM_TAB_CLOSE),
    // タブ一覧ポップアップ（#1392）。履歴の一覧（`Alt+↓`、#1389）と対の位置づけで、こちらは
    // `Ctrl+↓`。
    //
    // `↓` も素通し集合（[`is_pass_through_key`]）なので、この行が効くのは上のドライブ巡回と同じ
    // **完全一致レーン**（[`intercept_exact_in_view`]、#1575）を通ってのことで、`Ctrl` レーンでは
    // ない。だから単押しの `↓`・`Shift+↓`（範囲選択）・`Ctrl+Shift+↓` はどれも巻き込まず、
    // コントロール既定のまま残る。失うのは `Ctrl+↓` 自身の既定だけ——一覧でもツリーでも単押しと
    // 同じカーソル移動（`input::handle_keydown` / `handle_tree_keydown` は `Ctrl` を見ていない。
    // ネイティブ TreeView の「キャレットを動かさず 1 行スクロール」は #480 で失われている、#2348）。
    //
    // `Ctrl` 段を選んだ理由は上のドライブ巡回と同じ: 修飾 + 英字ではないので恒久予約（#1379 原則
    // 2）に触れず、稀少な単押し / `Shift` 段（原則 1 で配れない帯）も消費しない。空きキー一覧
    // （英字 4 個・数字 6 個）の定義域はそもそも修飾なし / `Shift` 段だけなので、この割当は
    // そこを奪っていない。TC の `Ctrl+Shift+A` は `Ctrl+Shift`+英字が修飾 + 英字の恒久予約
    // （原則 2）に触れるため採れない。
    //
    // [`is_pass_through_key`]: crate::presentation::keyboard::key_mapping::is_pass_through_key
    b(Chord::ctrl(VK_DOWN.0), Scope::Any, menu::IDM_TAB_LIST),
    // 先頭/末尾へのカーソルジャンプ（#1390）。`Home`/`End`/`Shift+Home` は #1379 で全マーク
    // トグル・反転に割り当て済みなので、ジャンプは `Ctrl` 併用へ置く。`Ctrl+Home`/`Ctrl+End`
    // は修飾 + 英字ではないため、インクリメンタルサーチの予約（#1379 原則 2）に触れない。
    //
    // `Scope::List` ではなく `Scope::Any` にしているのは、横取りレーン
    // （`intercept_ctrl_in_view`）がスコープを見ずにキー単位で握るため——`List` だけへ割り当てる
    // と、ツリーの `Ctrl+End`（現状は素通しで末尾ノードへ移動）まで横取りされるのに束縛が無く
    // 無反応になる。ハンドラー側でフォーカス（ツリー/一覧）に応じて振り分ける。
    //
    // `Ctrl+Shift+Home`/`Ctrl+Shift+End` も併せて割り当てる。`Ctrl+Home`/`Ctrl+End` だけを配ると、
    // `Ctrl+Shift+Home`（現状は修飾フォールバックでマーク反転）・`Ctrl+Shift+End`（現状は末尾まで
    // 範囲選択）が「範囲選択なしのジャンプ」へ化けてしまう。範囲選択版として明示する。
    b(Chord::ctrl(VK_HOME.0), Scope::Any, menu::IDM_CURSOR_FIRST),
    b(Chord::ctrl(VK_END.0), Scope::Any, menu::IDM_CURSOR_LAST),
    b(
        Chord::ctrl_shift(VK_HOME.0),
        Scope::Any,
        menu::IDM_EXTEND_TO_FIRST,
    ),
    b(
        Chord::ctrl_shift(VK_END.0),
        Scope::Any,
        menu::IDM_EXTEND_TO_LAST,
    ),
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
    // パターン一括マーク（#860）。`G` で入力、`Shift+Home` は反転。`Shift+Home` は明示束縛が
    // 必須で、無いと shift フォールバックで `Home`（全マークトグル）へ落ちる。
    //
    // 直前パターンのトグル（`mark-pattern-toggle`）とフォルダー比較マーク（`compare-mark`、#861）
    // は #1525 で既定キー（`End` / `W`）を手放した。どちらも「`G` で確定した直後だけ意味を持つ」
    // 「2 ペイン表示のときだけ効く」と発動条件が狭く、単押し英数字を占める頻度に見合わないと
    // #1379 の棚卸しで判断した。常設の入口は編集メニューとコマンドパレットで、`[keybindings]`
    // からは `mark-pattern-toggle` / `compare-mark` として割り当て直せる（#1530）。
    b(Chord::plain(KEY_G), Scope::List, menu::IDM_MARK_PATTERN),
    b(Chord::shift(VK_HOME.0), Scope::List, menu::IDM_MARK_INVERT),
    // すべて選択（#2587）。`Home`（全マークのトグル）は残し、トグルしない方を `Ctrl+A` に置く。
    // `List` 専用にするのは、実行先が常にアクティブペインの一覧を全選択するため——ツリーで押すと
    // 見えていない一覧の選択だけが変わる。ツリーでは `Ctrl` レーンに横取りされて何もしない。
    b(Chord::ctrl(KEY_A), Scope::List, menu::IDM_EDIT_SELECT_ALL),
    b(Chord::plain(KEY_E), Scope::List, menu::IDM_FILE_EDIT),
    b(Chord::plain(KEY_I), Scope::List, menu::IDM_FILE_INFO),
    b(Chord::plain(KEY_A), Scope::List, menu::IDM_FILE_PROPERTIES),
    b(Chord::plain(KEY_T), Scope::List, menu::IDM_FILE_TIMESTAMP),
    b(Chord::plain(KEY_P), Scope::List, menu::IDM_FILE_COMPRESS),
    b(Chord::plain(KEY_U), Scope::List, menu::IDM_FILE_EXTRACT),
    // 登録フォルダーへの転送。#2585 で `Shift+C` / `Shift+M` から移した。`Ctrl+C` はクリップボード
    // へ渡す（#2587）ので、コピーは `C` と同じ音の `K`（Kopy）。移動は `M` を保つ。
    //
    // `List` 専用のまま `Ctrl` レーン（[`intercept_ctrl_in_view`]）に載るので、ツリーで押すと
    // 横取りされて未束縛の無反応になる。#2587 でこのままと決めた——コマンド自体が `List` 専用で、
    // ツリーのノードを登録フォルダーへ送る入口は持たない。
    b(
        Chord::ctrl(KEY_K),
        Scope::List,
        menu::IDM_TRANSFER_REGISTERED_COPY,
    ),
    b(
        Chord::ctrl(KEY_M),
        Scope::List,
        menu::IDM_TRANSFER_REGISTERED_MOVE,
    ),
    // ===== ツリーフォーカス専用（Tree、リストと別動作）=====
    b(Chord::plain(KEY_I), Scope::Tree, menu::IDM_TREE_INFO),
    b(Chord::plain(KEY_A), Scope::Tree, menu::IDM_TREE_ATTRIBUTES),
    b(Chord::plain(KEY_T), Scope::Tree, menu::IDM_TREE_TIMESTAMP),
];

/// #2585 で `Shift` 段から退避した既定束縛の `(新しい chord, 退避前の chord)`。
///
/// インクリメンタルサーチの起動修飾を `forward = "Ctrl"` と明示した利用者には新しい chord が
/// 予約に当たって届かないので、[`merge::build_effective`] が退避前の chord へ戻す（戻し先が予約に
/// 当たる設定では戻さない）。`Shift+Q`（クラウド管理）は退避ではなく撤去したのでここに無い。
pub(crate) const LEGACY_SHIFT_FALLBACKS: &[(Chord, Chord)] = &[
    (Chord::ctrl(KEY_K), Chord::shift(KEY_C)),
    (Chord::ctrl(KEY_M), Chord::shift(KEY_M)),
    (Chord::ctrl(KEY_D), Chord::shift(KEY_D)),
    (Chord::ctrl(KEY_B), Chord::shift(KEY_L)),
    (Chord::ctrl(KEY_O), Chord::shift(KEY_O)),
    (Chord::ctrl(KEY_U), Chord::shift(KEY_X)),
];

/// #1355 以前に `config.toml` の `[keybindings]` で使えた旧コマンド名。
///
/// コマンド名を [`command_registry`](crate::presentation::command_registry) の一意な名前へ
/// 一本化した際、綴りまで変わった 22 件。既存の設定ファイルを黙って壊さないため、
/// [`command_for_name`] は現行名で引けなかったときだけここも見る。
///
/// `delete_permanent` のように区切り文字しか違わない旧名はここに要らない——引き当ては
/// [`command_registry::by_name`] が `-` / `_` を無視して行うため、自動的に一致する。
/// 現行のエイリアスと同じ綴りの旧名も要らない（`info` / `quick_look` はこれで外れた、
/// #1528）——`by_name` はエイリアスも見る。
/// **この表は増やさない**（新しいコマンドは最初から現行名で書く。綴りを変えるときは旧名を
/// エイリアスとして残せば、[`command_registry::COMMANDS`] の側だけで互換を取れる）。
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
    ("registered_copy", menu::IDM_TRANSFER_REGISTERED_COPY),
    ("registered_move", menu::IDM_TRANSFER_REGISTERED_MOVE),
    ("tree_info", menu::IDM_TREE_INFO),
    ("tree_attributes", menu::IDM_TREE_ATTRIBUTES),
    ("tree_timestamp", menu::IDM_TREE_TIMESTAMP),
];

/// `config.toml` の `[keybindings]` に書かれたコマンド名からコマンド定義を引く（#41）。
///
/// 現行のコマンド名とエイリアス（[`command_registry::by_name`]。#1528 でエイリアスも見るように
/// なった）で引き、見つからなければ [`DEPRECATED_COMMAND_NAMES`] を見る。どちらも区切り
/// （`-` / `_`）と大文字小文字を無視する——旧名を新しい綴り方に直しただけの `nav-back` のような
/// 書き方を弾かないため。
///
/// **レジストリにあるコマンドはすべて引ける**（#1530）。かつてはここで `COMMAND_CATALOG` を
/// 検索し、載っていない 49 コマンド（`batch-rename` / `toggle-hidden` / `open-terminal` …）は
/// 名前が実在しても scope が決まらないという理由で `None` を返していた。scope は
/// [`command_registry::Command::scope`] が全コマンドぶん持つようになったのでその門番は無くなり、
/// 「既定キーを外す」＝「二度と割り当てられなくする」でもなくなった。
///
/// chord から Command ID を引く [`command_for`] とは向きが逆であることに注意（あちらは実行時、
/// これは設定の読み込み時に 1 度だけ使う）。
pub fn command_for_name(name: &str) -> Option<&'static command_registry::Command> {
    command_registry::by_name(name).or_else(|| {
        let q = command_registry::normalize_word(name);
        DEPRECATED_COMMAND_NAMES
            .iter()
            .find(|(old, _)| command_registry::normalize_word(old) == q)
            .and_then(|&(_, id)| command_registry::by_id(id))
    })
}

/// US 配列での既定の載せ替え（#1529）。`(JIS 既定の chord, US での chord)`。
///
/// JIS の `^` キー（`VK_OEM_7`）は US ではホーム段の `'` になり、「修飾なし単独で押せる
/// `^`」という設計意図（#657）が崩れる。載せ替え先は JIS の `^` キーと**同じ物理位置**の
/// `=`（`VK_OEM_PLUS`、スキャンコード 0x0D）で、手の覚えがそのまま移る。載せ替え元の
/// `VK_OEM_7` は US では空く（1 コマンドに 2 キーを占めさせない）。
const US_MOVES: &[(Chord, Chord)] = &[(Chord::plain(KEY_CARET), Chord::plain(KEY_EQUAL))];

/// 配列ごとの既定の載せ替え表（#1529）。JIS（と判定できなかった配列）は既定表そのもの。
pub fn layout_moves(layout: KeyboardLayout) -> &'static [(Chord, Chord)] {
    match layout {
        KeyboardLayout::Jis => &[],
        KeyboardLayout::Us => US_MOVES,
    }
}

/// 設定から解決した入力の実効値一式（#1409）。
///
/// **6 つを 1 つの値として差し替える。** ユーザー定義コマンドの名指し帯（[`user_command_alias`]）の
/// slot は `[keybindings]`・`[mouse_gestures]`・ダブルクリックの 3 表が共有して積むので、束縛表だけを
/// 新しくするとジェスチャが古い slot 番号のまま新しいエイリアス表を引き、**別のコマンドが起動する**。
/// インクリメンタルサーチの起動修飾も、束縛表から外す予約範囲を決めているので同じ版で揃える。
#[derive(Debug)]
struct Runtime {
    table: Vec<Binding>,
    /// `[keybindings]` などが名指ししたユーザー定義コマンドのエイリアス（#1344）。slot 順。
    user_aliases: Vec<String>,
    isearch: IncrementalSearchKeys,
    gestures: Vec<(crate::domain::mouse_gesture::Gesture, usize)>,
    gesture_on_items: crate::domain::config::GestureOnItems,
    double_clicks: Vec<(Modifiers, usize)>,
    /// コマンドバーの実効構成（#2604）。
    command_bar: CommandBarLayout,
}

/// 実効値。[`reload_from_config`] が起動時と設定ダイアログの OK（`SettingsChanged`）で差し替える。
/// 未設定時（テストや設定なし起動）は各アクセサが既定へ落ちる。
///
/// かつては 6 つの `OnceLock` で、`[keybindings]` は再起動しないと読み直されなかった。
/// 設定ダイアログからキーを編集できるようになった（#1409）ので、保存した瞬間に効くよう
/// 差し替え可能にした。読み手は押下ごとに `Arc` を 1 つ複製するだけ。
static RUNTIME: RwLock<Option<Arc<Runtime>>> = RwLock::new(None);

fn runtime() -> Option<Arc<Runtime>> {
    RUNTIME.read().ok().and_then(|g| g.clone())
}

/// 実効束縛表への参照（[`effective`] の戻り値）。差し替えの最中に読まれても、手にした版は
/// 最後まで生きている。
pub struct Table(Option<Arc<Runtime>>);

impl std::ops::Deref for Table {
    type Target = [Binding];

    fn deref(&self) -> &[Binding] {
        self.0.as_ref().map_or(BINDINGS, |r| r.table.as_slice())
    }
}

/// 実効束縛表を引く。設定済みならそれを、無ければ既定 [`BINDINGS`] を返す。
///
/// ショートカット一覧（#906）はここを読むので、`config.toml` で再割当されたキーが
/// そのまま一覧に出る（既定表 [`BINDINGS`] を直接読むと設定が反映されない）。
pub fn effective() -> Table {
    Table(runtime())
}

/// [`effective`] の内部向け別名（本モジュール内の呼び出し箇所を短く保つため）。
fn table() -> Table {
    effective()
}

/// `config.toml` の `[keybindings]` を既定へ重ね、入力の実効値を確定する（#41）。
///
/// [`main`](crate) の config ロード直後と、設定の変更を受けた各窓（`SettingsChanged`、#1409）が
/// 呼ぶ。何度呼んでもよく、最後の呼び出しが勝つ。マージ結果の警告は
/// [`merge::build_effective`] が `log::warn!` する。
pub fn reload_from_config(config: &AppConfig) {
    let merge::Effective {
        table,
        user_aliases,
        gestures,
        double_clicks,
        command_bar,
    } = merge::build_effective(config);
    let next = Arc::new(Runtime {
        table,
        user_aliases,
        isearch: IncrementalSearchKeys::from_config(config),
        gestures,
        gesture_on_items: config.gesture_on_items(),
        double_clicks,
        command_bar,
    });
    if let Ok(mut slot) = RUNTIME.write() {
        *slot = Some(next);
    }
}

/// コマンドバーの実効構成（#2604）。未初期化なら既定構成。
///
/// 帯は設定変更（`SettingsChanged`）で [`reload_from_config`] の**後に**これを引き直す。
/// ユーザー定義コマンドの slot は表の版ごとの番号なので、帯は必ずこの関数から並びを得ること
/// （自分で config を解決しない）。
pub fn command_bar() -> CommandBarLayout {
    match runtime() {
        Some(r) => r.command_bar.clone(),
        None => commands::default_layout(),
    }
}

/// 起動時の初期化（[`reload_from_config`] の別名。呼び出し元の意図を名前に残すため）。
pub fn init_from_config(config: &AppConfig) {
    reload_from_config(config);
}

/// インクリメンタルサーチの起動方向（#1380）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SearchDirection {
    /// 次候補（正方向）。
    Forward,
    /// 前候補（逆方向）。
    Backward,
}

/// インクリメンタルサーチの起動修飾キー（#1380）。`[incremental_search]` セクションから
/// 解決した実効値。既定は正方向 `Shift` / 逆方向 `Ctrl+Shift`。
///
/// 正方向の既定は #2585 で `Ctrl` から `Shift` へ移した（#2584 の新割当表）。config は書き換えない:
/// `forward` を書いていない利用者は新しい既定へ移り、`forward = "Ctrl"` と明示した利用者はその
/// 値のまま `Ctrl`+英字の予約が残る（その場合の退避先は [`LEGACY_SHIFT_FALLBACKS`]）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct IncrementalSearchKeys {
    /// 正方向（次候補）。`None` は割り当てなし。
    pub forward: Option<Modifiers>,
    /// 逆方向（前候補）。`None` は割り当てなし。
    pub backward: Option<Modifiers>,
}

impl Default for IncrementalSearchKeys {
    fn default() -> Self {
        Self {
            forward: Some(Modifiers {
                ctrl: false,
                shift: true,
                alt: false,
            }),
            backward: Some(Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
            }),
        }
    }
}

impl IncrementalSearchKeys {
    /// `config.toml` の `[incremental_search]` から実効値を作る。
    ///
    /// 未設定（セクションごと無い、または `forward`/`backward` が `None`）は既定へ落ちる。
    /// 解釈不能な文字列は既定の当該方向へ戻して `log::warn!`。正方向と逆方向が同じ組み合わせに
    /// なった場合は逆方向を `None` にして `log::warn!`（両方を同じキーへ割り当てると押下時に
    /// 区別できないため）。
    pub fn from_config(config: &AppConfig) -> Self {
        let defaults = Self::default();
        let Some(isearch) = config.incremental_search.as_ref() else {
            return defaults;
        };

        // 外側の `None` は「書いていない」（下で既定を当てる）、`Some(None)` は明示の割り当てなし。
        let written_forward = match isearch.forward.as_deref().map(parse::parse_modifiers) {
            None => None,
            Some(Ok(m)) => Some(m),
            Some(Err(msg)) => {
                log::warn!("incremental_search.forward: {msg} 既定（Shift）へ戻します。");
                Some(defaults.forward)
            }
        };
        let backward = match isearch.backward.as_deref().map(parse::parse_modifiers) {
            None => defaults.backward,
            Some(Ok(m)) => m,
            Some(Err(msg)) => {
                log::warn!("incremental_search.backward: {msg} 既定（Ctrl+Shift）へ戻します。");
                defaults.backward
            }
        };

        // `forward` を書いていない利用者は新しい既定（`Shift`）へ移す（#2585）。ただし `backward` に
        // その新しい既定と同じ組み合わせを書いていたなら、書いた当時の正方向は旧既定の `Ctrl` だった。
        // 新しい既定を当てると下の衝突解決で逆方向が黙って消え、`Shift`+英字の意味も逆から順へ
        // 反転するので、この形だけは旧既定の `Ctrl` を当てる（`Shift` 段の既定も
        // [`LEGACY_SHIFT_FALLBACKS`] で戻る）。
        let forward = match written_forward {
            Some(f) => f,
            None if backward.is_some() && backward == defaults.forward => {
                log::info!(
                    "incremental_search: forward が未設定で backward が既定の forward（Shift）と同じなので、forward に従来の既定 Ctrl を当てます。"
                );
                Some(Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                })
            }
            None => defaults.forward,
        };

        if let (Some(f), Some(bwd)) = (forward, backward)
            && f == bwd
        {
            log::warn!(
                "incremental_search: forward と backward が同じ組み合わせ（{f:?}）です。backward を無効化します。"
            );
            return Self {
                forward: Some(f),
                backward: None,
            };
        }

        Self { forward, backward }
    }

    /// `chord` がどちらの方向の起動キーか。key が A〜Z（0x41..=0x5A）で、かつ修飾が
    /// 割り当てられた側と完全一致するときだけ `Some` を返す純関数。
    pub fn direction(&self, chord: Chord) -> Option<SearchDirection> {
        if !(0x41..=0x5A).contains(&chord.key) {
            return None;
        }
        if self.forward.is_some_and(|m| chord.modifiers_match(m)) {
            return Some(SearchDirection::Forward);
        }
        if self.backward.is_some_and(|m| chord.modifiers_match(m)) {
            return Some(SearchDirection::Backward);
        }
        None
    }
}

/// インクリメンタルサーチの起動修飾キーの実効値（#1380）を引く。未初期化時（テスト・起動前）は
/// 既定 [`IncrementalSearchKeys::default`]。
pub fn isearch_keys() -> IncrementalSearchKeys {
    runtime().map(|r| r.isearch).unwrap_or_default()
}

/// `chord` がインクリメンタルサーチの起動キーならその方向を返す（グローバル版の
/// [`IncrementalSearchKeys::direction`]）。
pub fn isearch_direction(chord: Chord) -> Option<SearchDirection> {
    isearch_keys().direction(chord)
}

/// ジェスチャ実効表（#1436）を引く。未初期化なら、既定 [`AppConfig::default`] から解決した表を
/// 都度計算する（テストや設定なし起動でも既定ジェスチャが効くように）。
fn gesture_table() -> Vec<(crate::domain::mouse_gesture::Gesture, usize)> {
    match runtime() {
        Some(r) => r.gestures.clone(),
        None => merge::build_effective(&AppConfig::default()).gestures,
    }
}

/// 項目上のダブルクリック時の修飾キー別コマンド実効表（#1737）を引く。未初期化なら既定
/// [`AppConfig::default`] から解決した表を都度計算する（[`gesture_table`] と同じ形。既定は空）。
fn double_click_table() -> Vec<(Modifiers, usize)> {
    match runtime() {
        Some(r) => r.double_clicks.clone(),
        None => merge::build_effective(&AppConfig::default()).double_clicks,
    }
}

/// `mods` に割り当てられたコマンド id（#1737）。完全一致のみ。未割当なら `None`。
pub fn double_click_command(mods: Modifiers) -> Option<usize> {
    double_click_table()
        .iter()
        .find(|(m, _)| *m == mods)
        .map(|(_, command)| *command)
}

/// `g` に割り当てられたコマンド id。未割当なら `None`。
pub fn gesture_command(g: &crate::domain::mouse_gesture::Gesture) -> Option<usize> {
    gesture_table()
        .iter()
        .find(|(gesture, _)| gesture == g)
        .map(|(_, command)| *command)
}

/// マウスジェスチャが（1 件でも）有効か。
pub fn gestures_enabled() -> bool {
    !gesture_table().is_empty()
}

/// 一覧の項目上で右ボタンを押したときの既定動作（#1436）。未初期化時は
/// [`GestureOnItems::Drag`](crate::domain::config::GestureOnItems::Drag)。
pub fn gesture_on_items() -> crate::domain::config::GestureOnItems {
    runtime()
        .map(|r| r.gesture_on_items)
        .unwrap_or(crate::domain::config::GestureOnItems::Drag)
}

/// 名指し帯（[`menu::USER_ALIAS_CMD_FIRST`]）の id から、`[keybindings]` に書かれていた
/// ユーザー定義コマンドのエイリアスを引く（#1344）。帯の外の id は `None`。
///
/// **ここが返すのはエイリアス文字列までで、どの登録かは決めない。** 実行側がその時点の
/// 設定から引き直すことで、設定ダイアログでの並べ替えに追随する。
///
/// slot は実効表の版ごとの番号で、表を作り直すと別のエイリアスを指しうる。だから id は**得た版の
/// うちに**ここで解決する: キー押下は同期で解決し、実行を投函で後回しにするマウスジェスチャ・
/// ダブルクリックは投函する前にエイリアスへ解決して運ぶ（`gesture::run_command`、#1409）。
pub fn user_command_alias(command: usize) -> Option<String> {
    let slot = menu::user_alias_cmd_slot(command)?;
    runtime()?.user_aliases.get(slot).cloned()
}

/// `chord` の完全一致を、`scope` 専用 → `Any` の順で、与えられた束縛表から引く。
fn lookup_exact(table: &[Binding], chord: Chord, scope: Scope) -> Option<usize> {
    let singles = || table.iter().filter(|b| b.then.is_none());
    singles()
        .find(|b| b.chord == chord && b.scope == scope)
        .or_else(|| singles().find(|b| b.chord == chord && b.scope == Scope::Any))
        .map(|b| b.command)
}

/// `chord` が二段ストロークの**プレフィックス**（1 打目）として束縛されているか（#1351）。
///
/// 完全一致のみ（修飾フォールバックなし）。`scope` 専用か `Any` の束縛だけを見る。
/// 真なら dispatch は単打として解決せず 2 打目を待つ（保留状態は dispatch 側）。
pub fn is_prefix(chord: Chord, scope: Scope) -> bool {
    is_prefix_in(&table(), chord, scope)
}

/// [`is_prefix`] の本体。引く束縛表を明示的に受け取る。
fn is_prefix_in(table: &[Binding], chord: Chord, scope: Scope) -> bool {
    table.iter().any(|b| {
        b.then.is_some() && b.chord == chord && (b.scope == scope || b.scope == Scope::Any)
    })
}

/// 二段ストローク `prefix` → `second` に束縛された Command ID を引く（#1351）。
///
/// 2 打目は [`command_for`] と同じ修飾フォールバック（[`relaxations`]: 完全一致 → `Shift` 除去 →
/// `Ctrl` 除去 → 両方除去。`Alt` は外さず、`Ctrl`+英字は `Ctrl` も外さない）で照合する。`scope` 専用 → `Any` の順（[`lookup_exact`] と同じ優先）。
pub fn sequence_command(prefix: Chord, second: Chord, scope: Scope) -> Option<usize> {
    sequence_command_in(&table(), prefix, second, scope)
}

/// [`sequence_command`] の本体。引く束縛表を明示的に受け取る。
pub(crate) fn sequence_command_in(
    table: &[Binding],
    prefix: Chord,
    second: Chord,
    scope: Scope,
) -> Option<usize> {
    let exact = |then: Chord, scope: Scope| {
        table
            .iter()
            .find(|b| b.chord == prefix && b.then == Some(then) && b.scope == scope)
            .map(|b| b.command)
    };
    relaxations(second).find_map(|c| exact(c, scope).or_else(|| exact(c, Scope::Any)))
}

/// 修飾フォールバックで試す chord の列（[`command_for`] / [`sequence_command`] が共有）。
///
/// `完全一致 → Shift を外す → Ctrl を外す → 両方外す` の順。ただし **`Ctrl`+英字は `Ctrl` を外す
/// 2 段を試さない**（#2585）。`Ctrl`+英字は #2585 までインクリメンタルサーチの予約で、ここへ
/// 届かなかったので素の英字へ落ちる経路が表に出ていなかった。予約を `Shift` へ移したいま、外すと
/// 割り当てていない `Ctrl+R` が `R`（名前変更）、`Ctrl+N` が `N`（新規ファイル）として動いてしまう。
/// 英字以外（`Ctrl+F6` → `F6`、`Ctrl+Delete` → `Delete` など）は従来どおり外す。
fn relaxations(chord: Chord) -> impl Iterator<Item = Chord> {
    let keeps_ctrl = chord.ctrl && (0x41..=0x5A).contains(&chord.key);
    [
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
    ]
    .into_iter()
    .enumerate()
    .filter(move |&(i, _)| !keeps_ctrl || i < 2)
    .map(|(_, c)| c)
}

/// `chord`（フォーカス `scope`）に束縛された Command ID を引く。
///
/// 完全一致が無ければ、修飾を段階的に外して再試行する（**修飾フォールバック**）:
/// `完全一致 → Shift を外す → Ctrl を外す → 両方外す`。これにより旧 dispatch の忠実再現:
/// - **Shift フォールバック**: `Shift+Home`・`Shift+Delete` のような shift 専用束縛は完全一致で先に
///   確定しつつ、その他のコマンドキー（`F5` 等）は shift を無視する。例: `Shift+F5` は `F5`（更新）へ。
///   `Shift`+英字は既定ではインクリメンタルサーチが本関数の手前で消費するので届かない（#2585。
///   それまでは `Shift+K` が `K` の新規フォルダーへ落ちていた）。
/// - **Ctrl フォールバック**: 旧 dispatch は非英字コマンドキー（`Space/Home/End/Delete/1..4/\`）を
///   vkey のみで処理し Ctrl を無視していた。`Ctrl+Delete`＝削除・`Ctrl+Space`＝選択トグル・
///   `Ctrl+1`＝単一ペイン等をそのまま維持する。`Ctrl` 専用のタブ操作（`Ctrl+Insert` 等）は完全一致で
///   先に確定するため壊れない。**`Ctrl`+英字だけは外さない**（#2585、[`relaxations`]）——割り当てて
///   いなければ何もしない。
///
/// フォールバックは修飾を**外すだけ**で足さないため、単独キー（`Insert` 単独等）が `Ctrl` 専用束縛
/// （`Ctrl+Insert`）を誤って引くことはない。
///
/// **`Alt` は外さない**（#1037）。外すと `Alt+K` が `K`（新規フォルダー）に化け、メニューバーの
/// ニーモニック（`Alt`+英字）を全部奪ってしまう。同じ理由で、`Ctrl+Alt`+英字（国際配列の AltGr）が
/// 素の英字コマンドへ落ちることも無くなる。
pub fn command_for(chord: Chord, scope: Scope) -> Option<usize> {
    command_for_in(&table(), chord, scope)
}

/// [`command_for`] の本体。引く束縛表を明示的に受け取る（テスト・[`init_from_config`] 前の
/// マージ結果検証で、グローバルな [`RUNTIME`] を触らずに引けるようにするため）。
fn command_for_in(table: &[Binding], chord: Chord, scope: Scope) -> Option<usize> {
    relaxations(chord).find_map(|c| lookup_exact(table, c, scope))
}

/// このキーをリスト / ツリービューのフォーカス時に横取り（コントロール既定を抑止して dispatch へ
/// 送る）すべきか。**修飾なしの束縛が 1 つでもあるキー**を対象にする。
///
/// 横取りのレーンは 5 つある。**上 4 つは押下時の修飾で引くレーンが決まる**ので、ある修飾段だけを
/// 割り当てても他の段の既定は奪われない。5 つ目だけは対象キーで決まる:
///
/// | レーン | 経路 | 判定 |
/// | --- | --- | --- |
/// | 修飾なし | `WM_KEYDOWN` | 本関数 |
/// | `Shift` 併用 | `WM_KEYDOWN`（`Shift` 押下時のみ） | [`intercept_shift_in_view`] |
/// | `Ctrl` 併用 | `WM_KEYDOWN`（`Ctrl` 押下時のみ） | [`intercept_ctrl_in_view`] |
/// | `Alt` 併用 | `WM_SYSKEYDOWN`（`KF_ALTDOWN`） | [`intercept_alt_in_view`] |
/// | 素通し集合のキー（矢印 / `PageUp` / `PageDown` / `F10`） | **全経路**（`WM_KEYDOWN` / `WM_SYSKEYDOWN`） | [`intercept_exact_in_view`] |
///
/// 素通し集合のキーは**修飾段に依らず** 5 つ目のレーンだけで決まり、上 4 つはそのキーを見ない
/// （#1575）。あちらは vkey 単位ではなく chord + scope の完全一致でしか引かないため、`Up` を
/// 割り当てても `Shift+↑`（範囲選択）は奪われず、`Alt+←`（履歴移動）を割り当てても
/// `Shift+Alt+←` は巻き込まない。
///
/// **本関数は `Shift` 押下に依らず引かれる。** そうしないと修飾フォールバックが横取りの手前で
/// 切れる——`K`（新しいフォルダー）だけを割り当てた状態で `Shift+K` を押すと、[`command_for`] は
/// `Shift` を外して `K` へ落とせるのに、そこへ届く前に素通ししてしまう。逆に `Shift` 専用の束縛は
/// [`intercept_shift_in_view`] が担い、単押しを巻き添えにしない（#1494）。
///
/// Ctrl 専用束縛（タブ操作の `Insert` / `F4` / `PageUp` / `PageDown`）を本関数から除外するのは、
/// **単独押下**をコントロールのページ移動等に使わせるため。`Ctrl` 併用側の横取りは
/// [`intercept_ctrl_in_view`] が担う（#1574。かつては Ctrl レーンが無く、そのキーに非 Ctrl 束縛が
/// 別に無いと `Ctrl` 専用の割当が丸ごと届かなかった）。既定表の 4 つは
/// [`GlobalKeyHandler`] が本判定より手前で拾うため、この分担の変更では実挙動が変わらない。
///
/// Alt 専用束縛（履歴移動の `←` / `→`、#1037）も除外する。本関数を引くのは `WM_KEYDOWN` 経路
/// （[`should_handle_in_list_view`]）で、そこには Alt 併用キーが来ない。含めてしまうと修飾なしの
/// `←` / `→` までコントロール既定（列移動・展開/折りたたみ）から奪ってしまう。Alt 併用側の
/// 横取りは [`intercept_alt_in_view`] が担う。
///
/// [`GlobalKeyHandler`]: super::handlers::global::GlobalKeyHandler
/// [`should_handle_in_list_view`]: super::key_mapping::should_handle_in_list_view
///
/// **`scope` は `strict_scope` の束縛（`[keybindings.list]` / `[keybindings.tree]`、#1351）だけが
/// 見る**。既定表と平らな節の束縛は従来どおり scope を見ない。
pub fn intercept_in_view(vkey: u16, scope: Scope) -> bool {
    intercept_in_view_of(&table(), vkey, scope)
}

/// [`intercept_in_view`] の本体。引く束縛表を明示的に受け取る（[`command_for_in`] と同じ理由で、
/// グローバルな [`RUNTIME`] を触らずにマージ結果を検証できるようにするため）。
///
/// **判定は vkey 単位だが、`Shift` 束縛は含めない。** 含めると `Shift+F` だけを `[keybindings]` で
/// 割り当てたときに単押しの `F` まで横取り対象になり、`F` 自体は未束縛のままなので転送先で
/// 飲み込まれる（素通しならコントロール既定へ届くはずの単押しが、既定の有無に関わらず握りつぶされる。
/// なお英字はリストでもツリーでも未束縛なら元々何も起きない——先頭文字ジャンプは無い、#2348）。`Shift` 段は
/// [`intercept_shift_in_view_of`] が `Shift` 押下時にだけ引く（#1494）。
fn intercept_in_view_of(table: &[Binding], vkey: u16, scope: Scope) -> bool {
    table.iter().any(|b| {
        b.chord.key == vkey
            && !b.chord.shift
            && !b.chord.ctrl
            && !b.chord.alt
            && b.lane_applies(scope)
    })
}

/// このキーを **`Shift` 併用**でリスト / ツリービューから横取りすべきか（#1494）。
///
/// [`intercept_in_view`] の `Shift` 版で、`Shift` 専用の束縛があるキーだけを対象にする。
/// **呼び出し側が `Shift` 押下時にだけ引く**ことで、`Shift` 専用の割当が単押し（コントロール既定や、
/// 単押し側に書いた別の割当）を奪わないようにしている——[`intercept_ctrl_in_view`] と同じ形で、
/// レーンを分けること自体が単独押下を守る仕組みになっている。
///
/// これが無かったころは [`intercept_in_view`] が `Shift` 束縛も一律に拾っていたため、`Shift` 段
/// だけを割り当てると単押しが**コントロール既定も出ない無反応**になっていた。既定表の `Shift`
/// 束縛（当時の `Shift+C` / `Shift+M` / `Shift+O` / `Shift+X` / `Shift+L` / `Shift+D` / `Shift+Home`。英字の 6 つは #2585 で `Ctrl` 段へ移した）は
/// どれも単押し側にも束縛があったため表に出ず、`Shift+F4`（ターミナルをここで開く）が
/// **単押しの空いたままの `Shift` 専用既定束縛**の 1 号になったところで表に出た（`F4` の単独抑止は
/// #1576 で外したばかりで、`free_keys` の等式がこの食い違いを検出する）。
///
/// `Ctrl` 併用の束縛は除外する（[`intercept_ctrl_in_view`] の担当）。`Ctrl+Shift` 専用の割当が
/// `Ctrl` 段の単独押下を巻き込む同型の穴は、あちらのレーンに残っている（既定表に該当が無いので
/// `[keybindings]` に書いたときだけ現れる）。
///
/// `scope` は `strict_scope` の束縛だけが見る（[`intercept_in_view`] と同じ、#1351）。
pub fn intercept_shift_in_view(vkey: u16, scope: Scope) -> bool {
    intercept_shift_in_view_of(&table(), vkey, scope)
}

/// [`intercept_shift_in_view`] の本体。引く束縛表を明示的に受け取る（[`intercept_in_view_of`] と
/// 同じ理由で、グローバルな [`RUNTIME`] を触らずにマージ結果を検証できるようにするため）。
fn intercept_shift_in_view_of(table: &[Binding], vkey: u16, scope: Scope) -> bool {
    table.iter().any(|b| {
        b.chord.key == vkey
            && b.chord.shift
            && !b.chord.ctrl
            && !b.chord.alt
            && b.lane_applies(scope)
    })
}

/// このキーを **`Ctrl` 併用**でリスト / ツリービューから横取りすべきか（#1574）。
///
/// [`intercept_in_view`] の Ctrl 版で、`Ctrl` 束縛のあるキーだけを対象にする。`Ctrl` 併用キーは
/// `Alt` と違い `WM_KEYDOWN` で届くので、受け口は [`should_handle_in_list_view`] と同じ
/// per-control ハンドラー経路のまま。**呼び出し側が `Ctrl` 押下時にだけ引く**ことで、`Ctrl` 専用の
/// 割当が単独押下（`Insert` / `PageUp` などのコントロール既定）を奪わないようにしている。
///
/// これが無かったころは、[`intercept_in_view`] が `Ctrl` 束縛を一律に除外していたため
/// `"Ctrl+F6" = "toggle-hidden"` のような **`Ctrl` 専用の割当が横取りされず dispatch へ届かなかった**
/// （そのキーに非 `Ctrl` 束縛が別にあるときだけ、そちらのついでで効いていた）。同じ「修飾専用の
/// 割当」でも `Alt` は [`intercept_alt_in_view`] がテーブルから導出するため効いており、
/// 非対称になっていた。
///
/// `Alt` 併用の束縛は除外する（`WM_SYSKEYDOWN` 経路の担当。`Ctrl+Alt`+英字＝国際配列の AltGr が
/// この経路へ落ちてこないようにする意味もある）。
///
/// [`should_handle_in_list_view`]: super::key_mapping::should_handle_in_list_view
///
/// `scope` は `strict_scope` の束縛だけが見る（[`intercept_in_view`] と同じ、#1351）。
pub fn intercept_ctrl_in_view(vkey: u16, scope: Scope) -> bool {
    intercept_ctrl_in_view_of(&table(), vkey, scope)
}

/// [`intercept_ctrl_in_view`] の本体。引く束縛表を明示的に受け取る（[`intercept_in_view_of`] と
/// 同じ理由で、グローバルな [`RUNTIME`] を触らずにマージ結果を検証できるようにするため）。
///
/// **判定は vkey 単位で、`Shift` は見ない。** [`intercept_in_view_of`] と同じ性質で、
/// `Ctrl+Shift+F6` だけを割り当てると `Ctrl+F6` も横取り対象になり、そちらは未束縛のまま飲み
/// 込まれる。ここで `Shift` まで見て絞ると、逆に修飾フォールバックが横取りの手前で切れる——
/// `Ctrl+F6` だけを割り当てた状態で `Ctrl+Shift+F6` を押すと、[`command_for`] は `Shift` を外して
/// `Ctrl+F6` へ落とせるのに、そこへ届く前に素通ししてしまう。
fn intercept_ctrl_in_view_of(table: &[Binding], vkey: u16, scope: Scope) -> bool {
    table
        .iter()
        .any(|b| b.chord.key == vkey && b.chord.ctrl && !b.chord.alt && b.lane_applies(scope))
}

/// Omnibar / アドレスバーに入力中でも実行してよいコマンド（#906）。
///
/// 束縛テーブルへ到達するのは [`KeyEventFilter`] がリスト / ツリーへ振り分けたときだけで、
/// アドレスバー編集中や Omnibar の各モード（フィルター / 検索 / マーク / コマンド）では専用
/// ハンドラーが受けて終わる。ここに載せたコマンドだけは [`GlobalKeyHandler`] が**フォーカス判定
/// より手前**で拾い、それらの入力欄でも効くようにする。
///
/// ヘルプは「今どこにいるか分からなくなったとき」に引くものなので、入力欄で手が止まった
/// ときこそ効いてほしい。逆に更新（`F5`）やその場編集（`F2`）をここへ足すと、パスを打っている
/// 最中に一覧が動いたり編集が始まったりするため載せない。
///
/// # プレビューの開閉（`F3`）もここに居る（#1362）
///
/// #1362 でプレビューペインが**フォーカスを持てるようになった**結果、本文（読み取り専用の
/// EDIT）や検索の入力欄に居る間だけ `F3` が届かなくなった——束縛テーブルを引くのは
/// リスト / ツリーのレーンだけで、プレビューのレーンは `/` と `Esc` しか消費しないため、
/// `F3` は EDIT へ落ちて捨てられる（実測）。**自分が今いるペインを閉じられない**のは
/// 「開けるが閉じられない」という片道の状態なので、ヘルプと同じくフォーカスに依らせる。
/// 副産物としてアドレスバー編集中の `F3` も効くようになる（従来は同じ理由で無反応だった）。
///
/// 一覧を動かす `F5` と違い、プレビューの開閉は**入力中の内容に触れない**（フォーカスは
/// 閉じるときだけ一覧へ戻り、開くときは動かない）ので、上の「載せない」基準にも抵触しない。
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
/// # プレビューの送り（`preview-next` / `preview-prev`）もここに居る（#1408）
///
/// `F3` と同じ形の片道が、送りにもある。プレビューは一覧のカーソルへ追随する設計なので、
/// 本文を読んでいて「次のファイルへ」と思ったときが**まさに送りたい瞬間**なのに、そこでは
/// 一覧の矢印キーもコマンドパレット（`:`）も届かない（`:` はリスト / ツリーにフォーカスが
/// あるときしか処理されない）。残る入口はプレビューの右クリックだけになる。
///
/// **一覧のカーソルが動く点は `F5` に似ているが、載せる/載せないを分けるのは「動くのが押した
/// 人の意図か、巻き添えか」である。** `F5`（更新）や `F2`（その場編集）は、パスを打っている
/// 最中に押されると**打っている内容と関係なく**一覧が動く・編集が始まる。送りは「送る」こと
/// 自体が目的の操作で、押したとおりのことしか起きない（プレビューが閉じていればトーストで
/// 返るだけ）。
///
/// **既定の束縛は配っていない。** 空きがあってもキーを配らないのがこのリポジトリの方針
/// （#1379 / #1574）なので、ここに載っていても利用者が `[keybindings]` でファンクションキーへ
/// 割り当てるまでは引かれない（`focus_independent_command_for` は
/// [`command_for`] を通すため、束縛が無ければ `None` のまま）。#1531 で `F11` が予約解除された
/// ので、`F11 = "preview-next"` / `"Shift+F11" = "preview-prev"` と書けば「めくり読み」になる。
/// スライドショーの開始 / 停止（`preview-slideshow`、#2015）も同じ理由で載せる。
///
/// `F6`（#1404）: 対ペインへの移動は「押した人の意図どおりのこと」しか起きず、アドレスバー
/// 編集中・プレビュー本文から反対側のペインへ一発で移りたい瞬間が使い所。`F5`/`F2` のように
/// 打鍵中の巻き添えで一覧が動くわけではなく、送り（[`menu::IDM_PREVIEW_NEXT`]）と同じ理由で
/// ここへ載せる。左右の絶対指定（`focus-left-pane` / `focus-right-pane`）も同じ性質なので
/// 一緒に載せる——こちらは既定キーを配っていないので、送りと同じく利用者がファンクション
/// キーへ割り当てたときだけ引かれる。**載せないと「アドレスバーからも効く」が `F6` にだけ
/// 成り立ち**、`"F7" = "focus-left-pane"` と書いた利用者がパス編集中に押しても無反応になる。
///
/// [`KeyEventFilter`]: crate::presentation::key_event_filter
pub const FOCUS_INDEPENDENT_COMMANDS: &[usize] = &[
    menu::IDM_HELP_SHORTCUTS,
    menu::IDM_VIEW_PREVIEW,
    menu::IDM_PREVIEW_NEXT,
    menu::IDM_PREVIEW_PREV,
    menu::IDM_PREVIEW_SLIDESHOW,
    menu::IDM_PANE_FOCUS_OTHER,
    menu::IDM_PANE_FOCUS_LEFT,
    menu::IDM_PANE_FOCUS_RIGHT,
];

/// [`FOCUS_INDEPENDENT_COMMANDS`] のうち、**既定の束縛を配っていない**もの（#1408）。
///
/// 許可リストに載っているのに既定表から引けないコマンドは、放っておくと「id を書き間違えた」
/// のか「意図して配っていない」のかが区別できない。ここへ明示することで、
/// `focus_independent_commands_are_bound` が前者だけを落とせる。
///
/// **検査のための表なので `#[cfg(test)]`。** 製品側の分岐には使わない——「既定束縛が無い」は
/// [`command_for`] が `None` を返すことで自然に表れるため、実行時に引く理由が無い。
#[cfg(test)]
const FOCUS_INDEPENDENT_WITHOUT_DEFAULT_BINDING: &[usize] = &[
    menu::IDM_PREVIEW_NEXT,
    menu::IDM_PREVIEW_PREV,
    menu::IDM_PREVIEW_SLIDESHOW,
    menu::IDM_PANE_FOCUS_LEFT,
    menu::IDM_PANE_FOCUS_RIGHT,
];

/// この `chord` が入力欄にフォーカスがあっても横取りしてよいコマンドを引くなら、その
/// Command ID（#906）。
///
/// **ファンクションキーに限る。** [`FOCUS_INDEPENDENT_COMMANDS`] のコマンドは #41 で任意の
/// chord へ再割当できてしまうため、コマンドの照合だけでは足りない。`shortcuts_help` を `K` や
/// `Space` へ割り当てた利用者が、アドレスバーにその文字を打てなくなる。文字を生まないキー
/// （`F1`〜`F24`）に絞れば、再割当しても入力欄の打鍵を奪わない——その場合ヘルプはリスト /
/// ツリーからだけ開く（従来どおりの経路）ことになる。
///
/// **`scope` は最後にフォーカスしていたペイン**（入力欄から戻る先）を渡す（#1351）。
/// `[keybindings.list]` / `[keybindings.tree]` で `Any` の束縛を片側だけ書き換えると、書き換えて
/// いない側は `Any` ではなく反対側の scope へ付け替えられる。`Any` だけで引くと、利用者が一覧側に
/// 書いただけなのに `F3`（プレビューの開閉）がアドレスバーやプレビューの検索欄から消え、
/// 「自分が今いるペインを閉じられない」片道に戻る。scope 付きで引けば、既定（`Any`）は
/// 従来どおり引け、分割後は戻る先のペインの割当が効く。
pub fn focus_independent_command_for(chord: Chord, scope: Scope) -> Option<usize> {
    focus_independent_command_for_in(&table(), chord, scope)
}

/// 一覧 / ツリーで押された `chord` について、グローバル段がフォーカス非依存コマンドとして
/// 先取りしてよいならその Command ID（#1351）。
///
/// **二段ストロークのプレフィックスには譲る。** マージは完全一致の単打しか外さないので、
/// `"Shift+F1 K"` を書いても既定の `F1`（ヘルプ）は残り、[`focus_independent_command_for`] は
/// 修飾フォールバックで `Shift+F1` → `F1` を引いてしまう。グローバル段は `dispatch` より手前に
/// あるので、ここで譲らないと一覧で `Shift+F1` を押してもヘルプが開き、待ちに入れない。
/// 入力欄（アドレスバー等）では二段を始めないので、そちらは [`focus_independent_command_for`]
/// をそのまま使う。
pub fn focus_independent_command_in_view(chord: Chord, scope: Scope) -> Option<usize> {
    focus_independent_command_in_view_of(&table(), chord, scope)
}

/// [`focus_independent_command_in_view`] の本体。引く束縛表を明示的に受け取る。
fn focus_independent_command_in_view_of(
    table: &[Binding],
    chord: Chord,
    scope: Scope,
) -> Option<usize> {
    if is_prefix_in(table, chord, scope) {
        return None;
    }
    focus_independent_command_for_in(table, chord, scope)
}

/// [`focus_independent_command_for`] の本体。引く束縛表を明示的に受け取る（[`command_for_in`]
/// と同じ理由で、**利用者が割り当てた表**での結果をグローバルな [`RUNTIME`] を触らずに
/// 確かめられるようにするため——既定束縛を配っていないコマンド（#1408 の送り）は、割り当て後の
/// 挙動を固定しないとテストが「常に `None`」しか見ない）。
fn focus_independent_command_for_in(
    table: &[Binding],
    chord: Chord,
    scope: Scope,
) -> Option<usize> {
    if !is_function_key(chord.key) {
        return None;
    }
    let command = command_for_in(table, chord, scope)?;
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
///
/// **素通し集合のキー（矢印 / `PageUp` / `PageDown` / `F10`）はここへ来ない**（#1575）。
/// 呼び出し元がその手前で [`intercept_exact_in_view`] へ振り分ける。本関数は vkey 単位で
/// `Shift` / `Ctrl` / scope を見ないため、コントロール既定が本体のキーに使うと
/// `Alt+PageUp` の割当が `Shift+Alt+PageUp` まで巻き込む。既定の履歴移動（`Alt+←` / `Alt+→`）も
/// 素通し集合なので、いま本関数が実際に引くのは利用者が `Alt` 併用を割り当てた非素通しキーだけ。
///
/// `scope` は `strict_scope` の束縛だけが見る（[`intercept_in_view`] と同じ、#1351）。
pub fn intercept_alt_in_view(vkey: u16, scope: Scope) -> bool {
    intercept_alt_in_view_of(&table(), vkey, scope)
}

/// [`intercept_alt_in_view`] の本体。引く束縛表を明示的に受け取る（[`command_for_in`] と同じ
/// 理由で、グローバルな [`RUNTIME`] を触らずにマージ結果を検証できるようにするため）。
fn intercept_alt_in_view_of(table: &[Binding], vkey: u16, scope: Scope) -> bool {
    table
        .iter()
        .any(|b| b.chord.key == vkey && b.chord.alt && b.lane_applies(scope))
}

/// **素通し集合のキー**（矢印 / `PageUp` / `PageDown` / `F10`）を横取りすべきか（#1575）。
///
/// 他の 4 レーンと違い、**vkey 単位ではなく chord + `scope` の完全一致**でしか引かない。これらの
/// キーはコントロール既定（カーソル移動・範囲選択・展開/折りたたみ・ページ移動・メニューバー起動）
/// が本体で、修飾フォールバックで巻き添えにすると失うものが大きすぎる——`Up` を割り当てた瞬間に
/// `Shift+↑` の範囲選択まで奪われ、しかも `Shift+↑` は未束縛なのでフォールバックで `Up` の
/// コマンドが動く、という形になる（`Shift` 段の巻き添え。[`intercept_in_view_of`] の注記）。
/// 完全一致なら、**押している修飾とフォーカスに対して利用者が明示的に割り当てた 1 件がある
/// ときだけ**奪い、無ければ従来どおりコントロール既定へ素通しする。
///
/// # 予約キーはここへ来ない
///
/// [`is_navigation_key`](super::key_mapping::is_navigation_key) には `Tab` / `Enter` /
/// `Backspace` も載るが、これらは [`parse::is_reserved`] のカテゴリ A で
/// [`merge`] が表へ入れないため、このレーンが引き当てることは原理的に起きない。**予約の門番が
/// そのままこのレーンの安全装置になっている。**
///
/// # `Alt` 併用もここを通る
///
/// 素通し集合のキーは `Alt` 段も本関数で判定し、[`intercept_alt_in_view`] の vkey 単位レーンへは
/// 渡さない。混ぜると約束が `Alt` 段でだけ破れる——`Alt+PageUp` だけを割り当てても
/// [`command_for`] の修飾フォールバックで `Shift+Alt+PageUp` が同じコマンドになり、List 専用の
/// 割当がツリー側の `Alt+←` まで飲み込む。既定の履歴移動（`Alt+←` / `Alt+→` は `Scope::Any`）は
/// 完全一致で引けるので無傷だが、**`Shift+Alt+←` のようなフォールバック経由の打鍵は効かなくなる**
/// （もともと割り当てていない chord なので、この帯では効かないほうが約束どおり）。
pub fn intercept_exact_in_view(chord: Chord, scope: Scope) -> bool {
    intercept_exact_in_view_of(&table(), chord, scope)
}

/// [`intercept_exact_in_view`] の本体。引く束縛表を明示的に受け取る（[`command_for_in`] と同じ
/// 理由で、グローバルな [`RUNTIME`] を触らずにマージ結果を検証できるようにするため）。
fn intercept_exact_in_view_of(table: &[Binding], chord: Chord, scope: Scope) -> bool {
    lookup_exact(table, chord, scope).is_some() || is_prefix_in(table, chord, scope)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 実効値の 1 版（#1409）を `config` から作る（グローバルの [`RUNTIME`] は触らない——並行する
    /// 他のテストが既定表を読んでいるため）。[`reload_from_config`] と同じ組み立て。
    fn runtime_from(config: &AppConfig) -> Arc<Runtime> {
        let eff = merge::build_effective(config);
        Arc::new(Runtime {
            table: eff.table,
            user_aliases: eff.user_aliases,
            isearch: IncrementalSearchKeys::from_config(config),
            gestures: eff.gestures,
            gesture_on_items: config.gesture_on_items(),
            double_clicks: eff.double_clicks,
            command_bar: eff.command_bar,
        })
    }

    /// 未設定の [`Table`] は既定表、設定済みはその版の表を見せる（#1409）。
    ///
    /// 落ちるのは、差し替え可能にした読み口が版を取り違えたとき（未設定で空表を返す・設定済みでも
    /// 既定表を返す）。
    #[test]
    fn the_table_shows_the_runtime_it_holds() {
        assert_eq!(Table(None).len(), BINDINGS.len());

        let config = AppConfig {
            keybindings: Some(std::collections::BTreeMap::from([(
                "F2".to_string(),
                crate::domain::config::KeybindingEntry::Command("new-folder".into()),
            )])),
            ..Default::default()
        };
        let table = Table(Some(runtime_from(&config)));
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F2.0), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        assert_eq!(
            command_for_in(&Table(None), Chord::plain(VK_F2.0), Scope::List),
            Some(menu::IDM_EDIT_RENAME_INLINE)
        );
    }
    // `End` は #1525 で、`F11` は #1531 で既定束縛を失ったので本体からは参照しない。素通しへ
    // 回ったことを固定するテストだけが使う。
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_F11};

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

    /// 完全削除（#862）。`Shift+Delete` は shift 完全一致で、`Ctrl+D`（#2585 で `Shift+D` から退避）は
    /// `Ctrl` 段で恒久削除へ確定し、修飾なしの `Delete` / `D` は従来どおりごみ箱送りのまま。
    #[test]
    fn shift_delete_maps_to_permanent_delete() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::shift(VK_DELETE.0), scope),
                Some(menu::IDM_EDIT_DELETE_PERMANENT)
            );
            assert_eq!(
                command_for(Chord::ctrl(KEY_D), scope),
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
        // 登録転送は `Ctrl+K` / `Ctrl+M`（#2585 で `Shift+C` / `Shift+M` から退避）。リスト専用なので
        // ツリーでは一致せず、`Ctrl`+英字は素の英字へ落ちないので何もしない（`K` / `M` を引かない）。
        assert_eq!(
            command_for(Chord::ctrl(KEY_K), Scope::List),
            Some(menu::IDM_TRANSFER_REGISTERED_COPY)
        );
        assert_eq!(
            command_for(Chord::ctrl(KEY_M), Scope::List),
            Some(menu::IDM_TRANSFER_REGISTERED_MOVE)
        );
        assert_eq!(command_for(Chord::ctrl(KEY_K), Scope::Tree), None);
        assert_eq!(command_for(Chord::ctrl(KEY_M), Scope::Tree), None);
        // 修飾なしの `C` / `M` はツリーでコピー / 移動のまま。
        assert_eq!(
            command_for(Chord::plain(KEY_C), Scope::Tree),
            Some(menu::IDM_EDIT_COPY)
        );
        assert_eq!(
            command_for(Chord::plain(KEY_M), Scope::Tree),
            Some(menu::IDM_EDIT_MOVE)
        );
        // `Shift` 専用束縛が単押しのフォールバックに勝つ側は `Shift+Delete` で見る。
        assert_eq!(
            command_for(Chord::shift(VK_DELETE.0), Scope::List),
            Some(menu::IDM_EDIT_DELETE_PERMANENT)
        );
    }

    /// ターミナルをここで開く（#1494）。`Shift+F4` はリスト / ツリー双方で効き、**単押しの `F4` は
    /// 空きのまま**（#1576 で素通しへ戻したのを保つ）。
    ///
    /// 単押しへ引きずられる変異（`Chord::shift` を `Chord::plain` に書き換える等）は下段の
    /// `None` が捕まえる。横取り側の等式は `key_mapping` の
    /// `test_should_handle_in_list_view_shift_only_bindings` と `free_keys` の
    /// `free_keys_are_not_intercepted_in_views`。
    #[test]
    fn shift_f4_opens_the_terminal_and_leaves_plain_f4_free() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F4;
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::shift(VK_F4.0), scope),
                Some(menu::IDM_TOOLS_OPEN_TERMINAL)
            );
            assert_eq!(command_for(Chord::plain(VK_F4.0), scope), None);
        }
        // `Ctrl+F4`（タブを閉じる）は別レーンの別コマンドのまま。
        assert_eq!(
            command_for(Chord::ctrl(VK_F4.0), Scope::Any),
            Some(menu::IDM_TAB_CLOSE)
        );
    }

    /// 対ペインへのフォーカス一発切替（#1404）。`F6` はスコープに依らず引け、入力欄フォーカス中
    /// （`focus_independent_command_for`）からも横取りできる。`Shift+F6` は修飾フォールバックで
    /// 同じコマンドへ解決される（このキーには `Shift` 専用の別割当が無いため）。
    #[test]
    fn f6_focuses_the_other_pane_from_anywhere() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F6;
        for scope in [Scope::Any, Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(VK_F6.0), scope),
                Some(menu::IDM_PANE_FOCUS_OTHER)
            );
        }
        assert_eq!(
            focus_independent_command_for(Chord::plain(VK_F6.0), Scope::List),
            Some(menu::IDM_PANE_FOCUS_OTHER)
        );
        assert_eq!(
            command_for(Chord::shift(VK_F6.0), Scope::Any),
            Some(menu::IDM_PANE_FOCUS_OTHER)
        );
    }

    /// 左右の絶対指定（#1404）は既定キーを持たないが、利用者がファンクションキーへ割り当てれば
    /// `F6` と同じく入力欄フォーカス中からも抜ける。許可リストから左右を外す変異を入れると落ちる
    /// ——外すと commands.md の「アドレスバーから一覧へ戻すキーとして割り当てられる」が偽になる。
    #[test]
    fn user_bound_function_keys_reach_the_absolute_pane_focus() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F7, VK_F8};
        // 既定では未束縛なので抜けない（意図せず既定キーを配っていない）。
        for key in [VK_F7.0, VK_F8.0] {
            assert_eq!(
                focus_independent_command_for(Chord::plain(key), Scope::List),
                None
            );
        }
        let bound = [
            b(Chord::plain(VK_F7.0), Scope::Any, menu::IDM_PANE_FOCUS_LEFT),
            b(
                Chord::plain(VK_F8.0),
                Scope::Any,
                menu::IDM_PANE_FOCUS_RIGHT,
            ),
        ];
        assert_eq!(
            focus_independent_command_for_in(&bound, Chord::plain(VK_F7.0), Scope::List),
            Some(menu::IDM_PANE_FOCUS_LEFT)
        );
        assert_eq!(
            focus_independent_command_for_in(&bound, Chord::plain(VK_F8.0), Scope::List),
            Some(menu::IDM_PANE_FOCUS_RIGHT)
        );
    }

    /// パターン一括マーク（#860）。`G` / `Shift+Home` はリスト専用で、ツリーでは未束縛。
    #[test]
    fn mark_keys_are_bound_in_the_list_scope_only() {
        for (chord, id) in [
            (Chord::plain(KEY_G), menu::IDM_MARK_PATTERN),
            (Chord::shift(VK_HOME.0), menu::IDM_MARK_INVERT),
        ] {
            assert_eq!(command_for(chord, Scope::List), Some(id));
            assert_eq!(command_for(chord, Scope::Tree), None);
        }
    }

    #[test]
    fn low_frequency_mark_commands_have_no_default_binding() {
        // 直前パターンのトグルとフォルダー比較マークは #1525 で既定キー（`End` / `W`）を手放した。
        // レジストリには居るので `[keybindings]` から割り当て直せる（そちらは
        // `every_registry_command_can_be_bound` が全件で担保する）。ここは
        // `path_copy_commands_have_no_default_binding` と同じく「既定表へ戻っていないこと」だけを見る。
        for command in [menu::IDM_MARK_PATTERN_TOGGLE, menu::IDM_COMPARE_MARK] {
            assert!(
                !BINDINGS.iter().any(|b| b.command == command),
                "コマンド {command} に既定キーが復活している"
            );
        }
        // 元のキーは両 scope で未束縛。`W` は英字なのでリストでは消費のみ、
        // ツリーでは素通しになり、どちらでも何も起きない（`handlers/` の routing table が固定。#2348）。
        for chord in [Chord::plain(VK_END.0), Chord::plain(KEY_W)] {
            for scope in [Scope::List, Scope::Tree] {
                assert_eq!(command_for(chord, scope), None);
            }
        }
    }

    /// アドレスバーへのフォーカスは #1526 で既定キー `4` を手放し、#2587 で `Ctrl+L` を得た。
    ///
    /// `4` は空きのまま戻さない（表示モードの `1`〜`3` と意味が揃わない）。`Tab` 巡回（#1532）と
    /// コマンドパレット（`focus_address_bar_is_in_the_palette` が固定）の入口も残る。
    #[test]
    fn focus_address_bar_is_ctrl_l_not_four() {
        let chords: Vec<Chord> = BINDINGS
            .iter()
            .filter(|b| b.command == menu::IDM_OMNIBAR_EDIT)
            .map(|b| b.chord)
            .collect();
        assert_eq!(
            chords,
            vec![Chord::ctrl(KEY_L)],
            "focus-address-bar の既定キーは Ctrl+L だけ"
        );
        // `4` は両 scope で未束縛。表示モードの `1`〜`3` は残る。
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(command_for(Chord::plain(KEY_4), scope), None);
            assert_eq!(
                command_for(Chord::plain(KEY_3), scope),
                Some(menu::IDM_VIEW_TREE)
            );
        }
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

    /// `End` は #1525 で束縛を手放したので横取りされない＝リスト / ツリーとも**コントロール
    /// 既定の末尾移動へ戻る**。`Home` は `select-all-toggle` の束縛が残るため横取りされたまま
    /// で、先頭 / 末尾は非対称になる（#1379 で `Home` 側は現状維持と決めた。先頭 / 末尾移動の
    /// 整備は #1390）。
    #[test]
    fn end_falls_through_to_the_control_but_home_does_not() {
        assert!(!intercept_in_view(VK_END.0, Scope::List));
        assert!(intercept_in_view(VK_HOME.0, Scope::List));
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
        assert!(!intercept_in_view(VK_LEFT.0, Scope::List));
        assert!(!intercept_in_view(VK_RIGHT.0, Scope::List));
        assert!(intercept_alt_in_view(VK_LEFT.0, Scope::List));
        assert!(intercept_alt_in_view(VK_RIGHT.0, Scope::List));
        // Alt 束縛の無いコマンドキーは Alt 経路の横取り対象にならない。
        assert!(!intercept_alt_in_view(KEY_K, Scope::List));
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
        assert!(intercept_in_view(VK_F5.0, Scope::List));
    }

    /// プレビュー（#795 / #1531）。`F3` はスコープに依らず同じコマンドで、対象はアクティブペインの
    /// 選択。横取り対象でもあること（ビューの既定へ素通しさせない）を併せて押さえる。
    #[test]
    fn f3_is_bound_to_preview_in_both_scopes() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(VK_F3.0), scope),
                Some(menu::IDM_VIEW_PREVIEW)
            );
        }
        assert!(intercept_in_view(VK_F3.0, Scope::List));
    }

    /// #1531 でプレビューが `F3` へ一本化された結果、`F11` は予約でも既定束縛でもなくなった。
    ///
    /// 予約のままだと `[keybindings]` で拾い直せず、束縛を残すと 1 コマンドが 2 キーを占め続ける。
    /// 旧実装の予約判定は修飾を見なかったので、`Shift+F11` / `Ctrl+F11` も巻き添えで塞がっていた
    /// ——3 chord とも空いたことを押さえる。
    #[test]
    fn f11_is_neither_reserved_nor_bound() {
        for chord in [
            Chord::plain(VK_F11.0),
            Chord::shift(VK_F11.0),
            Chord::ctrl(VK_F11.0),
        ] {
            assert!(!parse::is_reserved(chord), "F11 系は予約しない: {chord:?}");
            for scope in [Scope::List, Scope::Tree] {
                assert_eq!(command_for(chord, scope), None);
            }
        }
        // 未割当なので、ビューの既定へ素通しする側（横取りしない）。
        assert!(!intercept_in_view(VK_F11.0, Scope::List));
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
        assert!(intercept_in_view(VK_F1.0, Scope::List));
        // `Ctrl`+英字（インクリメンタルサーチ予約）に抵触しない選択であることの明示。
        assert!(!parse::is_reserved(Chord::plain(VK_F1.0)));
    }

    /// テキスト入力中でも効かせるコマンド（#906 / #1362）。
    ///
    /// 抜けるのは `F1`（ヘルプ）と `F3`（プレビューの開閉）だけで、他のファンクションキー束縛は
    /// 抜けない。`F3` が加わったのは #1362 で、プレビュー自身がフォーカスを持てるようになった
    /// 結果「そこに居ると閉じられない」片道の状態ができたため。
    ///
    /// [`GlobalKeyHandler`]: super::handlers::global::GlobalKeyHandler
    /// 一覧 / ツリーでは、グローバル段のフォーカス非依存コマンドが二段ストロークの
    /// プレフィックスに譲る（#1351。PR#2345 のレビュー指摘）。`"Shift+F1 K"` は完全一致の単打
    /// しか外さないので既定の `F1` は残り、譲らないと修飾フォールバックで `Shift+F1` がヘルプになる。
    #[test]
    fn the_global_stage_yields_to_a_prefix_in_views() {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        let config = AppConfig {
            keybindings: Some(
                [(
                    "Shift+F1 K".to_string(),
                    KeybindingEntry::Command("new-folder".to_string()),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        };
        let table = merge::build_effective(&config).table;
        let shift_f1 = Chord::shift(VK_F1.0);
        // 前提: 譲らない引き方だと修飾フォールバックでヘルプを引いてしまう。
        assert_eq!(
            focus_independent_command_for_in(&table, shift_f1, Scope::List),
            Some(menu::IDM_HELP_SHORTCUTS)
        );
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                focus_independent_command_in_view_of(&table, shift_f1, scope),
                None,
                "{scope:?}"
            );
            // プレフィックスでない `F1` は従来どおりグローバル段で開く。
            assert_eq!(
                focus_independent_command_in_view_of(&table, Chord::plain(VK_F1.0), scope),
                Some(menu::IDM_HELP_SHORTCUTS)
            );
        }
    }

    /// 文脈別の節で `F3` を一覧側だけ書き換えても、ツリー側に残った `F3`（プレビューの開閉）は
    /// 入力欄から引ける（#1351）。書き換えていない側は `Any` ではなく `Tree` へ付け替えられるので、
    /// `Any` だけで引くとアドレスバー・プレビューの検索欄から `F3` が消え、「今いるペインを
    /// 閉じられない」片道（#1362）に戻る。
    #[test]
    fn a_section_split_keeps_the_other_half_focus_independent() {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        let config = AppConfig {
            keybindings: Some(
                [(
                    "list".to_string(),
                    KeybindingEntry::Section(
                        [("F3".to_string(), "refresh".to_string())]
                            .into_iter()
                            .collect(),
                    ),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        };
        let table = merge::build_effective(&config).table;
        let f3 = Chord::plain(VK_F3.0);
        assert_eq!(
            focus_independent_command_for_in(&table, f3, Scope::Tree),
            Some(menu::IDM_VIEW_PREVIEW),
            "ツリーへ戻る入力欄から F3 が引けない"
        );
        // 一覧側は更新（フォーカス非依存ではない）に書き換えたので、入力欄では引かない。
        assert_eq!(
            focus_independent_command_for_in(&table, f3, Scope::List),
            None
        );
    }

    #[test]
    fn only_help_and_preview_are_focus_independent() {
        assert_eq!(
            focus_independent_command_for(Chord::plain(VK_F1.0), Scope::List),
            Some(menu::IDM_HELP_SHORTCUTS)
        );
        assert_eq!(
            focus_independent_command_for(Chord::plain(VK_F3.0), Scope::List),
            Some(menu::IDM_VIEW_PREVIEW)
        );
        // 修飾フォールバックで Ctrl / Shift 併用も同じコマンドへ落ちる。
        assert_eq!(
            focus_independent_command_for(Chord::ctrl(VK_F1.0), Scope::List),
            Some(menu::IDM_HELP_SHORTCUTS)
        );
        // 他のファンクションキー束縛は許可リストに無いので抜けない（入力欄で更新やその場編集が
        // 走らない）。**`F5`（更新）と `F2`（その場編集）を足さないことがこの表の主旨**で、
        // 許可リストが増えるたびにここで意図を問い直す。
        for key in [VK_F2.0, VK_F5.0] {
            assert_eq!(
                focus_independent_command_for(Chord::plain(key), Scope::List),
                None
            );
        }
        // 文字を生むキーは、たとえ許可リストのコマンドを引いても抜けない（#41 の再割当対策）。
        assert!(!is_function_key(KEY_K));
        assert!(!is_function_key(VK_SPACE.0));
        assert!(is_function_key(VK_F1.0));
    }

    /// プレビューの送り（#1408）は許可リストに載っているが、**既定では抜けない**。
    ///
    /// 空きがあってもキーを配らない方針（#1379 / #1574）どおり既定束縛を持たないので、
    /// `command_for` が引けず `None` になる。ここが `Some` になったら、意図せず既定キーを
    /// 配ったということ。
    #[test]
    fn the_preview_advance_is_not_focus_independent_until_it_is_bound() {
        // `F11` は #1531 で予約解除されて未割当のまま（送りを割り当てる想定のキー）。
        for chord in [
            Chord::plain(VK_F11.0),
            Chord::shift(VK_F11.0),
            Chord::ctrl(VK_F11.0),
        ] {
            assert_eq!(focus_independent_command_for(chord, Scope::List), None);
        }
    }

    /// 利用者がファンクションキーへ割り当てれば、入力欄にフォーカスがあっても送りが抜ける
    /// （#1408）。
    ///
    /// **これが「仕組みだけ載せる」の意味そのもの。** 許可リストへ足すだけでは何も起きず、
    /// `[keybindings]` で `F11 = "preview-next"` と書いて初めてプレビュー本文・検索バー・
    /// アドレスバーから送れるようになる。許可リストから外す変異を入れると落ちる。
    #[test]
    fn a_user_bound_function_key_reaches_the_preview_advance() {
        let bound = [
            b(Chord::plain(VK_F11.0), Scope::Any, menu::IDM_PREVIEW_NEXT),
            b(Chord::shift(VK_F11.0), Scope::Any, menu::IDM_PREVIEW_PREV),
        ];

        assert_eq!(
            focus_independent_command_for_in(&bound, Chord::plain(VK_F11.0), Scope::List),
            Some(menu::IDM_PREVIEW_NEXT)
        );
        assert_eq!(
            focus_independent_command_for_in(&bound, Chord::shift(VK_F11.0), Scope::List),
            Some(menu::IDM_PREVIEW_PREV)
        );
    }

    /// 送りを**文字キー**へ割り当てた利用者では抜けない（#41 の再割当対策は送りにも効く）。
    ///
    /// 抜けてしまうと、プレビューの検索欄に `K` を打てなくなる。
    #[test]
    fn a_user_bound_letter_key_does_not_reach_the_preview_advance() {
        let bound = [b(Chord::plain(KEY_K), Scope::Any, menu::IDM_PREVIEW_NEXT)];

        assert_eq!(
            focus_independent_command_for_in(&bound, Chord::plain(KEY_K), Scope::List),
            None
        );
    }

    /// 許可リストのコマンドは既定表に実在する（宙に浮いた id を持たない）。
    ///
    /// **既定の束縛を意図して配っていないもの**（#1408 の送り）は
    /// [`FOCUS_INDEPENDENT_WITHOUT_DEFAULT_BINDING`] へ明示してあり、そちらは除いて数える。
    /// 除外を作らずに緩めると「id を書き間違えた」が素通りするので、除外側もコマンド表に
    /// 実在することを別途確かめる。
    #[test]
    fn focus_independent_commands_are_bound() {
        for &command in FOCUS_INDEPENDENT_COMMANDS {
            if FOCUS_INDEPENDENT_WITHOUT_DEFAULT_BINDING.contains(&command) {
                continue;
            }
            assert!(
                BINDINGS.iter().any(|b| b.command == command),
                "許可リストの id={command} に対応する既定束縛が無い"
            );
        }
    }

    /// 既定束縛を配っていない側も、**コマンドとしては実在する**（#1408）。
    ///
    /// 上の除外は「束縛が無い」を許すだけで、「id のタイポ」まで許してはいけない。
    #[test]
    fn focus_independent_commands_without_a_binding_still_exist() {
        use crate::presentation::command_registry::COMMANDS;
        for &command in FOCUS_INDEPENDENT_WITHOUT_DEFAULT_BINDING {
            assert!(
                FOCUS_INDEPENDENT_COMMANDS.contains(&command),
                "除外表の id={command} が許可リストに無い"
            );
            assert!(
                COMMANDS.iter().any(|c| c.id == command),
                "除外表の id={command} に対応するコマンドが無い"
            );
            assert!(
                !BINDINGS.iter().any(|b| b.command == command),
                "id={command} は既定束縛を持つので、除外表から外すこと"
            );
        }
    }

    /// プレビューの起動キーに `Space` を使わなかったこと（#40 → #1531）の回帰。`Space` は
    /// あふ / FD 系の選択トグルのままで、`Shift+Space` / `Ctrl+Space` も修飾フォールバックで
    /// そこへ落ちる。プレビューがこのキーを奪っていたら落ちる。
    #[test]
    fn space_still_toggles_selection_after_preview() {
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
    fn ctrl_b_is_registered_dialog_in_both_scopes() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::ctrl(KEY_B), scope),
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
        // `Ctrl+Home` は #1390 で先頭へのカーソルジャンプ専用の完全一致束縛に変わったため、
        // ここでは `Home`（全選択トグル）への修飾フォールバックの表明を外した
        // （`edge_jump_bindings_resolve_in_list_and_tree` が新しい解決先を固定する）。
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

    /// 先頭/末尾へのカーソルジャンプ（#1390）。`Scope::Any` で割り当てているため List / Tree の
    /// 両方で解決される——`Scope::List` だけに割り当てるとツリーの `Ctrl+End`（コントロール既定の
    /// 末尾移動）が Ctrl レーンで横取りされたまま未束縛で飲み込まれてしまう。`Ctrl+Shift+Home`
    /// / `Ctrl+Shift+End` も、修飾フォールバック（マーク反転 / 末尾までの範囲選択）より先に
    /// 完全一致で解決されることを確かめる。
    #[test]
    fn edge_jump_bindings_resolve_in_list_and_tree() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::ctrl(VK_HOME.0), scope),
                Some(menu::IDM_CURSOR_FIRST)
            );
            assert_eq!(
                command_for(Chord::ctrl(VK_END.0), scope),
                Some(menu::IDM_CURSOR_LAST)
            );
            assert_eq!(
                command_for(Chord::ctrl_shift(VK_HOME.0), scope),
                Some(menu::IDM_EXTEND_TO_FIRST)
            );
            assert_eq!(
                command_for(Chord::ctrl_shift(VK_END.0), scope),
                Some(menu::IDM_EXTEND_TO_LAST)
            );
        }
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
            KEY_L,
            KEY_BACKSLASH,
            KEY_1,
            VK_SPACE.0,
            VK_HOME.0,
            VK_DELETE.0,
        ] {
            assert!(
                intercept_in_view(key, Scope::List),
                "key {key:#x} should be intercepted"
            );
        }
        // Ctrl 専用のタブ操作キー（単独押下）は横取りしない。既定キーを手放した `End` / `W`
        // （#1525）も同じく横取りしない。`End` はコントロール既定（末尾移動）へ戻り、`W` は英字なので
        // リストでは消費のみ・ツリーでは素通しで何も起きない（先頭文字ジャンプは無い、#2348）。
        // 取り消し / やり直しを手放した `Z` / `Y`（#2586）も同じ。
        for key in [VK_PRIOR.0, VK_NEXT.0, VK_END.0, KEY_W, KEY_Z, KEY_Y] {
            assert!(
                !intercept_in_view(key, Scope::List),
                "key {key:#x} must pass through"
            );
        }
    }

    /// 取り消し / やり直しは単押しの英字（`Shift` 併用を含む）で走らない（#2586）。
    ///
    /// 単押しの `Z` / `Y` は誤打で Undo が走る事故の元だったので外した。`Shift` 併用も見るのは、
    /// 修飾フォールバックで `Shift+Z` が素の `Z` の束縛へ落ちるため——束縛を戻すとどちらでも落ちる。
    #[test]
    fn undo_redo_have_no_single_letter_default() {
        for key in [KEY_Z, KEY_Y] {
            for chord in [Chord::plain(key), Chord::shift(key)] {
                for scope in [Scope::List, Scope::Tree] {
                    let command = command_for(chord, scope);
                    assert!(
                        command != Some(menu::IDM_EDIT_UNDO)
                            && command != Some(menu::IDM_EDIT_REDO),
                        "{chord:?}（{scope:?}）が取り消し / やり直しへ引き当たった: {command:?}"
                    );
                }
            }
        }
    }

    /// `Ctrl` 併用の横取りレーン（#1574）。`Ctrl` 束縛のあるキーだけを拾う。
    ///
    /// 呼び出し側（[`should_handle_in_list_view`]）が `Ctrl` 押下時にだけ引くので、ここが true
    /// でも単独押下がコントロール既定を失うことはない——その非対称こそが
    /// [`intercept_in_view`] と分けている理由なので、両者が同じキーで逆の答えを返すことを
    /// 1 つのテストで押さえる。
    ///
    /// [`should_handle_in_list_view`]: super::key_mapping::should_handle_in_list_view
    #[test]
    fn ctrl_lane_intercepts_ctrl_bindings_only() {
        use crate::presentation::keyboard::key_mapping;

        // 既定の Ctrl 専用束縛（タブ操作）。単独押下側のレーンは false のまま。
        for key in [VK_INSERT.0, VK_F4.0, VK_PRIOR.0, VK_NEXT.0] {
            assert!(
                intercept_ctrl_in_view(key, Scope::List),
                "key {key:#x} は Ctrl レーンで横取りされるべき"
            );
            assert!(
                !intercept_in_view(key, Scope::List),
                "key {key:#x} の単独押下はコントロール既定へ素通しすべき"
            );
        }
        // `Ctrl`+英字の束縛（#2585 で退避した `Ctrl+K` など）は Ctrl レーンで拾い、単独の `K` は
        // 別の（修飾なしの）束縛を持つので単独押下側のレーンも true のまま。
        assert!(intercept_ctrl_in_view(KEY_K, Scope::List));
        assert!(intercept_in_view(KEY_K, Scope::List));
        // 非 Ctrl 束縛しか持たないコマンドキーは Ctrl レーンの対象外（`Ctrl+Delete` 等は
        // 修飾フォールバックで `Delete` へ落ちるが、横取り自体は非 Ctrl レーンが済ませている）。
        // `Home` は #1390 で `Ctrl+Home`（先頭へのカーソルジャンプ）が付いたため、この列からは
        // 外してある（`edge_jump_bindings_resolve_in_list_and_tree` が Ctrl レーンの解決先を見る）。
        for key in [VK_SPACE.0, VK_DELETE.0, VK_F5.0] {
            assert!(
                !intercept_ctrl_in_view(key, Scope::List),
                "key {key:#x} に Ctrl 束縛は無い"
            );
            assert!(intercept_in_view(key, Scope::List));
        }
        // 矢印は素通し集合なので、**vkey 単位のレーンの答えに関わらず**完全一致レーンだけが効く
        // （#1575）。`Alt+←/→`（履歴移動）に加えて `Ctrl+←/→`（ドライブ巡回、#1491）を持つため
        // `Ctrl` レーンは true を返すが、per-control ハンドラーは `is_pass_through_key` で手前に
        // 振り分けるのでそこへは届かない（`handlers::{list_view,tree_view}` の
        // `pass_through_keys_are_stolen_only_on_an_exact_default_binding` が実挙動側を固定する）。
        for key in [VK_LEFT.0, VK_RIGHT.0] {
            assert!(
                key_mapping::is_pass_through_key(key),
                "key {key:#x} は素通し集合であるべき（完全一致レーンの担当）"
            );
            assert!(
                !intercept_in_view(key, Scope::List),
                "矢印に修飾なしの束縛は無い"
            );
            assert!(intercept_alt_in_view(key, Scope::List));
        }
        // 未割当キーはどのレーンにも載らない。
        assert!(!intercept_ctrl_in_view(KEY_J, Scope::List));
        // `End` は #1390 で `Ctrl+End`（末尾へのカーソルジャンプ）が付いたため、Ctrl レーンは
        // true に変わった。単押し `End` は素通しのまま（コントロール既定の末尾移動、#1525）。
        assert!(intercept_ctrl_in_view(VK_END.0, Scope::List));
        assert!(!intercept_in_view(VK_END.0, Scope::List));
    }

    /// ドライブ巡回（#1491）は `Ctrl+←` / `Ctrl+→` の**完全一致でだけ**横取りされる。
    ///
    /// この帯を決めるのは [`intercept_exact_in_view`] なので、書いた chord そのもの以外は
    /// コントロール既定のまま残る——グループ表示の `←` / `→`（畳む / 展開、#1291）、ツリーの
    /// 折りたたみ、`Shift+←` の範囲選択がこれに当たる。`Ctrl+Shift+←` は
    /// [`command_for`] の修飾フォールバックでは巡回コマンドへ落ちるが、**横取りされないので
    /// そこまで届かない**（#1575 が意図的に残した非対称）。
    #[test]
    fn drive_cycling_is_bound_to_ctrl_arrows_only_on_an_exact_match() {
        let ctrl_shift = |key| Chord {
            key,
            ctrl: true,
            shift: true,
            alt: false,
        };
        for scope in [Scope::List, Scope::Tree] {
            for (key, id) in [
                (VK_LEFT.0, menu::IDM_NAV_PREV_DRIVE),
                (VK_RIGHT.0, menu::IDM_NAV_NEXT_DRIVE),
            ] {
                assert_eq!(command_for(Chord::ctrl(key), scope), Some(id));
                assert!(
                    intercept_exact_in_view(Chord::ctrl(key), scope),
                    "key {key:#x} の Ctrl 段は横取りされるべき"
                );
                for chord in [Chord::plain(key), Chord::shift(key), ctrl_shift(key)] {
                    assert!(
                        !intercept_exact_in_view(chord, scope),
                        "{chord:?} はコントロール既定へ素通しすべき"
                    );
                }
            }
        }
        // 同じキーの `Alt` 段（履歴移動、#1037）は置き換わっていない。
        assert_eq!(
            command_for(Chord::alt(VK_LEFT.0), Scope::Any),
            Some(menu::IDM_NAV_BACK)
        );
        assert_eq!(
            command_for(Chord::alt(VK_RIGHT.0), Scope::Any),
            Some(menu::IDM_NAV_FORWARD)
        );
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
        assert!(intercept_in_view(KEY_V, Scope::List));
    }

    #[test]
    fn path_copy_commands_have_no_default_binding() {
        // パス / 名前 / フォルダーパスのコピー（#863）はメニュー・パレット専用。
        //
        // `V` / `Shift+V` は #855 でビューアーへ明け渡した。既定キーは無いが、レジストリに
        // 居るので `[keybindings]` で好きな chord へ割り当て直せる（そちらは
        // `every_registry_command_can_be_bound` が担保する）。`copy-parent-path` は #1530 まで
        // カタログ非掲載で割当もできなかった。ここは「既定表へ戻っていないこと」だけを見る。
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
        // O / Ctrl+O（#2585 で Shift+O から退避）はフォーカス非依存（#869）。同期はアクティブペイン基準で、ツリーに
        // フォーカスがあっても同じコマンドになる。
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(KEY_O), scope),
                Some(menu::IDM_PANE_SYNC_TO_OTHER)
            );
            // Ctrl 専用束縛が完全一致で先に決まり、Ctrl+英字は素の O（逆方向）へ落ちない。
            assert_eq!(
                command_for(Chord::ctrl(KEY_O), scope),
                Some(menu::IDM_PANE_SYNC_FROM_OTHER)
            );
        }
        // 横取り対象（リストの型入力へ流さない）。
        assert!(intercept_in_view(KEY_O, Scope::List));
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
    ///
    /// `F6` は #1404 で `focus-other-pane` の既定キーになったので、未束縛の代表は `F7` に移した。
    #[test]
    fn unbound_chords_fall_through_to_the_control() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_BACK, VK_DOWN, VK_F7, VK_LEFT, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
        };
        for key in [
            VK_UP.0,
            VK_DOWN.0,
            VK_LEFT.0,
            VK_RIGHT.0,
            VK_RETURN.0,
            VK_TAB.0,
            VK_BACK.0,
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
                !intercept_in_view(key, Scope::List),
                "key {key:#x} は横取りせずコントロール既定へ渡すべき"
            );
        }
    }

    /// `Shift`+英字・`Ctrl+Shift`+英字はインクリメンタルサーチの予約（#895 / #2585 の回帰ガード）。
    /// 既定表がこの領域を一切使わず、設定ファイルからも割り当てられないことを A–Z 全件で押さえる。
    /// 一方 `Ctrl`+英字は既定では予約でなく、割り当てられる（#2585 より前は逆だった）。
    /// `forward = "Ctrl"` と明示した設定では従来どおり `Ctrl`+英字が予約になる。
    #[test]
    fn shift_alpha_is_reserved_for_incremental_search() {
        for bnd in BINDINGS {
            assert!(
                !(bnd.chord.shift && !bnd.chord.alt && (0x41..=0x5A).contains(&bnd.chord.key)),
                "既定束縛 {:?} が Shift+英字 / Ctrl+Shift+英字（インクリメンタルサーチ予約）を奪っている",
                bnd.chord
            );
        }
        let legacy_ctrl = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
            }),
            backward: Some(Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
            }),
        };
        for key in 0x41..=0x5Au16 {
            for ctrl in [false, true] {
                let chord = Chord {
                    key,
                    ctrl,
                    shift: true,
                    alt: false,
                };
                assert!(
                    parse::is_reserved(chord),
                    "{chord:?} は設定ファイルからも割り当て不可であるべき"
                );
            }
            let ctrl_alpha = Chord::ctrl(key);
            assert!(
                !parse::is_reserved(ctrl_alpha),
                "{ctrl_alpha:?} は既定では予約でない"
            );
            assert!(
                parse::is_reserved_with(ctrl_alpha, legacy_ctrl),
                "{ctrl_alpha:?} は forward = \"Ctrl\" 明示の設定では予約のまま"
            );
        }
    }

    /// #2584 の新割当表 §4（#2587）の `Ctrl`+英字 10 個が、一覧とツリーのそれぞれで表どおりの
    /// コマンドを引き、`Ctrl` レーンで横取りされる。
    ///
    /// 落ちるのは、コマンドの取り違え・scope の付け間違い（`Ctrl+A` を `Any` にするとツリーで
    /// 見えない一覧を全選択する。`Ctrl+C` を `List` にするとツリーのノードをコピーできない）・
    /// 行の削除のいずれか。
    #[test]
    fn a4_ctrl_alpha_defaults_follow_the_2584_table() {
        // (key, 一覧で引くコマンド, ツリーで引くコマンド)
        let cases: &[(u16, usize, Option<usize>)] = &[
            (
                KEY_C,
                menu::IDM_CLIPBOARD_COPY,
                Some(menu::IDM_CLIPBOARD_COPY),
            ),
            (
                KEY_X,
                menu::IDM_CLIPBOARD_CUT,
                Some(menu::IDM_CLIPBOARD_CUT),
            ),
            (
                KEY_V,
                menu::IDM_CLIPBOARD_PASTE,
                Some(menu::IDM_CLIPBOARD_PASTE),
            ),
            (KEY_Z, menu::IDM_EDIT_UNDO, Some(menu::IDM_EDIT_UNDO)),
            (KEY_Y, menu::IDM_EDIT_REDO, Some(menu::IDM_EDIT_REDO)),
            (KEY_A, menu::IDM_EDIT_SELECT_ALL, None),
            (KEY_L, menu::IDM_OMNIBAR_EDIT, Some(menu::IDM_OMNIBAR_EDIT)),
            (KEY_T, menu::IDM_TAB_NEW, Some(menu::IDM_TAB_NEW)),
            (KEY_W, menu::IDM_TAB_CLOSE, Some(menu::IDM_TAB_CLOSE)),
            (
                KEY_F,
                menu::IDM_OMNIBAR_SEARCH,
                Some(menu::IDM_OMNIBAR_SEARCH),
            ),
        ];
        for &(key, list, tree) in cases {
            let chord = Chord::ctrl(key);
            let name = char::from(key as u8);
            assert_eq!(
                command_for_in(BINDINGS, chord, Scope::List),
                Some(list),
                "一覧の Ctrl+{name}"
            );
            assert_eq!(
                command_for_in(BINDINGS, chord, Scope::Tree),
                tree,
                "ツリーの Ctrl+{name}"
            );
            for scope in [Scope::List, Scope::Tree] {
                assert!(
                    intercept_ctrl_in_view_of(BINDINGS, key, scope),
                    "Ctrl+{name} が {scope:?} の Ctrl レーンで横取りされない"
                );
            }
        }
    }

    /// #1380: `IncrementalSearchKeys::from_config` の既定・不正値フォールバック・衝突解決、
    /// および `direction` の判定条件（英字のみ・修飾完全一致）。
    #[test]
    fn isearch_keys_from_config_defaults_and_conflict() {
        fn isearch_cfg(forward: Option<&str>, backward: Option<&str>) -> AppConfig {
            AppConfig {
                incremental_search: Some(crate::domain::config::IncrementalSearchConfig {
                    forward: forward.map(str::to_string),
                    backward: backward.map(str::to_string),
                    match_mode: None,
                }),
                ..Default::default()
            }
        }

        let ctrl = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
        };
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            alt: false,
        };
        let shift = Modifiers {
            ctrl: false,
            shift: true,
            alt: false,
        };

        // 未設定（セクションごと無い）→ 既定。正方向は #2585 で `Ctrl` から `Shift` へ移った。
        let defaults = IncrementalSearchKeys::from_config(&AppConfig::default());
        assert_eq!(defaults.forward, Some(shift));
        assert_eq!(defaults.backward, Some(ctrl_shift));

        // `backward` だけを書いた旧 config（#2585 より前は forward=Ctrl が暗黙）。新しい既定の
        // forward（Shift）と同じ backward なら forward に旧既定の Ctrl を当て、逆方向を生かす。
        // 落ちるのは、新しい既定を当てて下の衝突解決が backward を黙って消したとき。
        let backward_only_shift =
            IncrementalSearchKeys::from_config(&isearch_cfg(None, Some("Shift")));
        assert_eq!(backward_only_shift.forward, Some(ctrl));
        assert_eq!(backward_only_shift.backward, Some(shift));
        // 新しい既定と衝突しない backward だけなら、forward は新しい既定へ移る。
        let backward_only_alt = IncrementalSearchKeys::from_config(&isearch_cfg(None, Some("Alt")));
        assert_eq!(backward_only_alt.forward, Some(shift));
        // 明示の forward = "none" は旧既定へ倒さない（書いていないのとは別）。
        let none_and_shift =
            IncrementalSearchKeys::from_config(&isearch_cfg(Some("none"), Some("Shift")));
        assert_eq!(none_and_shift.forward, None);
        assert_eq!(none_and_shift.backward, Some(shift));

        // `forward = "Ctrl"` を明示した利用者は、新しい既定へ移さずその値を尊重する（#2585）。
        let explicit_ctrl = IncrementalSearchKeys::from_config(&isearch_cfg(Some("Ctrl"), None));
        assert_eq!(explicit_ctrl.forward, Some(ctrl));
        assert_eq!(explicit_ctrl.backward, Some(ctrl_shift));

        // forward/backward が None（セクションはあるが値なし）→ それぞれ既定。
        let both_unset = IncrementalSearchKeys::from_config(&isearch_cfg(None, None));
        assert_eq!(both_unset, defaults);

        // 解釈不能な値 → 既定へ戻る。
        let invalid = IncrementalSearchKeys::from_config(&isearch_cfg(Some("Win"), Some("Nope")));
        assert_eq!(invalid, defaults);

        // "none" は明示的な割り当てなし。
        let none_forward = IncrementalSearchKeys::from_config(&isearch_cfg(Some("none"), None));
        assert_eq!(none_forward.forward, None);
        assert_eq!(none_forward.backward, Some(ctrl_shift));

        // forward == backward → backward を無効化。
        let conflict = IncrementalSearchKeys::from_config(&isearch_cfg(Some("Alt"), Some("Alt")));
        assert_eq!(
            conflict.forward,
            Some(Modifiers {
                ctrl: false,
                shift: false,
                alt: true
            })
        );
        assert_eq!(conflict.backward, None);

        // どちらも "none" → 両方とも割り当てなし。
        let both_none = IncrementalSearchKeys::from_config(&isearch_cfg(Some("none"), Some("")));
        assert_eq!(both_none.forward, None);
        assert_eq!(both_none.backward, None);

        // direction: Shift と Ctrl+Shift を取り違えない。英字以外は None。
        assert_eq!(
            defaults.direction(Chord::shift(KEY_F)),
            Some(SearchDirection::Forward)
        );
        assert_eq!(
            defaults.direction(Chord::ctrl(KEY_F)),
            None,
            "既定では Ctrl+英字は起動キーでない（#2585）"
        );
        assert_eq!(
            defaults.direction(Chord {
                key: KEY_F,
                ctrl: true,
                shift: true,
                alt: false
            }),
            Some(SearchDirection::Backward)
        );
        // Ctrl+Alt（AltGr 帯）は forward の完全一致にならない。
        assert_eq!(
            explicit_ctrl.direction(Chord {
                key: KEY_F,
                ctrl: true,
                shift: false,
                alt: true
            }),
            None
        );
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F4;
        assert_eq!(defaults.direction(Chord::shift(VK_F4.0)), None);
        assert_eq!(explicit_ctrl.direction(Chord::ctrl(VK_F4.0)), None);
    }

    /// 割り当てていない `Ctrl`+英字は素の英字のコマンドへ落ちない（#2585）。
    ///
    /// `Ctrl`+英字はインクリメンタルサーチの予約だったので、修飾フォールバックの `Ctrl` を外す段は
    /// 英字に対して一度も走っていなかった。予約が外れたいま、ここが緩むと `Ctrl+R` で名前変更、
    /// `Ctrl+N` で新規ファイルが走る。2 打目（[`sequence_command_in`]）も同じ列を通る。
    /// 対照として、英字以外の `Ctrl` フォールバック（`Ctrl+F6` → `F6`）と、`Shift` だけを外す段
    /// （`Ctrl+Shift+K` → `Ctrl+K`）は残ることも見る。
    #[test]
    fn ctrl_alpha_does_not_fall_back_to_plain_letter() {
        for (key, plain_command) in [
            (KEY_R, menu::IDM_EDIT_RENAME),
            (KEY_N, menu::IDM_FILE_NEW),
            (KEY_E, menu::IDM_FILE_EDIT),
        ] {
            assert_eq!(
                command_for_in(BINDINGS, Chord::plain(key), Scope::List),
                Some(plain_command),
                "前提: 素の英字には既定束縛がある"
            );
            for scope in [Scope::List, Scope::Tree] {
                assert_eq!(
                    command_for_in(BINDINGS, Chord::ctrl(key), scope),
                    None,
                    "Ctrl+{} が素の英字のコマンドへ落ちた（{scope:?}）",
                    char::from(key as u8)
                );
            }
        }
        assert_eq!(
            command_for_in(BINDINGS, Chord::ctrl(VK_F6.0), Scope::List),
            Some(menu::IDM_PANE_FOCUS_OTHER),
            "英字以外の Ctrl フォールバックは残す"
        );
        assert_eq!(
            command_for_in(BINDINGS, Chord::ctrl_shift(KEY_K), Scope::List),
            Some(menu::IDM_TRANSFER_REGISTERED_COPY),
            "Shift を外す段は Ctrl+英字でも残す（Ctrl+Shift+K → Ctrl+K）"
        );

        // 2 打目も同じ規則。`"Shift+F1 R" = rename` を書いた表で `Shift+F1` → `Ctrl+R` は引かない。
        let prefix = Chord::shift(VK_F1.0);
        let mut table = BINDINGS.to_vec();
        table.push(Binding {
            then: Some(Chord::plain(KEY_R)),
            ..b(prefix, Scope::Any, menu::IDM_EDIT_RENAME)
        });
        assert_eq!(
            sequence_command_in(&table, prefix, Chord::plain(KEY_R), Scope::List),
            Some(menu::IDM_EDIT_RENAME)
        );
        assert_eq!(
            sequence_command_in(&table, prefix, Chord::ctrl(KEY_R), Scope::List),
            None,
            "2 打目の Ctrl+R が R へ落ちた"
        );
    }

    /// 既定表の各束縛は、そのコマンドがレジストリで宣言している scope と一致する（#1530）。
    ///
    /// 一致しないと、そのコマンド名を `[keybindings]` に書いて再割当したときに**別スコープへ
    /// 移ってしまう**（`I` を書き換えたらリスト版のつもりがツリーでしか効かない、等）。
    /// 旧 `catalog_covers_every_default_binding` の後継で、突き合わせ先がカタログから
    /// レジストリへ変わった。
    #[test]
    fn default_bindings_agree_with_the_declared_scope() {
        for bnd in BINDINGS {
            let Some(command) = command_registry::by_id(bnd.command) else {
                // ユーザー定義コマンドの帯（#1344）は既定表に現れない。
                panic!("既定束縛の id={} がレジストリに無い", bnd.command);
            };
            assert_eq!(
                command.scope, bnd.scope,
                "'{}' の既定束縛 scope={:?} がレジストリの宣言 scope={:?} と食い違う",
                command.name, bnd.scope, command.scope
            );
        }
    }

    /// レジストリの全コマンドへキーを割り当てられる（#1530 の本体）。
    ///
    /// かつては `COMMAND_CATALOG` に載る 55 件だけが割当可能で、`batch-rename` /
    /// `toggle-hidden` / `open-terminal` など 49 件は名前が実在しても `None` で弾かれていた。
    /// 「既定キーを持たない」と「割り当てられない」が別物であることをここで固定する。
    #[test]
    fn every_registry_command_can_be_bound() {
        for c in command_registry::COMMANDS {
            let resolved = command_for_name(c.name);
            assert_eq!(
                resolved.map(|r| r.id),
                Some(c.id),
                "'{}' が自分自身を引き当てない（キーを割り当てられない）",
                c.name
            );
        }
    }

    /// かつてカタログ非掲載だったコマンドが、実際に既定キー無しで割当対象になっている。
    ///
    /// `every_registry_command_can_be_bound` は全件を回すので、代表例が消えても
    /// 「レジストリごと消えた」のか「割当可能でなくなった」のか区別できない。#1530 の出典に
    /// 挙がった名前を名指しで固定しておく。
    ///
    /// `open-terminal` は #1494 で `Shift+F4` を得たのでここから外した（既定キーを持つ側は
    /// `shift_f4_opens_the_terminal_and_leaves_plain_f4_free` が見る）。
    #[test]
    fn commands_without_a_default_key_are_bindable() {
        for name in [
            "batch-rename",
            "toggle-hidden",
            "go-up",
            "copy-parent-path",
            "about",
        ] {
            let command = command_for_name(name).unwrap_or_else(|| panic!("'{name}' が引けない"));
            assert!(
                !BINDINGS.iter().any(|b| b.command == command.id),
                "'{name}' に既定キーが増えている（このテストの前提が変わった）"
            );
        }
    }

    /// レジストリの全コマンドが実在する Command ID を指す。
    ///
    /// `menu::ALL_MENU_IDS` は `MENUBAR` 掲載 ∪ `COMMANDS` 登録 ∪ `BINDINGS` 束縛の上位集合
    /// なので、宙に浮いた id はここで落ちる。
    #[test]
    fn registry_entries_point_at_real_commands() {
        for c in command_registry::COMMANDS {
            assert!(
                menu::ALL_MENU_IDS.iter().any(|(_, id)| *id == c.id),
                "'{}' の Command ID {} が menu.rs に無い",
                c.name,
                c.id
            );
        }
    }

    /// `config.toml.example` の `[keybindings]` 例に書いたコマンド名が実際に解決できる（#1530）。
    ///
    /// 旧 `catalog_names_documented_in_example` は example が持っていた「使えるコマンド名の
    /// 一覧」（カタログの手書き複製）との突合だった。割当可能なコマンドがレジストリ全件に
    /// なり一覧は `docs/dev/specs/operations/commands.md` へ一本化したので、見る向きを逆にして
    /// **example の設定例が古びていないこと**を検証する（コマンドをリネームすると落ちる）。
    /// 全コマンド名が commands.md に載っていることは `command_names_are_documented` が見る。
    #[test]
    fn example_keybindings_resolve_to_real_commands() {
        let example = include_str!("../../../config.toml.example");
        let mut checked = 0;
        for line in example.lines() {
            // `# "Shift+P"     = "split"` の形の行だけを拾う。
            let Some((_, value)) = line.trim_start_matches(['#', ' ']).split_once('=') else {
                continue;
            };
            if !line.contains('"') || !line.trim_start().starts_with("# \"") {
                continue;
            }
            // キー側も読めること（#1351。二段ストローク `"J I"` の例を足したので、書式を
            // 間違えた例が値の照合だけで通らないようにする）。同じ書式の行は
            // `[mouse_gestures]`（`"LR"`）と `[navigation.double_click]`（`"Ctrl"`）にもある。
            let key = line
                .trim_start_matches(['#', ' '])
                .split_once('=')
                .map(|(k, _)| k.trim().trim_matches('"'))
                .unwrap_or_default();
            assert!(
                parse::parse_key_sequence(key).is_ok()
                    || crate::domain::mouse_gesture::Gesture::parse(key).is_ok()
                    || parse::parse_modifiers(key).is_ok(),
                "config.toml.example の例のキー '{key}' をパースできない"
            );
            // 値は `"名前"` の形。`""`（無効化の例）を空名として正しく取り出すため、
            // 開き引用符の**次**から閉じ引用符までを切る（`trim_matches` だと `""` が
            // 空にならず行末のコメントごと残る）。
            let Some(rest) = value.trim().strip_prefix('"') else {
                continue;
            };
            let Some((name, _)) = rest.split_once('"') else {
                continue;
            };
            if name.is_empty() || name == "win-merge" {
                continue; // 無効化の例（""）とユーザー定義コマンドの例は内蔵名を指さない。
            }
            assert!(
                command_for_name(name).is_some(),
                "config.toml.example の例が指す '{name}' を解決できない（リネーム時は example も更新）"
            );
            checked += 1;
        }
        assert!(
            checked >= 8,
            "example から拾えた設定例が {checked} 件しかない（行の書式が変わった？）"
        );
    }

    // ===== 旧コマンド名の互換（#1355）=====

    /// #1355 以前の設定ファイルがそのまま動く。区切りを打ち直した綴りも同じく引ける。
    #[test]
    fn deprecated_names_still_resolve() {
        for &(old, id) in DEPRECATED_COMMAND_NAMES {
            assert_eq!(
                command_for_name(old).map(|c| c.id),
                Some(id),
                "旧コマンド名 '{old}' が引けない"
            );
            let hyphenated = old.replace('_', "-");
            assert_eq!(
                command_for_name(&hyphenated).map(|c| c.id),
                Some(id),
                "旧コマンド名 '{hyphenated}' が引けない"
            );
        }
    }

    /// 旧名が現行のコマンド名 / エイリアスを覆い隠さないこと。
    ///
    /// 旧名は現行名で引けなかったときだけ見るので優先順では負けるが、綴りが現行の語空間と
    /// 衝突していると「設定ファイルとパレットで同じ語が別コマンドを指す」ことになる。
    /// **コマンド名だけでなくエイリアスまで見る**——旧名がそのまま現行のエイリアスになる
    /// ことがあるため（同じコマンドを指すぶんには問題ないが、#1528 以降その組み合わせは
    /// `separator_only_renames_need_no_compatibility_entry` が「表から外せる」として弾く）。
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

    /// #1528 で改名したコマンドは、旧名をエイリアスとして残したので設定がそのまま動く。
    ///
    /// ただし `properties` だけは**指す先が変わる**——綴りの意味を実際の動作へ合わせるのが
    /// #1528 の主旨で、`A` の属性変更ダイアログではなく `I` のシェルのプロパティを指す。
    #[test]
    fn names_renamed_in_1528_stay_bindable() {
        for (old, id) in [
            ("shell-properties", menu::IDM_FILE_INFO),
            ("folder-info", menu::IDM_TREE_INFO),
            // 旧綴りの `tree_info` も引き続き効く（互換表に残っている）。
            ("tree_info", menu::IDM_TREE_INFO),
            ("properties", menu::IDM_FILE_INFO),
            ("attributes", menu::IDM_FILE_PROPERTIES),
        ] {
            assert_eq!(
                command_for_name(old).map(|c| c.id),
                Some(id),
                "'{old}' が引けない"
            );
        }
    }

    /// 並べ替えのコマンド（#1480）は既定キーを持たず、`[keybindings]` から名前で割り当てる。
    /// 利用者向け文書（keyboard.md）の例 `"Ctrl+Shift+Down" = "sort-next-role"` が、完全一致
    /// レーンで横取りされてそのコマンドへ解決され、既定の `Ctrl+↓`（タブ一覧）を巻き込まない
    /// ことまで固定する。
    #[test]
    fn sort_commands_are_bindable_by_name() {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN;

        for (name, id) in [
            ("sort-by-name", menu::IDM_VIEW_SORT_NAME),
            ("sort-by-size", menu::IDM_VIEW_SORT_SIZE),
            ("sort-by-modified", menu::IDM_VIEW_SORT_MODIFIED),
            ("sort-by-created", menu::IDM_VIEW_SORT_CREATED),
            ("sort-by-type", menu::IDM_VIEW_SORT_TYPE),
            ("sort-by-date-taken", menu::IDM_VIEW_SORT_DATE_TAKEN),
            ("sort-by-dimensions", menu::IDM_VIEW_SORT_DIMENSIONS),
            ("sort-by-title", menu::IDM_VIEW_SORT_TITLE),
            ("sort-by-artist", menu::IDM_VIEW_SORT_ARTIST),
            ("sort-by-album", menu::IDM_VIEW_SORT_ALBUM),
            ("sort-by-pages", menu::IDM_VIEW_SORT_PAGES),
            ("sort-ascending", menu::IDM_VIEW_SORT_ASCENDING),
            ("sort-descending", menu::IDM_VIEW_SORT_DESCENDING),
            ("sort-next-role", menu::IDM_VIEW_SORT_NEXT_ROLE),
            ("sort-prev-role", menu::IDM_VIEW_SORT_PREV_ROLE),
            ("sort-menu", menu::IDM_VIEW_SORT_MENU),
            ("sort-then-by-name", menu::IDM_VIEW_SORT_THEN_NAME),
            ("sort-then-by-size", menu::IDM_VIEW_SORT_THEN_SIZE),
            ("sort-then-by-modified", menu::IDM_VIEW_SORT_THEN_MODIFIED),
            ("sort-then-by-created", menu::IDM_VIEW_SORT_THEN_CREATED),
            ("sort-then-by-type", menu::IDM_VIEW_SORT_THEN_TYPE),
            (
                "sort-then-by-date-taken",
                menu::IDM_VIEW_SORT_THEN_DATE_TAKEN,
            ),
            (
                "sort-then-by-dimensions",
                menu::IDM_VIEW_SORT_THEN_DIMENSIONS,
            ),
            ("sort-then-by-title", menu::IDM_VIEW_SORT_THEN_TITLE),
            ("sort-then-by-artist", menu::IDM_VIEW_SORT_THEN_ARTIST),
            ("sort-then-by-album", menu::IDM_VIEW_SORT_THEN_ALBUM),
            ("sort-then-by-pages", menu::IDM_VIEW_SORT_THEN_PAGES),
            ("sort-clear-secondary", menu::IDM_VIEW_SORT_CLEAR_SECONDARY),
        ] {
            assert_eq!(
                command_for_name(name).map(|c| c.id),
                Some(id),
                "'{name}' が引けない"
            );
            assert!(
                BINDINGS.iter().all(|b| b.command != id),
                "'{name}' に既定キーを配らない（#1379 原則 1）"
            );
        }

        let config = AppConfig {
            keybindings: Some(
                [(
                    "Ctrl+Shift+Down".to_string(),
                    KeybindingEntry::Command("sort-next-role".to_string()),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        };
        let table = merge::build_effective(&config).table;
        for scope in [Scope::List, Scope::Tree] {
            let chord = Chord::ctrl_shift(VK_DOWN.0);
            assert!(intercept_exact_in_view_of(&table, chord, scope));
            assert_eq!(
                command_for_in(&table, chord, scope),
                Some(menu::IDM_VIEW_SORT_NEXT_ROLE)
            );
            assert_eq!(
                command_for_in(&table, Chord::ctrl(VK_DOWN.0), scope),
                Some(menu::IDM_TAB_LIST),
                "既定の Ctrl+↓ は残る"
            );
        }
    }

    /// 区切り文字だけの違いは互換表に載せない（[`command_registry::by_name`] が吸収する）。
    ///
    /// 現行のエイリアスと同じ綴りの旧名も同じく要らない（#1528 で `by_name` がエイリアスも
    /// 見るようになり、`info` / `quick_look` の 2 件が表から外れた）。
    #[test]
    fn separator_only_renames_need_no_compatibility_entry() {
        assert_eq!(
            command_for_name("delete_permanent").map(|c| c.id),
            Some(menu::IDM_EDIT_DELETE_PERMANENT)
        );
        assert_eq!(
            command_for_name("delete-permanent").map(|c| c.id),
            Some(menu::IDM_EDIT_DELETE_PERMANENT)
        );
        for &(old, _) in DEPRECATED_COMMAND_NAMES {
            assert!(
                command_registry::by_name(old).is_none(),
                "'{old}' は区切り違いで引けるので互換表から外せる"
            );
        }
    }

    /// パレット非掲載（メニュー専用）のコマンドもキーを割り当てられる（#1530）。
    ///
    /// `in_palette` は「コマンドパレットの候補に出すか」であって割当可否ではない。ここを
    /// 割当の門番に流用すると、`apply-view-props` のようにメニューからしか呼べないコマンドが
    /// 二度と割り当てられなくなる（旧 `registry_only_commands_are_not_bindable` は
    /// カタログ非掲載を理由に `about` を弾いていた）。
    #[test]
    fn palette_hidden_commands_are_bindable() {
        for name in ["apply-view-props", "about"] {
            let c = command_for_name(name).unwrap_or_else(|| panic!("'{name}' が引けない"));
            assert!(
                !c.in_palette,
                "'{name}' はパレット掲載になった（前提が変わった）"
            );
            assert_eq!(c.scope, Scope::Any);
        }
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

    /// 節（`[keybindings.list]` / `[keybindings.tree]`）を当てた実効表（#1351）。
    fn table_with_sections(list: &[(&str, &str)], tree: &[(&str, &str)]) -> Vec<Binding> {
        use crate::domain::config::KeybindingEntry;
        let section = |pairs: &[(&str, &str)]| {
            KeybindingEntry::Section(
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            )
        };
        let mut map = std::collections::BTreeMap::new();
        if !list.is_empty() {
            map.insert("list".to_string(), section(list));
        }
        if !tree.is_empty() {
            map.insert("tree".to_string(), section(tree));
        }
        merge::build_effective(&AppConfig {
            keybindings: Some(map),
            ..Default::default()
        })
        .table
    }

    /// `strict_scope` の束縛（`[keybindings.list]`）は反対側（ツリー）では横取りされない。
    /// レーンが scope を見なくなると、ツリーでは束縛の無い chord が横取りされて落ちる（転送先の
    /// dispatch は scope を見て何も引かない。英字は元々何も起きないので画面に差は出ないが、非英字の
    /// 割当ではツリー側のコントロール既定を奪う）。
    #[test]
    fn strict_list_binding_is_not_intercepted_in_tree() {
        let t = table_with_sections(&[("F", "toggle-hidden")], &[]);
        assert!(intercept_in_view_of(&t, KEY_F, Scope::List));
        assert!(!intercept_in_view_of(&t, KEY_F, Scope::Tree));
        // 対照: 既定表では F は未束縛。
        assert!(!intercept_in_view_of(BINDINGS, KEY_F, Scope::List));
    }

    /// strict でない List 束縛（既定表の `Space`）は従来どおりツリーでも横取りされる
    /// （ツリーで `Space` / `Home` を握り潰す現行挙動の固定）。
    #[test]
    fn non_strict_list_binding_still_swallowed_in_tree() {
        assert!(
            BINDINGS
                .iter()
                .any(|b| b.chord == Chord::plain(VK_SPACE.0) && b.scope == Scope::List)
        );
        assert!(intercept_in_view_of(BINDINGS, VK_SPACE.0, Scope::Tree));
        assert!(intercept_in_view_of(BINDINGS, VK_SPACE.0, Scope::List));
    }

    /// Shift / Ctrl / Alt の各レーンでも strict は scope を見て、strict でなければ見ない。
    #[test]
    fn strict_scope_applies_to_every_intercept_lane() {
        let one = |chord: Chord, scope: Scope, strict_scope: bool| {
            vec![Binding {
                chord,
                scope,
                command: menu::IDM_DIR_NEW,
                strict_scope,
                then: None,
            }]
        };
        type Lane = fn(&[Binding], u16, Scope) -> bool;
        type MakeChord = fn(u16) -> Chord;
        let lanes: [(Lane, MakeChord); 3] = [
            (intercept_shift_in_view_of, Chord::shift),
            (intercept_ctrl_in_view_of, Chord::ctrl),
            (intercept_alt_in_view_of, Chord::alt),
        ];
        for (lane, chord) in lanes {
            let c = chord(KEY_F);
            let t = one(c, Scope::List, true);
            assert!(lane(&t, KEY_F, Scope::List));
            assert!(!lane(&t, KEY_F, Scope::Tree));
            let t = one(c, Scope::Tree, true);
            assert!(lane(&t, KEY_F, Scope::Tree));
            assert!(!lane(&t, KEY_F, Scope::List));
            // strict でなければ従来どおり scope を見ない。
            let t = one(c, Scope::List, false);
            assert!(lane(&t, KEY_F, Scope::Tree));
        }
    }

    /// 平らな `[keybindings]` だけを重ねた実効表（二段ストロークのテスト用）。
    fn table_with_flat(entries: &[(&str, &str)]) -> Vec<Binding> {
        use crate::domain::config::KeybindingEntry;
        let map = entries
            .iter()
            .map(|(k, v)| (k.to_string(), KeybindingEntry::Command(v.to_string())))
            .collect();
        merge::build_effective(&AppConfig {
            keybindings: Some(map),
            ..Default::default()
        })
        .table
    }

    /// 単打の引き当て（`command_for` / `lookup_exact`）は二段束縛を見ない。見ると、`X K` を
    /// 割り当てただけで単打 `X` が `K` のコマンドを実行してしまう。
    #[test]
    fn command_for_ignores_sequences() {
        let t = vec![Binding {
            chord: Chord::plain(KEY_X),
            scope: Scope::Any,
            command: menu::IDM_DIR_NEW,
            strict_scope: false,
            then: Some(Chord::plain(KEY_K)),
        }];
        assert_eq!(command_for_in(&t, Chord::plain(KEY_X), Scope::List), None);
        assert_eq!(lookup_exact(&t, Chord::plain(KEY_X), Scope::List), None);
        assert!(is_prefix_in(&t, Chord::plain(KEY_X), Scope::List));
        assert!(is_prefix_in(&t, Chord::plain(KEY_X), Scope::Tree));
        assert!(!is_prefix_in(&t, Chord::shift(KEY_X), Scope::List));
        assert_eq!(
            sequence_command_in(&t, Chord::plain(KEY_X), Chord::plain(KEY_K), Scope::Tree),
            Some(menu::IDM_DIR_NEW)
        );
    }

    /// 二段束縛は focus_independent（入力欄でも効く経路）にも出ない。
    #[test]
    fn focus_independent_ignores_sequences() {
        let t = vec![Binding {
            chord: Chord::plain(VK_F1.0),
            scope: Scope::Any,
            command: menu::IDM_HELP_SHORTCUTS,
            strict_scope: false,
            then: Some(Chord::plain(KEY_K)),
        }];
        assert_eq!(
            focus_independent_command_for_in(&t, Chord::plain(VK_F1.0), Scope::List),
            None
        );
    }

    /// プレフィックスは 1 打目の chord の修飾レーンで横取りされる（単押しのレーンは奪わない）。
    #[test]
    fn prefix_is_intercepted_on_its_modifier_lane() {
        // `Shift`+英字はインクリメンタルサーチの予約なので、`Shift` レーンのプレフィックスは
        // 英字でない `F8` で見る。
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F8;
        let t = table_with_flat(&[("Shift+F8 D", "delete")]);
        assert!(intercept_shift_in_view_of(&t, VK_F8.0, Scope::List));
        assert!(!intercept_in_view_of(&t, VK_F8.0, Scope::List));
    }

    /// 素通し集合のキーがプレフィックスでも完全一致で横取りされ、`Shift+↑` などは巻き込まない。
    #[test]
    fn pass_through_prefix_is_intercepted_exactly() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_UP;
        let t = table_with_flat(&[("Up K", "new-folder")]);
        assert!(intercept_exact_in_view_of(
            &t,
            Chord::plain(VK_UP.0),
            Scope::List
        ));
        assert!(!intercept_exact_in_view_of(
            &t,
            Chord::shift(VK_UP.0),
            Scope::List
        ));
    }

    /// 2 打目は単打と同じ修飾フォールバック（Shift 除去など）で解決し、`Alt` だけは外さない。
    #[test]
    fn sequence_command_resolves_with_modifier_fallback_but_keeps_alt() {
        let t = table_with_flat(&[("X K", "new-folder")]);
        let x = Chord::plain(KEY_X);
        assert_eq!(
            sequence_command_in(&t, x, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        assert_eq!(
            sequence_command_in(&t, x, Chord::shift(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        assert_eq!(
            sequence_command_in(&t, x, Chord::alt(KEY_K), Scope::List),
            None
        );
        // 別のプレフィックスでは引けない。
        assert_eq!(
            sequence_command_in(&t, Chord::plain(KEY_N), Chord::plain(KEY_K), Scope::List),
            None
        );
    }

    /// 空きキーの文書化（#1381）。
    ///
    /// `docs/dev/specs/operations/keyboard.md` の「既定で空いているキー」節は、既定表を変えるたびに
    /// 古びる種類の一覧なので、**表の中身を実装から導出した集合と突き合わせる**。手で書いた
    /// 一覧が実装から離れたら落ちる。
    mod free_keys {
        use super::*;
        use crate::presentation::keyboard::key_mapping;
        use std::collections::BTreeSet;
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_BACK, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB, VK_UP,
        };

        const DOC: &str = include_str!("../../../docs/dev/specs/operations/keyboard.md");

        /// 文書化の対象にする chord の帯（**修飾なし**・**`Shift` 併用**・**`Ctrl`+英字**）。
        ///
        /// `Ctrl`+英字（#2585）は、既定ではインクリメンタルサーチの予約から外れ（`Shift`+英字と
        /// `Ctrl+Shift`+英字が予約になった）、26 文字とも割り当てられる帯になったので定義域に
        /// 入れる。`Shift`+英字は全部 [`Class::Reserved`] に分類されるが、その事実を表で保つため
        /// 定義域に残す。
        ///
        /// それ以外の `Ctrl` 段・`Alt` 段は帯ごと事情が違い、chord 単位で「空き」を列挙しても
        /// 読者の役に立たないため定義域から外して散文で説明する（keyboard.md の
        /// 「`Ctrl` 段・`Alt` 段」）——`Ctrl` 専用の割当は [`intercept_ctrl_in_view`] のレーンで
        /// 効き、`Ctrl`+矢印は完全一致レーン（[`intercept_exact_in_view`]、#1575）で効く、
        /// `Alt`+英字はメニューバーのニーモニックを奪う、といった具合。
        fn domain() -> Vec<Chord> {
            let keys = (0x41..=0x5Au16) // A-Z
                .chain(0x30..=0x39u16) // 0-9
                .chain(VK_F1.0..=VK_F1.0 + 11) // F1-F12（parse は F24 まで受けるが実キーの範囲で）
                .chain([
                    VK_SPACE.0,
                    VK_DELETE.0,
                    VK_INSERT.0,
                    VK_HOME.0,
                    VK_END.0,
                    VK_PRIOR.0,
                    VK_NEXT.0,
                    VK_LEFT.0,
                    VK_RIGHT.0,
                    VK_UP.0,
                    VK_DOWN.0,
                    VK_TAB.0,
                    VK_RETURN.0,
                    VK_ESCAPE.0,
                    VK_BACK.0,
                ])
                // chord に書ける記号はこの 5 種だけ（`parse::key_to_vk`）。`=` は US 配列の
                // ピン留めの既定を書き表すために #1529 で加えた。
                .chain([KEY_BACKSLASH, KEY_COLON, KEY_CARET, KEY_SLASH, KEY_EQUAL]);
            keys.flat_map(|k| [Chord::plain(k), Chord::shift(k)])
                .chain((0x41..=0x5Au16).map(Chord::ctrl))
                .collect()
        }

        /// 定義域の chord は必ずこの 4 つのどれか 1 つに入る（[`classify`] が全射）。
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum Class {
            /// 既定表が使っている。
            Bound,
            /// [`parse::is_reserved`] が弾く（設定に書くと起動時に警告が出る）。
            Reserved,
            /// 完全一致の束縛は無いが、修飾フォールバックで別のコマンドへ落ちる。
            Fallback,
            /// 完全に空き。
            Free,
        }

        /// 素通し集合の判定は本体（[`key_mapping::is_pass_through_key`]）が単一ソース。
        ///
        /// `F10` は Windows がメニューバー起動キーとして `WM_SYSKEYDOWN` で配送するため経路が
        /// 別で、**`Shift+F10` も同じく `WM_SYSKEYDOWN`**（`KF_ALTDOWN` は立たない）で届く。
        /// `F9` / `Shift+F9` が `WM_KEYDOWN` なのと対照的——実測で確かめた。
        ///
        /// #1575 以前、これらは「予約表に載らないのに割り当てても効かない」帯だった（`PageUp` /
        /// `PageDown` だけは予約されていた）。いまは完全一致レーン
        /// （[`intercept_exact_in_view`]）が通っているので、**空きキーとして普通に割り当てられる**
        /// ＝ [`Class::Free`] に入る。
        use key_mapping::is_pass_through_key;

        fn classify(chord: Chord) -> Class {
            if BINDINGS.iter().any(|b| b.chord == chord) {
                Class::Bound
            } else if parse::is_reserved(chord) {
                Class::Reserved
            } else if command_for(chord, Scope::List).is_some()
                || command_for(chord, Scope::Tree).is_some()
            {
                Class::Fallback
            } else {
                Class::Free
            }
        }

        fn classified(class: Class) -> BTreeSet<String> {
            domain()
                .into_iter()
                .filter(|&c| classify(c) == class)
                .map(parse::format_chord)
                .collect()
        }

        /// keyboard.md のマーカー区間から、表の **2 列目**に並ぶ chord を拾う。
        ///
        /// 列を絞るのは、1 列目の帯名と 3 列目の説明にもバッククォート付きの chord
        /// （`Alt+←` 等）が現れるため。拾った件数と集合の要素数が一致することも見る——
        /// 同じ chord を 2 行に書くと集合側では消えてしまい、突合が緩む。
        fn documented(section: &str) -> BTreeSet<String> {
            let begin = format!("<!-- free-keys:{section} -->");
            let end = format!("<!-- /free-keys:{section} -->");
            let body = DOC
                .split_once(&begin)
                .unwrap_or_else(|| panic!("keyboard.md に {begin} が無い"))
                .1
                .split_once(&end)
                .unwrap_or_else(|| panic!("keyboard.md に {end} が無い"))
                .0;
            let mut set = BTreeSet::new();
            let mut listed = 0;
            for line in body.lines().filter(|l| l.trim_start().starts_with('|')) {
                let Some(cell) = line.split('|').nth(2) else {
                    continue;
                };
                // "`F` / `H`" → ["F", "H"]（奇数番目のセグメントがバッククォートの中身）。
                for token in cell.split('`').skip(1).step_by(2) {
                    let chord = parse::parse_chord(token).unwrap_or_else(|e| {
                        panic!("keyboard.md({section}) の '{token}' をパースできない: {e}")
                    });
                    set.insert(parse::format_chord(chord));
                    listed += 1;
                }
            }
            assert!(
                !set.is_empty(),
                "keyboard.md({section}) の表から chord を 1 つも拾えなかった（表の書式が変わった？）"
            );
            assert_eq!(
                set.len(),
                listed,
                "keyboard.md({section}) の表に同じ chord が 2 度書かれている"
            );
            set
        }

        fn assert_documented(section: &str, class: Class) {
            let documented = documented(section);
            let derived = classified(class);
            let missing: Vec<_> = derived.difference(&documented).collect();
            let extra: Vec<_> = documented.difference(&derived).collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "keyboard.md の「{section}」表が {class:?} の実態と食い違う\n\
                 表に無い: {missing:?}\n表にだけ有る: {extra:?}"
            );
        }

        /// 定義域の全 chord がちょうど 1 つの分類に入る（#1544 の教訓: 除外ルールを持つ突合は
        /// 「捨てた行が黙って消える」形で破れるので、全件が分類に入る等式でガードする）。
        ///
        /// [`classify`] は `else if` の連鎖なので分類自体は一意になる。ここで見るのは
        /// **分類の総数が定義域と一致すること**——`domain` に重複を書き込んだり、分類を
        /// 増やして [`assert_documented`] の呼び出しを足し忘れたりするとここで落ちる。
        #[test]
        fn every_chord_in_the_domain_is_classified() {
            let domain = domain();
            let total: usize = [Class::Bound, Class::Reserved, Class::Fallback, Class::Free]
                .into_iter()
                .map(|c| classified(c).len())
                .sum();
            let unique: BTreeSet<String> =
                domain.iter().copied().map(parse::format_chord).collect();
            assert_eq!(
                domain.len(),
                unique.len(),
                "domain() に重複した chord がある"
            );
            assert_eq!(
                total,
                domain.len(),
                "分類の合計が定義域と一致しない（分類から漏れた chord がある）"
            );
        }

        /// 表 1「完全に空いているキー」。
        #[test]
        fn free_keys_are_documented() {
            assert_documented("free", Class::Free);
        }

        /// 表 2「割り当てられるが、いまは別のコマンドが動くキー」。
        #[test]
        fn fallback_keys_are_documented() {
            assert_documented("fallback", Class::Fallback);
        }

        /// 素通し集合のキーは**すべて空きキーとして文書に出る**（#1575）。
        ///
        /// 「予約表に載らないのに効かない」帯（旧・表 3）が消えたことの等式版。1 つでも
        /// [`Class::Reserved`] へ戻ると——あるいは既定束縛を足すと——ここが落ちて、
        /// keyboard.md の表 1 から黙って消えるのを防ぐ。`Ctrl` 併用は定義域外なので
        /// 修飾なしと `Shift` の 2 段だけを見る。
        #[test]
        fn pass_through_keys_are_all_free() {
            let free = classified(Class::Free);
            for chord in domain().into_iter().filter(|c| is_pass_through_key(c.key)) {
                // `Tab` / `Enter` / `Backspace` は `is_navigation_key` に載るが特殊段の予約。
                if parse::is_reserved(chord) {
                    continue;
                }
                assert!(
                    free.contains(&parse::format_chord(chord)),
                    "{chord:?} が空きキーとして分類されていない"
                );
            }
        }

        /// 既定表が素通し集合のキーを掴んでいない。
        ///
        /// 掴むと、そのキーは完全一致レーンでしか横取りされない（#1575）ため
        /// **`Shift` 併用など他の修飾段だけコントロール既定が残る**という非対称が既定で生まれる。
        /// #1379 の「空いているからといって配らない」もあり、既定はどれも未束縛のままにしてある。
        /// `Ctrl` / `Alt` 併用の束縛（タブ操作・履歴移動）は別レーンなので対象外。
        #[test]
        fn no_default_binding_lands_on_a_pass_through_key() {
            for bnd in BINDINGS {
                if bnd.chord.ctrl || bnd.chord.alt {
                    continue;
                }
                assert!(
                    !is_pass_through_key(bnd.chord.key),
                    "既定束縛 {:?} は素通し集合のキーに載っている",
                    bnd.chord
                );
            }
        }

        /// 表 1 に載る（＝完全に空いている）chord は、per-control の横取り判定にも掛からない
        /// （#1576）。
        ///
        /// 「空きキー」と文書に書きながら実際は飲み込まれる、という食い違いを構造で禁じる等式。
        /// [`classify`] は `BINDINGS` / [`parse::is_reserved`] / 修飾フォールバックしか見ないため、
        /// [`should_handle_in_list_view`] 側にテーブル非導出の併記を足すと**分類は
        /// [`Class::Free`] のまま実挙動だけが「無反応」へ変わる**——#878 から #1576 まで
        /// `Insert` / `F4` がその状態で、keyboard.md の注記で補っていた。
        ///
        /// 押す条件は「空きキーを普通に押したとき」に揃える（検索中でない。`Shift` / `Ctrl` は
        /// その chord のとおりに押す）。検索中の英字はインクリメンタルサーチが空き / 束縛に
        /// 関わらず横取りするため、ここで見ても意味がない。未割当の `Ctrl`+英字は横取りされない
        /// （修飾なしレーンを `Ctrl` 押下中は引かない、#2585）ので、表 1 の `Ctrl`+英字の行を支える。
        /// 素通し集合のキーは per-control ハンドラーが
        /// 本判定の手前で完全一致レーンへ分岐する（#1575）ので実際にはここへ来ないが、
        /// 除外せずに含めておくと将来そちらへ併記を足したときも捕まえられる。
        ///
        /// **`Shift` 段の割当が単押しを巻き添えにする形（#1494 以前）もここで落ちる。** 既定表に
        /// `Shift+F4` が入った状態で `Shift` レーンを [`intercept_in_view`] へ混ぜ戻すと、単押しの
        /// `F4` は表 1 に載ったまま横取りされる。
        ///
        /// [`should_handle_in_list_view`]: key_mapping::should_handle_in_list_view
        #[test]
        fn free_keys_are_not_intercepted_in_views() {
            for chord in domain().into_iter().filter(|&c| classify(c) == Class::Free) {
                let is_alpha = (0x41..=0x5A).contains(&chord.key);
                for (view, intercepted) in [
                    (
                        "リスト",
                        key_mapping::should_handle_in_list_view(
                            chord.key,
                            chord.ctrl,
                            chord.shift,
                            false,
                            is_alpha,
                            false,
                            Scope::List,
                        ),
                    ),
                    (
                        "ツリー",
                        key_mapping::should_handle_in_tree_view(
                            chord.key,
                            chord.ctrl,
                            chord.shift,
                            false,
                            is_alpha,
                            false,
                        ),
                    ),
                ] {
                    assert!(
                        !intercepted,
                        "{} は空きキーとして文書化されるのに{view}で横取りされる",
                        parse::format_chord(chord)
                    );
                }
            }
        }

        /// `Ctrl`+英字のうち割り当てられる（`Free` か `Fallback`）のは 10 個（26 − 既定束縛 16 個）で、
        /// その顔ぶれは #2584 の新割当表 §4 が「配らない」とした `E G H I J N P Q R S` と一致する。
        ///
        /// 既定束縛の 16 個は、退避した `Ctrl+K`/`M`/`D`/`B`/`O`/`U`（#2585）と、高頻度コマンドへ
        /// 配った `Ctrl+A`/`C`/`F`/`L`/`T`/`V`/`W`/`X`/`Y`/`Z`（#2587）。表 1 と表 2 に分かれて
        /// 載るので、どちらか片方だけを見ていると数が変わったことに気付けない。keyboard.md の
        /// 本文もこの数を書く。（かつての「`Shift`+英字は 18 個」は、`Shift`+英字が全部予約に
        /// なったので前提ごと消えた。）
        #[test]
        fn ten_ctrl_alpha_chords_remain_assignable() {
            let assignable: String = (0x41..=0x5Au16)
                .filter(|&k| matches!(classify(Chord::ctrl(k)), Class::Free | Class::Fallback))
                .map(|k| char::from(k as u8))
                .collect();
            assert_eq!(
                assignable, "EGHIJNPQRS",
                "Ctrl+英字の空きが #2584 の新割当表と違う"
            );
            // Shift+英字は 26 文字とも予約。
            assert!(
                (0x41..=0x5Au16)
                    .map(Chord::shift)
                    .all(|c| classify(c) == Class::Reserved),
                "Shift+英字はすべて予約のはず"
            );
        }
    }
}
