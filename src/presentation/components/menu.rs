//! メニューバーのレイアウトと、コマンド id（`IDM_*`）の正典。
//!
//! # コマンド id の採番規約（#1015）
//!
//! - `IDM_*` は必ず `define_menu_ids!` の中で定義する。マクロが定数と全 id 一覧
//!   [`ALL_MENU_IDS`] を同じ入力から生成するため、一覧への載せ忘れが起きない。
//! - **新しい id は `ALL_MENU_IDS` の最大値 + 1**。欠番は過去の削除跡で、意味の近い並びに
//!   寄せたいときは埋めても構わない。使用済みの最大値も欠番の位置も採番のたびに変わるので、
//!   ここには書き写さず [`ALL_MENU_IDS`] を見ること。どちらにせよ重複は
//!   `menu_ids_are_unique` テストが落とす。
//! - `0x8000` 以降はシェルコンテキストメニュー（#797）に貸し出している帯
//!   （[`SHELL_CMD_FIRST`](crate::presentation::itemviews::shell_context_menu::SHELL_CMD_FIRST)
//!   ..=`SHELL_CMD_LAST`）。`IDM_*` はこの帯へ踏み込まない（`menu_ids_stay_below_shell_band`）。
//!
//! id の重複は**コンパイルもテストも通り、実機で初めて誤動作として現れる**。#862 では
//! 新設の完全削除 id が離れた場所の [`IDM_EDIT_CUT`]（126）と衝突し、Shift+Delete が
//! 「切り取り」を実行して移動先ダイアログが開いた。この再発を防ぐのが上記のテスト。

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::SetMenu;

/// コマンド id（`IDM_*`）を定義し、同時に全 id 一覧 [`ALL_MENU_IDS`] を生成する（#1015）。
///
/// 定義と一覧が同じ入力から導出されるので、「定数は足したが一覧に載せ忘れて検査をすり抜ける」が
/// 構造的に起きない。各定数のドキュメントコメントはそのまま書ける。
///
/// ```ignore
/// define_menu_ids! {
///     /// 説明。
///     IDM_FILE_OPEN = 100;
/// }
/// ```
macro_rules! define_menu_ids {
    ($(
        $(#[$attr:meta])*
        $name:ident = $value:expr;
    )*) => {
        $(
            $(#[$attr])*
            pub const $name: usize = $value;
        )*

        /// 定義済みコマンド id の全一覧（定数名, 値）。`define_menu_ids!` が定数定義と同時に
        /// 生成するため、手で保守する必要はない。重複検査と採番（最大値 + 1）の基準になる。
        pub const ALL_MENU_IDS: &[(&str, usize)] = &[$((stringify!($name), $name)),*];
    };
}

define_menu_ids! {

    // Menu Command IDs
    IDM_FILE_OPEN = 100;
    IDM_FILE_EXIT = 101;
    IDM_DIR_NEW = 111;
    IDM_TOGGLE_REGISTERED_FOLDER = 112;
    IDM_SHOW_REGISTERED_FOLDER_DIALOG = 113;
    IDM_TOGGLE_REGISTERED_FOLDER_ITEM = 114;
    /// リスト選択フォルダーをピン留めにトグル追加/解除（#657）。
    IDM_TOGGLE_PINNED_ITEM = 115;
    /// ツリーのピンノードをピン留め解除（#657）。
    IDM_UNPIN = 116;
    IDM_EDIT_COPY = 121;
    IDM_EDIT_MOVE = 122;
    IDM_EDIT_DELETE = 123;
    /// ごみ箱を経由しない恒久削除（#862、`Shift+Delete` / `Shift+D`）。Undo 対象外。
    IDM_EDIT_DELETE_PERMANENT = 198;
    IDM_EDIT_RENAME = 124;
    IDM_EDIT_SELECT_ALL = 125;
    IDM_EDIT_UNDO = 129;
    IDM_EDIT_REDO = 130;
    IDM_VIEW_REFRESH = 131;
    IDM_VIEW_TREE = 132;
    /// コンテンツペインを詳細/グリッド（大アイコン）表示でトグルする（#535）。
    IDM_VIEW_GRID = 135;
    /// 隠しファイル（`FILE_ATTRIBUTE_HIDDEN`）の表示/非表示をトグルする（#835）。フォルダー単位で
    /// `ViewProperties.show_hidden`（#478 経路）へ永続化する。
    IDM_VIEW_SHOW_HIDDEN = 136;
    /// 列ヘッダー右クリックの「表示する列」メニュー項目（#836）。詳細表示の各列の表示/非表示を
    /// トグルし、フォルダー単位で `ViewProperties.visible_columns`（#478 経路）へ永続化する。
    /// Name 列は必須のため無効項目（チェック済・トグル不可）として表示する。
    IDM_VIEW_COL_NAME = 137;
    IDM_VIEW_COL_SIZE = 138;
    IDM_VIEW_COL_TYPE = 139;
    IDM_VIEW_COL_MODIFIED = 140;
    /// クラウド同期状態の「状態」列（#1105）。既定非表示で、ここから出し入れする。
    ///
    /// 当初は分岐時点の最大値 + 1 として 208 を採ったが、同時期の [`IDM_VIEW_QUICK_LOOK`]（#40）・
    /// [`IDM_TOOLS_OPEN_TERMINAL`]（#877）も同じ 208 を採っており三重衝突していた。#1156 が
    /// 209 を本コマンド用に空けたうえで OPEN_TERMINAL を 210 へ移したので、ここは 209 のまま
    /// （＝現在の最大値 + 1 ではない）。**採番は最大値だけでなく未マージ PR が採った番号まで
    /// 見て決める**（規約の限界は #1158）。
    IDM_VIEW_COL_STATUS = 209;
    /// 現在フォルダーの表示設定を、その配下すべてのサブフォルダーへ再帰適用する（#485・
    /// Dolphin ApplyViewPropsJob 相当）。「表示」メニューとファイル一覧の右クリックから呼ぶ。
    IDM_VIEW_APPLY_VIEWPROPS = 141;
    /// プレビューペインの表示切替（#795）。右ドッキングのプレビュー領域を ON/OFF する。
    IDM_VIEW_PREVIEW = 142;
    /// Quick Look ポップアップの表示切替（#40、`F3`）。プレビュー内容を独立したポップアップ
    /// ウィンドウで大きく表示する。`IDM_VIEW_PREVIEW`（右ペイン）とは表示先が違うだけで
    /// 生成経路は共通。
    IDM_VIEW_QUICK_LOOK = 208;
    /// 親フォルダーへ移動（#677）。コマンドバーの「上へ」とコマンドパレットから呼ぶ。
    /// メニューバーには載せない（Backspace と重複するため）。
    IDM_NAV_UP = 134;
    /// Omnibar 検索モード起動（#649）。メニューバーには載せず、コマンドパレット（#42）から呼ぶ。
    IDM_OMNIBAR_SEARCH = 133;
    IDM_SETTINGS_OPEN = 161;
    IDM_NET_M365_LOGIN = 151;
    IDM_NET_M365_LOGOUT = 152;
    IDM_NET_ODP_LOGIN = 155;
    IDM_NET_ODP_LOGOUT = 156;
    IDM_NET_SMB_CONNECT = 157;
    IDM_NET_SMB_CONNECTIONS = 158;
    IDM_NET_SFTP_CONNECT = 159;
    IDM_NET_FTP_CONNECT = 160;
    /// WebDAV 接続（#870）。ネットワーク系（157-160）の直後は既に別用途で埋まっているため、
    /// 末尾の空き番 192 を割り当てる。
    IDM_NET_WEBDAV_CONNECT = 192;
    IDM_NET_GD_LOGIN = 162;
    IDM_NET_GD_LOGOUT = 163;
    IDM_CLOUD_MANAGE = 164;
    IDM_NET_DROPBOX_LOGIN = 165;
    IDM_NET_DROPBOX_LOGOUT = 166;
    IDM_NET_BOX_LOGIN = 167;
    IDM_NET_BOX_LOGOUT = 168;
    IDM_HELP_ABOUT = 191;

    // Context Menu Specific IDs
    IDM_FILE_PROPERTIES = 104;
    IDM_EDIT_CUT = 126;
    // IDM_EDIT_PASTE = 127;（未使用のまま欠番。再利用可）
    IDM_EDIT_RESTORE = 128;

    // ===== キーボードアクション用コマンド ID（#878）=====
    //
    // 従来キーボードの match で直接コントローラを呼んでいたアクションへ Command ID を付与し、
    // chord→Command ID 束縛テーブル（[`keyboard::binding`](crate::presentation::keyboard::binding)）
    // と `WM_COMMAND` ディスパッチへ合流させる。空き ID 帯（143-150 / 169-186）から採番する。

    // -- list ファイル操作 --
    /// `N`: 空ファイルを新規作成。
    IDM_FILE_NEW = 143;
    /// `E`: 選択ファイルをエディタで開く。
    IDM_FILE_EDIT = 144;
    /// `I`: リスト選択項目のファイル情報（プロパティ）。`A`=[`IDM_FILE_PROPERTIES`] とは別動作。
    IDM_FILE_INFO = 145;
    /// `B`: 選択ファイルを複製。
    IDM_FILE_DUPLICATE = 146;
    /// `X`: 選択ファイルを実行。
    IDM_FILE_EXECUTE = 147;
    /// `P`: 選択項目を圧縮（アーカイブ作成）。
    IDM_FILE_COMPRESS = 148;
    /// `U`: 選択アーカイブを展開。
    IDM_FILE_EXTRACT = 149;
    /// `T`: 選択項目のタイムスタンプを更新。
    IDM_FILE_TIMESTAMP = 150;
    /// `^`（CARET）: カレントフォルダーをピン留めにトグル（#657）。`Q`=登録フォルダーと対。
    /// リスト選択項目の [`IDM_TOGGLE_PINNED_ITEM`] とは別（カレント自身が対象）。
    IDM_PIN_FOLDER = 169;
    /// `Shift+C`: 選択項目を登録フォルダーへコピー転送。
    IDM_TRANSFER_REGISTERED_COPY = 170;
    /// `Shift+M`: 選択項目を登録フォルダーへ移動転送。
    IDM_TRANSFER_REGISTERED_MOVE = 171;

    // -- ツリーフォーカス版（同キーだが list と別動作）--
    /// ツリー `I`: ツリー選択パスのプロパティ。list `I`=[`IDM_FILE_INFO`] とは別経路（パス指定）。
    IDM_TREE_INFO = 172;
    /// ツリー `A`: ツリー選択パスの属性。list `A`=[`IDM_FILE_PROPERTIES`] とは別経路（パス指定）。
    IDM_TREE_ATTRIBUTES = 173;
    /// ツリー `T`: ツリー選択パスのタイムスタンプ更新（現状は未実装の予約 no-op）。
    IDM_TREE_TIMESTAMP = 174;

    // -- 表示モード / Omnibar --
    /// `1`: 単一ペイン表示へ。
    IDM_VIEW_SINGLE_PANE = 175;
    /// `2`: 2 ペイン表示へ。
    IDM_VIEW_DUAL_PANE = 176;
    /// `4`: アドレスバー（Omnibar）編集モードへフォーカス（#676）。
    IDM_OMNIBAR_EDIT = 177;

    // -- 選択 / ナビゲーション --
    /// `Space`: フォーカス項目の選択トグル＋次項目へ移動。
    IDM_SELECT_TOGGLE = 178;
    /// `Home`: 全選択トグル（全選択 ⇄ 全解除）。常時全選択の [`IDM_EDIT_SELECT_ALL`] とは別。
    IDM_SELECT_ALL_TOGGLE = 179;
    /// `End`: 直前に確定したパターンでマークをトグルする（#860）。該当行が全てマーク済みなら
    /// 解除、そうでなければ付与。パターン未確定なら no-op。ItemListView 既定の末尾移動を
    /// 横取りして無効化する役割（旧 `IDM_NAV_END_RESERVED`）も兼ねる。
    IDM_MARK_PATTERN_TOGGLE = 180;
    /// `L`: 移動先ダイアログ（Goto）を開く。
    IDM_NAV_GOTO = 181;
    /// `\`（BACKSLASH）: カレントドライブのルートへ移動。
    IDM_NAV_ROOT = 182;

    // -- タブ操作（Ctrl 併用）--
    /// `Ctrl+Insert`: カレントパスを新規タブで開く。
    IDM_TAB_NEW = 183;
    /// `Ctrl+F4`: アクティブタブを閉じる。
    IDM_TAB_CLOSE = 184;
    /// `Ctrl+PageUp`: 前のタブへ。
    IDM_TAB_PREV = 185;
    /// `Ctrl+PageDown`: 次のタブへ。
    IDM_TAB_NEXT = 186;

    /// 選択項目の一括リネームダイアログを開く（#935、親 #43）。単一/複数で分岐する
    /// [`IDM_EDIT_RENAME`]（`R`）とは別に、メニュー・コマンドパレットから常に
    /// 一括リネームを開くための明示コマンド。
    IDM_BATCH_RENAME = 187;

    /// フォーカス行をリストビュー内でその場編集する（#899、`F2`）。ダイアログを開く
    /// [`IDM_EDIT_RENAME`]（`R`・メニュー）とは入口が別で、確定後の改名ジョブ投入と Undo 登録は
    /// 同じ経路へ合流する。インラインで開始できない場合（ツリー・複数選択・`..`）はそのまま
    /// [`IDM_EDIT_RENAME`] と同じ動作へフォールバックする。
    IDM_EDIT_RENAME_INLINE = 206;

    /// 選択ローカルファイルを Windows クリップボードへコピーする（#872）。既存の
    /// [`IDM_EDIT_COPY`]（`C`＝ペイン間転送）とは別動作で、`OleSetClipboard` に載せて
    /// Explorer など他アプリへ渡す。ローカル FS 限定。
    IDM_CLIPBOARD_COPY = 188;
    /// 選択ローカルファイルを Windows クリップボードへ切り取る（#872）。コピーに加えて
    /// `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` を付与し、貼り付け側に移動を指示する。
    /// 既存の [`IDM_EDIT_CUT`]（`M`＝ペイン間転送）とは別動作。ローカル FS 限定。
    IDM_CLIPBOARD_CUT = 189;
    /// Windows クリップボードのファイルをアクティブペインのカレントへ貼り付ける（#873）。
    /// `CFSTR_PREFERREDDROPEFFECT` に従ってコピー／移動を決め、外部ドロップ（#588）と同じ
    /// 転送経路へ流す。クリップボードに `CF_HDROP` があるときだけ有効。
    IDM_CLIPBOARD_PASTE = 190;

    /// 選択項目のフルパスをテキストとしてクリップボードへコピーする（#863）。ファイルの実体を
    /// 載せる [`IDM_CLIPBOARD_COPY`] とは別で、載せるのは文字列（`CF_UNICODETEXT`）のみ。
    IDM_COPY_PATH = 193;
    /// 選択項目の名前（拡張子込み）だけをテキストとしてクリップボードへコピーする（#863）。
    IDM_COPY_NAME = 194;
    /// 選択項目が属するフォルダーのパスをテキストとしてクリップボードへコピーする（#863）。
    /// 既定のキー割当は持たず、コンテキストメニュー / メニューバー / コマンドパレットから実行する。
    IDM_COPY_PARENT_PATH = 195;

    /// `O`: 逆ペインをアクティブペインのパスへ合わせる（#869）。2 ペイン表示時のみ有効で、
    /// 遷移は通常のナビゲーション（履歴に積む）として行い、フォーカスとアクティブペインは動かさない。
    IDM_PANE_SYNC_TO_OTHER = 196;
    /// `Shift+O`: アクティブペインを逆ペインのパスへ合わせる（#869）。
    /// [`IDM_PANE_SYNC_TO_OTHER`] の逆方向。
    IDM_PANE_SYNC_FROM_OTHER = 197;

    /// `G`: パターン一括マーク（#860）。Omnibar のマークモードを起動し、確定した
    /// ワイルドカードパターンに該当する行をまとめてマークする。既存のマークは保持する。
    IDM_MARK_PATTERN = 199;
    /// `Shift+Home`: マーク反転（#860）。`..` を除く全行のマークを各々反転する。
    /// 全マークトグルの [`IDM_SELECT_ALL_TOGGLE`]（`Home`）と対になる。
    IDM_MARK_INVERT = 200;
    /// `W`: フォルダ比較マーク（#861）。逆ペインと突き合わせ、条件ダイアログで選んだ差分
    /// （欠落 / 新しい / サイズ相違）に該当する行をまとめてマークする。既存のマークは保持する。
    /// 2 ペイン表示時のみ有効。
    IDM_COMPARE_MARK = 201;
    /// フォルダーの同期（#940）。アクティブペインから逆ペインへ、差分をプレビューしてから
    /// 転送する（ミラー / 更新）。既定キーは持たない（メニューとコマンドパレットから起動）。
    /// 2 ペイン表示時のみ有効。
    IDM_FOLDER_SYNC = 202;
    /// 空フォルダーの検索（#941）。現在フォルダー配下を再帰走査し、実質空のフォルダーを
    /// `search://{現在フォルダー}?empty=folders` の検索結果として列挙する。結果は実体パスを
    /// 持つため、そのまま複数選択して削除（ゴミ箱・Undo 可）できる。既定キーは持たない
    /// （メニューとコマンドパレットから起動）。
    IDM_TOOLS_FIND_EMPTY_FOLDERS = 203;

    /// ナビゲーション履歴を一つ戻る（#900）。マウスの戻るボタン（`XBUTTON1`）とコマンド
    /// パレットから呼ぶ。既定のキー割当は持たない（`Chord` が `Alt` 修飾を持たないため。#1037）。
    IDM_NAV_BACK = 204;
    /// ナビゲーション履歴を一つ進む（#900）。マウスの進むボタン（`XBUTTON2`）とコマンド
    /// パレットから呼ぶ。[`IDM_NAV_BACK`] と対。
    IDM_NAV_FORWARD = 205;

    /// 選択項目を指すショートカット（`.lnk`）をカレントフォルダーへ作成する（#882）。
    /// Ctrl+Shift ドロップ（#590）と同じ生成経路・同じ命名規則（`<元名> - ショートカット.lnk`、
    /// 衝突時は連番）で、宛先だけが「アクティブペインのカレント」に固定される。ローカル FS 限定。
    IDM_FILE_CREATE_SHORTCUT = 207;

    /// カレントフォルダーを作業ディレクトリにしてターミナルを開く（#877）。起動先は
    /// Windows Terminal → `pwsh` → `powershell` の順にフォールバックする。対象は選択項目では
    /// なく**カレントフォルダー**なので、`..` にカーソルがあっても関係しない。ローカル FS 限定
    /// （UNC 共有を含む）。既定キーは持たない（メニュー・コマンドパレット・コンテキストメニュー
    /// から起動）。
    ///
    /// 当初は 208 だったが、同時期に入った [`IDM_VIEW_QUICK_LOOK`]（#40）と衝突していたため
    /// 210 へ移した（#1156）。どちらも分岐時点の最大値 207 を見て 208 を採ったもので、
    /// ディスパッチ順（navigation → view → file_ops）により本コマンドは常に Quick Look に
    /// 吸われていた。209 を飛ばすのは、未マージの PR#1152（#1105）が既にそこを押さえて
    /// いるため。**採番は `ALL_MENU_IDS` の最大値だけでなく、未マージ PR が採った番号まで
    /// 見て決める**（規約の限界は #1158 で扱う）。
    IDM_TOOLS_OPEN_TERMINAL = 210;
}

/// 「新規作成」テンプレート（#884）に貸し出すコマンド id 帯の先頭。
///
/// テンプレートはレジストリ（`HKCR\<拡張子>\ShellNew`）の内容で件数も並びも変わるため、
/// `IDM_*` のように固定 id を振れない。メニュー構築時の並び順 index を
/// `SHELLNEW_CMD_FIRST + index` として振り、`WM_COMMAND` 受信側が index へ戻して
/// [`WindowState`](crate::presentation::windows::window_state::WindowState) が保持している
/// テンプレート一覧を引く。
///
/// 帯は `IDM_*`（3 桁台）とシェルメニュー帯（`0x8000` 以降, #797）の**あいだ**に置く。どちらとも
/// 重ならないことは `shellnew_band_is_disjoint_from_other_ids` が検査する。
pub const SHELLNEW_CMD_FIRST: usize = 0x1000;
/// 「新規作成」テンプレート帯の末尾（256 枠）。テンプレートは実測で数十件のため十分な余裕がある。
/// 溢れた分はメニューに載せない（[`shellnew_cmd_index`] が `None` を返す id を作らない）。
pub const SHELLNEW_CMD_LAST: usize = SHELLNEW_CMD_FIRST + 0xFF;

/// コマンド id が「新規作成」テンプレート帯に属するなら、その index を返す（#884）。
pub fn shellnew_cmd_index(id: usize) -> Option<usize> {
    (SHELLNEW_CMD_FIRST..=SHELLNEW_CMD_LAST)
        .contains(&id)
        .then(|| id - SHELLNEW_CMD_FIRST)
}

/// 帯に載せられるテンプレートの最大件数（#884）。
pub const SHELLNEW_CMD_CAPACITY: usize = SHELLNEW_CMD_LAST - SHELLNEW_CMD_FIRST + 1;

/// メニューバー 1 項目のレイアウト要素。ラベルはコマンド id からレジストリ
/// （[`command_registry`](crate::presentation::command_registry)）の `menu_key` を引く。
enum MenuNode {
    /// コマンド項目。id からラベル・有効条件をレジストリで解決する。
    Item(usize),
    /// 区切り線。
    Separator,
}

/// メニューバー 1 個のサブメニュー（トップレベル項目）。
struct MenuSection {
    /// サブメニュー見出しの i18n キー（`menu-*`）。
    title_key: &'static str,
    /// 掲載する項目の並び。
    items: &'static [MenuNode],
}

/// メニューバーの構成（#876）。「どのコマンドをどのサブメニューにどの順で並べるか」という
/// レイアウトだけをここに宣言し、各項目の表示名・有効条件はレジストリから引く。ネットワークの
/// ログイン項目は認証状態に応じて `WM_INITMENUPOPUP`（`lifecycle.rs`）でログアウトへ差し替える
/// ため、ここではログイン id だけを載せる。
const MENUBAR: &[MenuSection] = &[
    MenuSection {
        title_key: "menu-file",
        items: &[
            MenuNode::Item(IDM_FILE_CREATE_SHORTCUT),
            MenuNode::Separator,
            MenuNode::Item(IDM_FILE_EXIT),
        ],
    },
    MenuSection {
        title_key: "menu-dir",
        items: &[
            MenuNode::Item(IDM_DIR_NEW),
            MenuNode::Separator,
            MenuNode::Item(IDM_TOGGLE_REGISTERED_FOLDER),
            MenuNode::Item(IDM_SHOW_REGISTERED_FOLDER_DIALOG),
        ],
    },
    MenuSection {
        title_key: "menu-network",
        items: &[
            MenuNode::Item(IDM_NET_SMB_CONNECT),
            MenuNode::Item(IDM_NET_SMB_CONNECTIONS),
            MenuNode::Item(IDM_NET_SFTP_CONNECT),
            MenuNode::Item(IDM_NET_FTP_CONNECT),
            MenuNode::Item(IDM_NET_WEBDAV_CONNECT),
            MenuNode::Separator,
            MenuNode::Item(IDM_NET_M365_LOGIN),
            MenuNode::Item(IDM_NET_ODP_LOGIN),
            MenuNode::Item(IDM_NET_GD_LOGIN),
            MenuNode::Item(IDM_NET_DROPBOX_LOGIN),
            MenuNode::Item(IDM_NET_BOX_LOGIN),
            MenuNode::Separator,
            MenuNode::Item(IDM_CLOUD_MANAGE),
        ],
    },
    MenuSection {
        title_key: "menu-edit",
        items: &[
            MenuNode::Item(IDM_EDIT_UNDO),
            MenuNode::Item(IDM_EDIT_REDO),
            MenuNode::Separator,
            MenuNode::Item(IDM_EDIT_COPY),
            MenuNode::Item(IDM_EDIT_MOVE),
            MenuNode::Item(IDM_EDIT_DELETE),
            MenuNode::Item(IDM_EDIT_DELETE_PERMANENT),
            MenuNode::Item(IDM_EDIT_RENAME),
            MenuNode::Item(IDM_BATCH_RENAME),
            MenuNode::Separator,
            MenuNode::Item(IDM_CLIPBOARD_COPY),
            MenuNode::Item(IDM_CLIPBOARD_CUT),
            MenuNode::Item(IDM_CLIPBOARD_PASTE),
            MenuNode::Separator,
            MenuNode::Item(IDM_COPY_PATH),
            MenuNode::Item(IDM_COPY_NAME),
            MenuNode::Item(IDM_COPY_PARENT_PATH),
            MenuNode::Separator,
            MenuNode::Item(IDM_EDIT_SELECT_ALL),
            MenuNode::Item(IDM_MARK_PATTERN),
            MenuNode::Item(IDM_MARK_PATTERN_TOGGLE),
            MenuNode::Item(IDM_MARK_INVERT),
            MenuNode::Item(IDM_COMPARE_MARK),
            MenuNode::Separator,
            MenuNode::Item(IDM_FOLDER_SYNC),
        ],
    },
    MenuSection {
        title_key: "menu-view",
        items: &[
            MenuNode::Item(IDM_VIEW_REFRESH),
            MenuNode::Item(IDM_VIEW_TREE),
            MenuNode::Item(IDM_VIEW_GRID),
            MenuNode::Item(IDM_VIEW_SHOW_HIDDEN),
            MenuNode::Item(IDM_VIEW_PREVIEW),
            MenuNode::Item(IDM_VIEW_QUICK_LOOK),
            MenuNode::Separator,
            MenuNode::Item(IDM_VIEW_APPLY_VIEWPROPS),
        ],
    },
    MenuSection {
        title_key: "menu-tools",
        items: &[
            MenuNode::Item(IDM_TOOLS_FIND_EMPTY_FOLDERS),
            MenuNode::Item(IDM_TOOLS_OPEN_TERMINAL),
        ],
    },
    MenuSection {
        title_key: "menu-settings",
        items: &[MenuNode::Item(IDM_SETTINGS_OPEN)],
    },
    MenuSection {
        title_key: "menu-help",
        items: &[MenuNode::Item(IDM_HELP_ABOUT)],
    },
];

pub fn create_menu(window: HWND) -> Result<(), windows::core::Error> {
    use crate::infrastructure::i18n::tr;
    use crate::presentation::command_registry;
    use crate::presentation::components::menu_builder::MenuBuilder;
    unsafe {
        let mut builder = MenuBuilder::new_menubar()?;
        for section in MENUBAR {
            let mut popup = MenuBuilder::new_popup()?;
            for node in section.items {
                popup = match node {
                    MenuNode::Item(id) => {
                        // メニュー掲載コマンドは menu_key を必ず持つ（レジストリ側で保証）。
                        let label = command_registry::by_id(*id)
                            .and_then(|c| c.menu_key)
                            .map(tr)
                            .unwrap_or_default();
                        popup.add_item(*id, &label)
                    }
                    MenuNode::Separator => popup.add_separator(),
                };
            }
            builder = builder.add_submenu(popup, &tr(section.title_key));
        }
        SetMenu(window, Some(builder.build()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::itemviews::shell_context_menu::SHELL_CMD_FIRST;
    use std::collections::HashMap;

    /// コマンド id の重複を検出する（#1015）。
    ///
    /// `IDM_*` は離れた場所に群ごとに宣言されるうえ、値の重複はコンパイルエラーにならない。
    /// #862 では新設の完全削除 id が [`IDM_EDIT_CUT`]（126）と衝突し、Shift+Delete が
    /// 「切り取り」を実行するという形で**実機で初めて**露見した。検査対象は
    /// [`ALL_MENU_IDS`]（`define_menu_ids!` が定義と同時に生成する）なので取りこぼしがない。
    #[test]
    fn menu_ids_are_unique() {
        let mut seen: HashMap<usize, &str> = HashMap::new();
        for &(name, id) in ALL_MENU_IDS {
            if let Some(prev) = seen.insert(id, name) {
                panic!(
                    "コマンド id {id} が {prev} と {name} で重複している。\
                     新しい id は ALL_MENU_IDS の最大値 + 1 を採ること（menu.rs 冒頭の採番規約）"
                );
            }
        }
    }

    /// 独自コマンド id がシェルコンテキストメニュー帯（#797）へ踏み込まないこと。
    ///
    /// 踏み込むと `TrackPopupMenu` の戻り値からシェル項目と区別できなくなり、右クリック
    /// メニューの選択が別コマンドとして実行される。
    #[test]
    fn menu_ids_stay_below_shell_band() {
        let shell_first = SHELL_CMD_FIRST as usize;
        for &(name, id) in ALL_MENU_IDS {
            assert!(
                id < shell_first,
                "{name} = {id} がシェル帯（{shell_first:#x} 以降）に入っている"
            );
        }
    }

    /// `IDM_*` がマクロの外で定義されていないこと（#1015）。
    ///
    /// マクロの外に `pub const IDM_FOO: usize = 126;` と書くと [`ALL_MENU_IDS`] に載らず、
    /// 上の重複検査をすり抜けたまま既存 id と衝突しうる（まさに #862 の再現）。定義箇所は
    /// 本ファイルに閉じているため、自身のソースを読んで直接見張る。
    #[test]
    fn no_menu_ids_are_defined_outside_the_macro() {
        // `define_menu_ids!` の展開テンプレート行は `pub const $name:` なのでここには掛からない。
        let strays: Vec<&str> = include_str!("menu.rs")
            .lines()
            .filter(|l| l.trim_start().starts_with("pub const IDM_"))
            .collect();
        assert!(
            strays.is_empty(),
            "IDM_* は define_menu_ids! の中で定義すること（マクロ外の定義は重複検査に載らない）: {strays:?}"
        );
    }

    /// 「新規作成」テンプレート帯（#884）が `IDM_*` ともシェル帯（#797）とも重ならないこと。
    ///
    /// 重なると、右クリックで選んだテンプレートが無関係なコマンドとして実行される（#862 と
    /// 同じ壊れ方）。帯は動的に配るため、個々の id を重複検査に載せられない。境界で見張る。
    #[test]
    fn shellnew_band_is_disjoint_from_other_ids() {
        for &(name, id) in ALL_MENU_IDS {
            assert!(
                id < SHELLNEW_CMD_FIRST,
                "{name} = {id} が新規作成テンプレート帯（{SHELLNEW_CMD_FIRST:#x} 以降）に入っている"
            );
        }
        assert!(
            SHELLNEW_CMD_LAST < SHELL_CMD_FIRST as usize,
            "新規作成テンプレート帯がシェル帯へ踏み込んでいる"
        );
    }

    /// 帯の id ↔ index が往復すること。境界の外は `None`（他コマンドを取り違えない）。
    #[test]
    fn shellnew_cmd_index_round_trips() {
        assert_eq!(shellnew_cmd_index(SHELLNEW_CMD_FIRST), Some(0));
        assert_eq!(
            shellnew_cmd_index(SHELLNEW_CMD_LAST),
            Some(SHELLNEW_CMD_CAPACITY - 1)
        );
        assert_eq!(shellnew_cmd_index(SHELLNEW_CMD_FIRST - 1), None);
        assert_eq!(shellnew_cmd_index(SHELLNEW_CMD_LAST + 1), None);
        assert_eq!(shellnew_cmd_index(IDM_DIR_NEW), None);
    }

    /// 一覧が空でない（マクロの展開が壊れていない）ことの番人。上の 2 テストは
    /// [`ALL_MENU_IDS`] が空でも通ってしまうため。
    #[test]
    fn all_menu_ids_is_populated() {
        assert!(
            ALL_MENU_IDS.len() > 50,
            "ALL_MENU_IDS の件数が想定より少ない: {}",
            ALL_MENU_IDS.len()
        );
        assert!(
            ALL_MENU_IDS
                .iter()
                .any(|&(name, id)| { name == "IDM_EDIT_CUT" && id == IDM_EDIT_CUT })
        );
    }
}
