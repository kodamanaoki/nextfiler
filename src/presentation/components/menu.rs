use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::SetMenu;

// Menu Command IDs
pub const IDM_FILE_OPEN: usize = 100;
pub const IDM_FILE_EXIT: usize = 101;
pub const IDM_DIR_NEW: usize = 111;
pub const IDM_TOGGLE_REGISTERED_FOLDER: usize = 112;
pub const IDM_SHOW_REGISTERED_FOLDER_DIALOG: usize = 113;
pub const IDM_TOGGLE_REGISTERED_FOLDER_ITEM: usize = 114;
/// リスト選択フォルダーをピン留めにトグル追加/解除（#657）。
pub const IDM_TOGGLE_PINNED_ITEM: usize = 115;
/// ツリーのピンノードをピン留め解除（#657）。
pub const IDM_UNPIN: usize = 116;
pub const IDM_EDIT_COPY: usize = 121;
pub const IDM_EDIT_MOVE: usize = 122;
pub const IDM_EDIT_DELETE: usize = 123;
pub const IDM_EDIT_RENAME: usize = 124;
pub const IDM_EDIT_SELECT_ALL: usize = 125;
pub const IDM_EDIT_UNDO: usize = 129;
pub const IDM_EDIT_REDO: usize = 130;
pub const IDM_VIEW_REFRESH: usize = 131;
pub const IDM_VIEW_TREE: usize = 132;
/// コンテンツペインを詳細/グリッド（大アイコン）表示でトグルする（#535）。
pub const IDM_VIEW_GRID: usize = 135;
/// 隠しファイル（`FILE_ATTRIBUTE_HIDDEN`）の表示/非表示をトグルする（#835）。フォルダー単位で
/// `ViewProperties.show_hidden`（#478 経路）へ永続化する。
pub const IDM_VIEW_SHOW_HIDDEN: usize = 136;
/// 列ヘッダー右クリックの「表示する列」メニュー項目（#836）。詳細表示の各列の表示/非表示を
/// トグルし、フォルダー単位で `ViewProperties.visible_columns`（#478 経路）へ永続化する。
/// Name 列は必須のため無効項目（チェック済・トグル不可）として表示する。
pub const IDM_VIEW_COL_NAME: usize = 137;
pub const IDM_VIEW_COL_SIZE: usize = 138;
pub const IDM_VIEW_COL_TYPE: usize = 139;
pub const IDM_VIEW_COL_MODIFIED: usize = 140;
/// 現在フォルダーの表示設定を、その配下すべてのサブフォルダーへ再帰適用する（#485・
/// Dolphin ApplyViewPropsJob 相当）。「表示」メニューとファイル一覧の右クリックから呼ぶ。
pub const IDM_VIEW_APPLY_VIEWPROPS: usize = 141;
/// プレビューペインの表示切替（#795）。右ドッキングのプレビュー領域を ON/OFF する。
pub const IDM_VIEW_PREVIEW: usize = 142;
/// 親フォルダーへ移動（#677）。コマンドバーの「上へ」とコマンドパレットから呼ぶ。
/// メニューバーには載せない（Backspace と重複するため）。
pub const IDM_NAV_UP: usize = 134;
/// Omnibar 検索モード起動（#649）。メニューバーには載せず、コマンドパレット（#42）から呼ぶ。
pub const IDM_OMNIBAR_SEARCH: usize = 133;
pub const IDM_SETTINGS_OPEN: usize = 161;
pub const IDM_NET_M365_LOGIN: usize = 151;
pub const IDM_NET_M365_LOGOUT: usize = 152;
pub const IDM_NET_ODP_LOGIN: usize = 155;
pub const IDM_NET_ODP_LOGOUT: usize = 156;
pub const IDM_NET_SMB_CONNECT: usize = 157;
pub const IDM_NET_SMB_CONNECTIONS: usize = 158;
pub const IDM_NET_SFTP_CONNECT: usize = 159;
pub const IDM_NET_FTP_CONNECT: usize = 160;
/// WebDAV 接続（#870）。ネットワーク系（157-160）の直後は既に別用途で埋まっているため、
/// 末尾の空き番 192 を割り当てる。
pub const IDM_NET_WEBDAV_CONNECT: usize = 192;
pub const IDM_NET_GD_LOGIN: usize = 162;
pub const IDM_NET_GD_LOGOUT: usize = 163;
pub const IDM_CLOUD_MANAGE: usize = 164;
pub const IDM_NET_DROPBOX_LOGIN: usize = 165;
pub const IDM_NET_DROPBOX_LOGOUT: usize = 166;
pub const IDM_NET_BOX_LOGIN: usize = 167;
pub const IDM_NET_BOX_LOGOUT: usize = 168;
pub const IDM_HELP_ABOUT: usize = 191;

// Context Menu Specific IDs
pub const IDM_FILE_PROPERTIES: usize = 104;
pub const IDM_EDIT_CUT: usize = 126;
// pub const IDM_EDIT_PASTE: usize = 127;
pub const IDM_EDIT_RESTORE: usize = 128;

// ===== キーボードアクション用コマンド ID（#878）=====
//
// 従来キーボードの match で直接コントローラを呼んでいたアクションへ Command ID を付与し、
// chord→Command ID 束縛テーブル（[`keyboard::binding`](crate::presentation::keyboard::binding)）
// と `WM_COMMAND` ディスパッチへ合流させる。空き ID 帯（143-150 / 169-186）から採番する。

// -- list ファイル操作 --
/// `N`: 空ファイルを新規作成。
pub const IDM_FILE_NEW: usize = 143;
/// `E`: 選択ファイルをエディタで開く。
pub const IDM_FILE_EDIT: usize = 144;
/// `I`: リスト選択項目のファイル情報（プロパティ）。`A`=[`IDM_FILE_PROPERTIES`] とは別動作。
pub const IDM_FILE_INFO: usize = 145;
/// `B`: 選択ファイルを複製。
pub const IDM_FILE_DUPLICATE: usize = 146;
/// `X`: 選択ファイルを実行。
pub const IDM_FILE_EXECUTE: usize = 147;
/// `P`: 選択項目を圧縮（アーカイブ作成）。
pub const IDM_FILE_COMPRESS: usize = 148;
/// `U`: 選択アーカイブを展開。
pub const IDM_FILE_EXTRACT: usize = 149;
/// `T`: 選択項目のタイムスタンプを更新。
pub const IDM_FILE_TIMESTAMP: usize = 150;
/// `^`（CARET）: カレントフォルダーをピン留めにトグル（#657）。`Q`=登録フォルダーと対。
/// リスト選択項目の [`IDM_TOGGLE_PINNED_ITEM`] とは別（カレント自身が対象）。
pub const IDM_PIN_FOLDER: usize = 169;
/// `Shift+C`: 選択項目を登録フォルダーへコピー転送。
pub const IDM_TRANSFER_REGISTERED_COPY: usize = 170;
/// `Shift+M`: 選択項目を登録フォルダーへ移動転送。
pub const IDM_TRANSFER_REGISTERED_MOVE: usize = 171;

// -- ツリーフォーカス版（同キーだが list と別動作）--
/// ツリー `I`: ツリー選択パスのプロパティ。list `I`=[`IDM_FILE_INFO`] とは別経路（パス指定）。
pub const IDM_TREE_INFO: usize = 172;
/// ツリー `A`: ツリー選択パスの属性。list `A`=[`IDM_FILE_PROPERTIES`] とは別経路（パス指定）。
pub const IDM_TREE_ATTRIBUTES: usize = 173;
/// ツリー `T`: ツリー選択パスのタイムスタンプ更新（現状は未実装の予約 no-op）。
pub const IDM_TREE_TIMESTAMP: usize = 174;

// -- 表示モード / Omnibar --
/// `1`: 単一ペイン表示へ。
pub const IDM_VIEW_SINGLE_PANE: usize = 175;
/// `2`: 2 ペイン表示へ。
pub const IDM_VIEW_DUAL_PANE: usize = 176;
/// `4`: アドレスバー（Omnibar）編集モードへフォーカス（#676）。
pub const IDM_OMNIBAR_EDIT: usize = 177;

// -- 選択 / ナビゲーション --
/// `Space`: フォーカス項目の選択トグル＋次項目へ移動。
pub const IDM_SELECT_TOGGLE: usize = 178;
/// `Home`: 全選択トグル（全選択 ⇄ 全解除）。常時全選択の [`IDM_EDIT_SELECT_ALL`] とは別。
pub const IDM_SELECT_ALL_TOGGLE: usize = 179;
/// `End`: 予約キー（現状 no-op）。ItemListView 既定の末尾移動を横取りして無効化する。
pub const IDM_NAV_END_RESERVED: usize = 180;
/// `L`: 移動先ダイアログ（Goto）を開く。
pub const IDM_NAV_GOTO: usize = 181;
/// `\`（BACKSLASH）: カレントドライブのルートへ移動。
pub const IDM_NAV_ROOT: usize = 182;

// -- タブ操作（Ctrl 併用）--
/// `Ctrl+Insert`: カレントパスを新規タブで開く。
pub const IDM_TAB_NEW: usize = 183;
/// `Ctrl+F4`: アクティブタブを閉じる。
pub const IDM_TAB_CLOSE: usize = 184;
/// `Ctrl+PageUp`: 前のタブへ。
pub const IDM_TAB_PREV: usize = 185;
/// `Ctrl+PageDown`: 次のタブへ。
pub const IDM_TAB_NEXT: usize = 186;

/// 選択項目の一括リネームダイアログを開く（#935、親 #43）。単一/複数で分岐する
/// [`IDM_EDIT_RENAME`]（`F2` / `R`）とは別に、メニュー・コマンドパレットから常に
/// 一括リネームを開くための明示コマンド。
pub const IDM_BATCH_RENAME: usize = 187;

/// 選択ローカルファイルを Windows クリップボードへコピーする（#872）。既存の
/// [`IDM_EDIT_COPY`]（`C`＝ペイン間転送）とは別動作で、`OleSetClipboard` に載せて
/// Explorer など他アプリへ渡す。ローカル FS 限定。
pub const IDM_CLIPBOARD_COPY: usize = 188;
/// 選択ローカルファイルを Windows クリップボードへ切り取る（#872）。コピーに加えて
/// `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` を付与し、貼り付け側に移動を指示する。
/// 既存の [`IDM_EDIT_CUT`]（`M`＝ペイン間転送）とは別動作。ローカル FS 限定。
pub const IDM_CLIPBOARD_CUT: usize = 189;
/// Windows クリップボードのファイルをアクティブペインのカレントへ貼り付ける（#873）。
/// `CFSTR_PREFERREDDROPEFFECT` に従ってコピー／移動を決め、外部ドロップ（#588）と同じ
/// 転送経路へ流す。クリップボードに `CF_HDROP` があるときだけ有効。
pub const IDM_CLIPBOARD_PASTE: usize = 190;

/// 選択項目のフルパスをテキストとしてクリップボードへコピーする（#863）。ファイルの実体を
/// 載せる [`IDM_CLIPBOARD_COPY`] とは別で、載せるのは文字列（`CF_UNICODETEXT`）のみ。
pub const IDM_COPY_PATH: usize = 193;
/// 選択項目の名前（拡張子込み）だけをテキストとしてクリップボードへコピーする（#863）。
pub const IDM_COPY_NAME: usize = 194;
/// 選択項目が属するフォルダーのパスをテキストとしてクリップボードへコピーする（#863）。
/// 既定のキー割当は持たず、コンテキストメニュー / メニューバー / コマンドパレットから実行する。
pub const IDM_COPY_PARENT_PATH: usize = 195;

/// `O`: 逆ペインをアクティブペインのパスへ合わせる（#869）。2 ペイン表示時のみ有効で、
/// 遷移は通常のナビゲーション（履歴に積む）として行い、フォーカスとアクティブペインは動かさない。
pub const IDM_PANE_SYNC_TO_OTHER: usize = 196;
/// `Shift+O`: アクティブペインを逆ペインのパスへ合わせる（#869）。
/// [`IDM_PANE_SYNC_TO_OTHER`] の逆方向。
pub const IDM_PANE_SYNC_FROM_OTHER: usize = 197;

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
        items: &[MenuNode::Item(IDM_FILE_EXIT)],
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
            MenuNode::Separator,
            MenuNode::Item(IDM_VIEW_APPLY_VIEWPROPS),
        ],
    },
    // ツール（現状は空）。
    MenuSection {
        title_key: "menu-tools",
        items: &[],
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
