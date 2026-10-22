//! メニューバーのレイアウトと、コマンド id（`IDM_*`）の正典。
//!
//! # コマンド id の採番規約（#1015・#1158）
//!
//! - `IDM_*` は必ず `define_menu_ids!` の中で定義する。マクロが定数と全 id 一覧
//!   [`ALL_MENU_IDS`] を同じ入力から生成するため、一覧への載せ忘れが起きない。
//! - **値は書かない**。`MENU_ID_BASE` から宣言順に自動で振られるので、新しいコマンドは
//!   意味の近い並びへ 1 行足すだけでよい。
//! - 途中へ挿入・削除すると後続の id の値はずれる。値はどこにも永続化していない
//!   （config の `[keybindings]` はコマンド**名**で引く）うえ、参照はすべて定数経由なので
//!   影響しない。生の数値直書きは `registry_ids_are_defined_in_menu` が禁じている。
//! - `0x8000` 以降はシェルコンテキストメニュー（#797）に貸し出している帯
//!   （[`SHELL_CMD_FIRST`](crate::presentation::itemviews::shell_context_menu::SHELL_CMD_FIRST)
//!   ..=`SHELL_CMD_LAST`）。`IDM_*` はこの帯へ踏み込まない（`menu_ids_stay_below_shell_band`）。
//!
//! ## 手書きの値をやめた理由（#1158）
//!
//! 旧規約は「新しい id は [`ALL_MENU_IDS`] の最大値 + 1」だった。これは**並行 PR で破れる**。
//! 各 PR は自分のブランチで最大値を見るため全員が同じ番号を採り、それぞれのブランチでは
//! `menu_ids_are_unique` が緑のまま、マージ後に初めて衝突する。実際 #1156 では #40 / #877 /
//! #1105 の 3 本が揃って 208 を採り、先の 2 本が `main` へ入った時点で `origin/main` から
//! 分岐した全ブランチのフル CI が赤くなった。宣言順の自動採番なら、別々の位置へ追記した
//! ブランチ同士がマージされても値は自動的に一意になる（同じ位置なら git の競合として出る）。
//!
//! # 定義しただけでは動かない（#1197）
//!
//! id を足したら [`command_handler`](crate::presentation::command_handler) の
//! `dispatch_commands!` へ分岐も足すこと。定義・掲載・レジストリ登録だけ揃った状態は
//! 「メニューに項目はあるが押しても無反応」になる（#1183 の [`IDM_HELP_ABOUT`]）。
//! `every_command_id_reaches_a_handler` が [`ALL_MENU_IDS`] の網羅を見張っている。
//!
//! id の重複は**コンパイルもテストも通り、実機で初めて誤動作として現れる**。#862 では
//! 新設の完全削除 id が離れた場所の [`IDM_EDIT_CUT`] と衝突し、Shift+Delete が
//! 「切り取り」を実行して移動先ダイアログが開いた。この再発を防ぐのが上記の仕組みとテスト。

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::SetMenu;

/// `IDM_*` の採番開始値（#1158）。以降は宣言順に 1 ずつ増える。
///
/// 3 桁台から始めるのは、ダイアログのコントロール id など Win32 側の小さな値と
/// ログ上で見分けやすくするため。上限側は「新規作成」テンプレート帯（[`SHELLNEW_CMD_FIRST`]、
/// `0x1000`）まで約 4000 の余地があり、`shellnew_band_is_disjoint_from_other_ids` が見張る。
const MENU_ID_BASE: usize = 100;

/// コマンド id（`IDM_*`）を宣言順に採番し、同時に全 id 一覧 [`ALL_MENU_IDS`] を生成する
/// （#1015・#1158）。
///
/// 値は書かない（[`MENU_ID_BASE`] からの連番）。並行 PR がそれぞれ別の位置へ追記しても
/// マージ後に自動で一意になるため、「各ブランチでは緑、マージ後に初めて衝突」（#1156）が
/// 構造的に起きない。定義と一覧も同じ入力から導出されるので、「定数は足したが一覧に載せ忘れて
/// 検査をすり抜ける」も起きない。各定数のドキュメントコメントはそのまま書ける。
///
/// ```ignore
/// define_menu_ids! {
///     /// 説明。
///     IDM_FILE_OPEN;
/// }
/// ```
macro_rules! define_menu_ids {
    ($(
        $(#[$attr:meta])*
        $name:ident;
    )*) => {
        /// 宣言順を値へ変える補助（#1158）。フィールドなし enum の判別子は宣言順に 0, 1, 2 … と
        /// 振られ、`as usize` は定数式なのでそのまま id のオフセットに使える。再帰マクロで
        /// 数える形は展開段数が定数の個数に比例し `recursion_limit`（既定 128）に当たるため採らない。
        #[allow(non_camel_case_types, clippy::enum_variant_names)]
        enum MenuIdIndex {
            $($name),*
        }

        $(
            $(#[$attr])*
            pub const $name: usize = MENU_ID_BASE + MenuIdIndex::$name as usize;
        )*

        /// 定義済みコマンド id の全一覧（定数名, 値）。`define_menu_ids!` が定数定義と同時に
        /// 生成するため、手で保守する必要はない。重複検査と帯の境界検査の基準になる。
        pub const ALL_MENU_IDS: &[(&str, usize)] = &[$((stringify!($name), $name)),*];
    };
}

define_menu_ids! {

    // Menu Command IDs
    IDM_FILE_OPEN;
    /// 新しいトップレベルウィンドウをアクティブタブの現在地で開く（#798）。
    IDM_FILE_NEW_WINDOW;
    IDM_FILE_EXIT;
    IDM_DIR_NEW;
    /// 新規フォルダーを作り、選択項目をその中へまとめて移動する（#1412）。
    IDM_DIR_NEW_WITH_SELECTION;
    IDM_TOGGLE_REGISTERED_FOLDER;
    IDM_SHOW_REGISTERED_FOLDER_DIALOG;
    IDM_TOGGLE_REGISTERED_FOLDER_ITEM;
    /// リスト選択フォルダーをピン留めにトグル追加/解除（#657）。
    IDM_TOGGLE_PINNED_ITEM;
    /// ツリーのピンノードをピン留め解除（#657）。
    IDM_UNPIN;
    IDM_EDIT_COPY;
    IDM_EDIT_MOVE;
    /// 階層再現コピー（#1645）。選択項目を、一覧が載せた所在ごと宛先の下へ再現して運ぶ。
    /// メニューバーには載せず、コマンドパレットと `[keybindings]` から呼ぶ。
    IDM_EDIT_COPY_KEEP_FOLDERS;
    /// 階層再現移動（#1645）。[`IDM_EDIT_COPY_KEEP_FOLDERS`] の移動版。
    IDM_EDIT_MOVE_KEEP_FOLDERS;
    /// 集中複写（#1479）。選択項目を、一覧が載せた所在を名前へ畳んで宛先の直下へ運ぶ。
    /// [`IDM_EDIT_COPY_KEEP_FOLDERS`] と対の向きで、収集は同じ・配置だけが違う。
    IDM_EDIT_COPY_FLATTEN;
    /// 集中移動（#1479）。[`IDM_EDIT_COPY_FLATTEN`] の移動版。
    IDM_EDIT_MOVE_FLATTEN;
    /// 別名でコピー（#1473）。選択 1 件を、宛先入力ダイアログで名前を変えて運ぶ。
    /// メニューバーには載せず、コマンドパレットと `[keybindings]` から呼ぶ。
    IDM_EDIT_COPY_AS;
    /// 別名で移動（#1473）。[`IDM_EDIT_COPY_AS`] の移動版。
    IDM_EDIT_MOVE_AS;
    /// 条件付きコピー（#1451）。保存したフィルターを選び、一致するものだけを運ぶ。
    IDM_EDIT_COPY_FILTERED;
    /// 条件付き移動（#1451）。[`IDM_EDIT_COPY_FILTERED`] の移動版。
    IDM_EDIT_MOVE_FILTERED;
    /// 除外してコピー（#1406）。除外パターンを入力し、一致しないものだけを運ぶ。
    IDM_EDIT_COPY_EXCLUDING;
    /// 除外して移動（#1406）。[`IDM_EDIT_COPY_EXCLUDING`] の移動版。
    IDM_EDIT_MOVE_EXCLUDING;
    /// 条件付き削除（#2240）。保存したフィルターを選び、一致するものだけをごみ箱へ送る。
    IDM_EDIT_DELETE_FILTERED;
    /// フォルダーの中身を引き上げ（#1439）。選択フォルダーの直下の子をカレントへ移動し、
    /// 空になったフォルダーを消す。メニューバーには載せず、コマンドパレット・
    /// コンテキストメニュー・`[keybindings]` から呼ぶ。
    IDM_EDIT_LIFT_CONTENTS;
    IDM_EDIT_DELETE;
    /// ごみ箱を経由しない恒久削除（#862、`Shift+Delete` / `Shift+D`）。Undo 対象外。
    IDM_EDIT_DELETE_PERMANENT;
    IDM_EDIT_RENAME;
    IDM_EDIT_SELECT_ALL;
    IDM_EDIT_UNDO;
    IDM_EDIT_REDO;
    IDM_EDIT_UNDO_HISTORY;
    IDM_VIEW_REFRESH;
    /// 自動更新（ディレクトリ監視）の一時停止をトグルする（#1375）。停止中は一覧もツリーも
    /// 外部変更を追わず、表示中フォルダーの存在確認も止まる。セッション限りで保存しない。
    IDM_VIEW_AUTO_UPDATE;
    /// 継続的パス同期（ナビゲーション同期）をトグルする（#1432）。オンの間、片方のペインの
    /// 移動にもう一方が追従する。セッション限りで保存しない。
    IDM_VIEW_NAV_SYNC;
    IDM_VIEW_TREE;
    /// ツリーの展開・選択をアクティブペインの現在地へ揃え直す（#1752）。ツリーは
    /// [`TreeViewPanel`](crate::presentation::panels::TreeViewPanel) で URL に自動追随するが、
    /// 利用者が手で畳んだ・スクロールしたあとに現在地へ戻す導線がこれまで無かった
    /// （[`IDM_VIEW_REFRESH`] はアクティブペインの一覧だけを更新する）。
    IDM_TREE_REVEAL_CURRENT;
    /// ツリーのノードをすべて折りたたむ（#1752）。[`IDM_TREE_REVEAL_CURRENT`] と対になる。
    /// セクション見出しの折りたたみは保存時に `collapsed_tree_sections` へ載る（#659）。
    IDM_TREE_COLLAPSE_ALL;
    /// 現在のフォルダーへ至る枝だけを残して畳む（#1468）。[`IDM_TREE_COLLAPSE_ALL`] が
    /// 現在地まで見失うのに対し、こちらは畳んだうえで現在地を出したままにする。
    IDM_TREE_COLLAPSE_OTHERS;
    /// ツリーを絞り込む入力へ入る（#1447）。ツリーにフォーカスがあるときの `/` と同じ
    /// ツリー絞り込みモード（`OmnibarMode::TreeFilter`）へ入る。ツリーの余白メニューにも並べる。
    IDM_TREE_FILTER;
    /// ツリー選択のロックをトグルする（#1898）。ロック中は選択が動いてもペインは移動せず、
    /// Enter で選択ノードへ移動する。セッション限り。ツリーの余白メニューにも並べる。
    IDM_TREE_LOCK;
    /// ツールバー（コマンドバー #677）の表示・非表示をトグルする（#1505）。隠すのは
    /// ヘッダー帯の下段だけで、アドレスバー行は残る。`window.show_toolbar` へ永続化する。
    IDM_VIEW_TOOLBAR;
    /// フォルダーバー（登録フォルダー常設バー #1431）の表示・非表示をトグルする。
    /// ヘッダー帯のコマンドバー行の下に 1 行足す。`window.show_folder_bar` へ永続化する。
    IDM_VIEW_FOLDER_BAR;
    /// ステータスバーの表示・非表示をトグルする（#1505）。クラウド接続アイコンは
    /// ステータスバーのパートなので一緒に隠れる。`window.show_status_bar` へ永続化する。
    IDM_VIEW_STATUS_BAR;
    /// コンテンツペインを詳細/グリッド（大アイコン）表示でトグルする（#535）。
    IDM_VIEW_GRID;
    /// グリッド表示のアイコンサイズを中（枠 96px）にする（#883）。詳細表示中ならグリッドへ
    /// 切り替える。フォルダー単位で `ViewProperties.icon_size`（#478 経路）へ永続化する。
    IDM_VIEW_ICON_SIZE_MEDIUM;
    /// グリッド表示のアイコンサイズを大（枠 144px）にする（#883）。
    IDM_VIEW_ICON_SIZE_LARGE;
    /// グリッド表示のアイコンサイズを特大（枠 192px）にする（#883）。
    IDM_VIEW_ICON_SIZE_EXTRA_LARGE;
    /// キーボード・パレットから並べ替えの基準と昇降を変える（#1480）。基準 5 つ・昇降 2 つはそれぞれ排他の
    /// ラジオ扱い。既定キーは割り当てない。
    IDM_VIEW_SORT_NAME;
    IDM_VIEW_SORT_SIZE;
    IDM_VIEW_SORT_MODIFIED;
    IDM_VIEW_SORT_CREATED;
    IDM_VIEW_SORT_TYPE;
    /// メタデータ（#1385）の 6 フィールドを基準にする並べ替え（#2571）。
    IDM_VIEW_SORT_DATE_TAKEN;
    IDM_VIEW_SORT_DIMENSIONS;
    IDM_VIEW_SORT_TITLE;
    IDM_VIEW_SORT_ARTIST;
    IDM_VIEW_SORT_ALBUM;
    IDM_VIEW_SORT_PAGES;
    IDM_VIEW_SORT_ASCENDING;
    IDM_VIEW_SORT_DESCENDING;
    IDM_VIEW_SORT_NEXT_ROLE;
    IDM_VIEW_SORT_PREV_ROLE;
    /// 並べ替えの基準と昇降を選ぶポップアップを開く（#1480）。
    IDM_VIEW_SORT_MENU;
    /// グループ表示の基準を選ぶポップアップを開く（#2570）。12 項目の基準はここへ載せる。
    IDM_VIEW_GROUP_MENU;
    /// 並べ替えの副キー（多段ソート、#1462）。「次に◯◯で並べ替え」は Ctrl+クリックと同じ操作
    /// （副キーへ追加 / 昇降の巡回 / 解除）。並べ替えポップアップのサブメニューに載る。既定キーは
    /// 割り当てない。
    IDM_VIEW_SORT_THEN_NAME;
    IDM_VIEW_SORT_THEN_SIZE;
    IDM_VIEW_SORT_THEN_MODIFIED;
    IDM_VIEW_SORT_THEN_CREATED;
    IDM_VIEW_SORT_THEN_TYPE;
    IDM_VIEW_SORT_THEN_DATE_TAKEN;
    IDM_VIEW_SORT_THEN_DIMENSIONS;
    IDM_VIEW_SORT_THEN_TITLE;
    IDM_VIEW_SORT_THEN_ARTIST;
    IDM_VIEW_SORT_THEN_ALBUM;
    IDM_VIEW_SORT_THEN_PAGES;
    /// 副キーを全て外す（#1462）。
    IDM_VIEW_SORT_CLEAR_SECONDARY;
    /// 詳細表示のグループ表示（#880）の基準。12 個（メタデータ 6 件は #2570）で排他のラジオ扱い。
    /// メニューバーには置かず `IDM_VIEW_GROUP_MENU` のポップアップに載せ、フォルダー単位で
    /// `ViewProperties.group_role`（#478 経路）へ永続化する。グループ内の並びは現在のソートの
    /// まま（グループ化はソート済みの表示順を安定に再分配する後段の射影）。
    IDM_VIEW_GROUP_NONE;
    IDM_VIEW_GROUP_NAME;
    IDM_VIEW_GROUP_TYPE;
    IDM_VIEW_GROUP_MODIFIED;
    /// 作成日時でグループ化する（#1500）。見出しのバケットは更新日時と同じ（今日/昨日/今週…）。
    IDM_VIEW_GROUP_CREATED;
    IDM_VIEW_GROUP_SIZE;
    IDM_VIEW_GROUP_DATE_TAKEN;
    IDM_VIEW_GROUP_DIMENSIONS;
    IDM_VIEW_GROUP_TITLE;
    IDM_VIEW_GROUP_ARTIST;
    IDM_VIEW_GROUP_ALBUM;
    IDM_VIEW_GROUP_PAGES;
    /// 隠しファイル（`FILE_ATTRIBUTE_HIDDEN`）の表示/非表示をトグルする（#835）。フォルダー単位で
    /// `ViewProperties.show_hidden`（#478 経路）へ永続化する。
    IDM_VIEW_SHOW_HIDDEN;
    /// サブフォルダー平坦化トグル（#1424）。現在フォルダー配下の全項目を 1 枚に合流させる
    /// `search://{現在フォルダー}?flatten=1` へ移動する／解除で元フォルダーへ戻る。
    IDM_VIEW_FLATTEN_SUBFOLDERS;
    /// 常時非表示パターン（#1457）の一時解除。セッション限りで保存しない。
    IDM_VIEW_SUSPEND_GLOBAL_HIDE;
    /// 即時フィルターのプリセット（#1356）を選ぶポップアップを開く。「今日」「今週」
    /// 「1 MB 以上」などの組み込み条件をトークンとして入力欄へ足す。既定キーは持たない
    /// （メニューとコマンドパレットから起動する）。
    IDM_FILTER_PRESET;
    /// 即時フィルターの照合語を保持へ移す／解除する（#1347）。保持中はフォルダーを移っても
    /// 同じ照合語が再構築のたびに再適用される。既定では表示だけに効く。設定
    /// `[filter] held_scopes_operations`（`IDM_FILTER_HOLD_SCOPE`）がオンならコピー / 移動と
    /// フォルダーサイズにも効く（#2229）。
    IDM_FILTER_HOLD;
    /// 保持フィルターの照合語を、フォルダーを選んだコピー/移動とフォルダーサイズの配下計算にも
    /// 効かせるかを切り替える（#2229）。既定オフ。
    IDM_FILTER_HOLD_SCOPE;
    /// 列ヘッダー右クリックの「表示する列」メニュー項目（#836）。詳細表示の各列の表示/非表示を
    /// トグルし、フォルダー単位で `ViewProperties.visible_columns`（#478 経路）へ永続化する。
    /// Name 列は必須のため無効項目（チェック済・トグル不可）として表示する。掲載するだけで
    /// コマンドを発火しないので、この id だけは分岐を持たない（`UNDISPATCHED_ON_PURPOSE`、#1197）。
    IDM_VIEW_COL_NAME;
    IDM_VIEW_COL_SIZE;
    IDM_VIEW_COL_TYPE;
    IDM_VIEW_COL_MODIFIED;
    /// 「作成日時」列（#1500）。既定非表示で、ここから出し入れする。
    IDM_VIEW_COL_CREATED;
    /// クラウド同期状態の「状態」列（#1105）。既定非表示で、ここから出し入れする。
    IDM_VIEW_COL_STATUS;
    /// `Zone.Identifier` の「ゾーン」列（#1373）。既定非表示で、ここから出し入れする。
    IDM_VIEW_COL_ZONE;
    /// ファイルタグの「タグ」列（#1317）。既定非表示で、ここから出し入れする。
    IDM_VIEW_COL_TAGS;
    /// 項目メタデータの列（#1385）。いずれも既定非表示で、ここから出し入れする。値は 6 列とも
    /// `RoleKind::Metadata` の 1 回の読み取りで揃う。
    IDM_VIEW_COL_DATE_TAKEN;
    IDM_VIEW_COL_DIMENSIONS;
    IDM_VIEW_COL_TITLE;
    IDM_VIEW_COL_ARTIST;
    IDM_VIEW_COL_ALBUM;
    IDM_VIEW_COL_PAGES;
    /// 右クリックした 1 列の幅を内容へ合わせる（オートフィット、#1499）。
    ///
    /// **どの列かはコマンド id では運ばない。** 対象列はメニューを開いた時点の座標から決まる
    /// ので、`WM_COMMAND` へ流すと押されるまでの間に可視カラムが変わったときに別の列を掴む
    /// （#1440）。ポップアップの payload に安定 ID を載せて閉じた直後に実行するため、この
    /// 2 つの id は `dispatch_commands!` の分岐を持たない（`UNDISPATCHED_ON_PURPOSE`、#1197）。
    IDM_VIEW_COL_AUTOFIT;
    /// 表示中の全列の幅を内容へ合わせる（オートフィット、#1499）。
    IDM_VIEW_COL_AUTOFIT_ALL;
    /// 現在フォルダーの表示設定を、その配下すべてのサブフォルダーへ再帰適用する（#485・
    /// Dolphin ApplyViewPropsJob 相当）。「表示」メニューとファイル一覧の右クリックから呼ぶ。
    IDM_VIEW_APPLY_VIEWPROPS;
    /// 現在フォルダーの個別ビュー設定（#478 の `folder_views` エントリ）を捨てて既定へ戻す
    /// （#1492）。戻る先はグローバル既定（`view_defaults`）で、エントリを消すだけなので
    /// 未設定のフォルダーと同じ解決経路になる。[`IDM_VIEW_APPLY_VIEWPROPS`] の逆向きの操作。
    IDM_VIEW_RESET_VIEWPROPS;
    /// プレビューペインの表示切替（#795、`F3`）。右ドッキングのプレビュー領域を ON/OFF する。
    /// かつては Quick Look ポップアップ（#40）という第 2 の表示先があったが、生成経路が共通で
    /// 差が器だけだったため #1531 でこちらへ一本化した。
    IDM_VIEW_PREVIEW;
    /// 詳細ペインの表示切替（#1507）。プレビューペインと同じ右ドックを、詳細（メタデータ）
    /// タブで開く／閉じる。既に詳細タブを映していれば閉じ、プレビュータブを映していれば
    /// 詳細タブへ切り替える。既定キーは配らない。
    IDM_VIEW_INFO_PANE;
    /// サイドペインをフローティングの別窓で表示する／右ドックへ戻す（#1443）。閉じていれば
    /// 別窓で開く。既定キーは配らない。
    IDM_VIEW_PREVIEW_WINDOW;
    /// 別窓を常に最前面にするかの切替（#1443）。既定キーは配らない。
    IDM_VIEW_PREVIEW_WINDOW_TOPMOST;
    /// サイドペインのタブを［詳細｜プレビュー］で入れ替える（#2611）。開閉はしない（閉じて
    /// いれば何もしない）。既定キーは配らない。
    IDM_VIEW_SWITCH_SIDE_PANE_TAB;
    /// プレビュー中のテキストを別の文字コードで読み直す（#1361）。押すと候補のポップアップが
    /// 開き、選んだ文字コードで**読み直さずに**復号し直す（生バイト列を保持しているため）。
    /// 指定はそのファイルを表示しているあいだだけ有効で、選択が動けば自動判別へ戻る。
    IDM_PREVIEW_ENCODING;
    /// プレビュー本文の続きを読み込む（#2002）。既定では先頭 256KiB しか読まない（本文を
    /// EDIT へ載せる費用が UI スレッドで約 93 ms/MiB あり、選択が動くたびに払うため）ので、
    /// 続きが要るときだけ利用者がここから 8MiB まで読み直す。
    IDM_PREVIEW_LOAD_FULL;
    /// 除外パターン（#1471）で自動読み込みを止めたファイルを、利用者の指示で読み込む。
    /// 止めたのは「選んだだけで読む」ことであって、読むこと自体ではない。
    IDM_PREVIEW_LOAD_EXCLUDED;
    /// プレビュー中の画像を反時計回りへ 90 度回す（#1488）。回すのは**表示だけ**で、
    /// ファイルの中身は書き換えない。選択が動けば元の向きへ戻る。
    IDM_PREVIEW_ROTATE_LEFT;
    /// プレビュー中の画像を時計回りへ 90 度回す（#1488）。
    IDM_PREVIEW_ROTATE_RIGHT;
    /// プレビュー中の画像を左右反転する（#1488）。
    IDM_PREVIEW_FLIP_HORIZONTAL;
    /// プレビュー中の画像を上下反転する（#1488）。
    IDM_PREVIEW_FLIP_VERTICAL;
    /// プレビュー中の画像を等倍（100%）で表示する（#1488）。トグルではないので、すでに
    /// 等倍なら何も起きない（ダブルクリックの フィット⇄等倍 とは別の操作）。
    IDM_PREVIEW_ZOOM_ACTUAL;
    /// プレビュー中の画像を枠へ収まるフィット表示へ戻す（#1488）。
    IDM_PREVIEW_ZOOM_FIT;
    /// プレビュー中の画像を、**見えている向きのまま**クリップボードへコピーする（#1488）。
    IDM_PREVIEW_COPY_IMAGE;
    /// プレビュー本文の選択範囲——矩形（#2003）か線形——をクリップボードへコピーする。
    IDM_PREVIEW_COPY_TEXT;
    /// プレビューを次のファイルへ送る（#1408）。実体は一覧のカーソル移動で、プレビューは
    /// カーソルに追随して切り替わる。ディレクトリと `..` は飛ばし、ファイルだけを対象にする。
    IDM_PREVIEW_NEXT;
    /// プレビューを前のファイルへ戻す（#1408）。`IDM_PREVIEW_NEXT` の逆向き。
    IDM_PREVIEW_PREV;
    /// プレビューのスライドショーの開始 / 停止（#2015）。一定間隔で `IDM_PREVIEW_NEXT` と同じ
    /// 送りをタイマーから起こす。
    IDM_PREVIEW_SLIDESHOW;
    /// アーカイブのファイル名を別のコードページで読み直す（#1502）。押すと候補のポップアップが
    /// 開き、選んだコードページを**その書庫だけ**に効かせる。指定は一覧（閲覧）と展開の双方へ
    /// 同時に効き（#1283 の不変条件）、セッション限りで設定ファイルには残らない。
    IDM_ARCHIVE_ENCODING;
    /// 書庫のパスワードを利用者が明示的に預ける（#2177）。中身だけ暗号化した書庫は一覧が通るので
    /// 鍵を尋ねる合流点に届かず、rar は展開対象外なので展開ジョブのプロンプトも無い。押すと同じ
    /// パスワードダイアログが開き、`ArchivePassword` へ預けてプレビューを描き直す。セッション限り。
    IDM_ARCHIVE_PASSWORD;
    /// 親フォルダーへ移動（#677）。コマンドバーの「上へ」とコマンドパレットから呼ぶ。
    /// メニューバーには載せない（Backspace と重複するため）。
    IDM_NAV_UP;
    /// Omnibar 検索モード起動（#649）。メニューバーには載せず、コマンドパレット（#42）から呼ぶ。
    IDM_OMNIBAR_SEARCH;
    /// 保存したフィルターを選んで検索する（#1451）。メニューバーには載せず、コマンドパレットから
    /// 呼ぶ。開くポップアップは
    /// [`saved_filter_menu`](crate::presentation::windows::window_state::saved_filter_menu)。
    IDM_SEARCH_SAVED_FILTER;
    IDM_SETTINGS_OPEN;
    /// 設定一式をアーカイブへ書き出す（#1504）。設定ダイアログの「書き出しと読み込み」
    /// パネルと同じ流れを、メニュー / コマンドパレット / キー割当から直接呼ぶ。
    IDM_SETTINGS_EXPORT;
    /// 設定一式をアーカイブから読み込む（#1504）。置き換える前に確認を取る。
    IDM_SETTINGS_IMPORT;
    IDM_NET_M365_LOGIN;
    IDM_NET_M365_LOGOUT;
    IDM_NET_ODP_LOGIN;
    IDM_NET_ODP_LOGOUT;
    IDM_NET_SMB_CONNECT;
    IDM_NET_SMB_CONNECTIONS;
    IDM_NET_SFTP_CONNECT;
    IDM_NET_FTP_CONNECT;
    /// WebDAV 接続（#870）。
    IDM_NET_WEBDAV_CONNECT;
    /// S3 / S3 互換ストレージ接続（#407）。
    IDM_NET_S3_CONNECT;
    /// Seafile 接続（#2537）。
    IDM_NET_SEAFILE_CONNECT;
    /// MEGA 接続（#2536）。
    IDM_NET_MEGA_CONNECT;
    /// SFTP / FTP / WebDAV / S3 の接続管理（一覧・新規・編集・切断・削除、#1329）。
    IDM_NET_CONNECTIONS;
    IDM_NET_GD_LOGIN;
    IDM_NET_GD_LOGOUT;
    IDM_CLOUD_MANAGE;
    IDM_NET_DROPBOX_LOGIN;
    IDM_NET_DROPBOX_LOGOUT;
    IDM_NET_BOX_LOGIN;
    IDM_NET_BOX_LOGOUT;
    IDM_NET_PCLOUD_LOGIN;
    IDM_NET_PCLOUD_LOGOUT;
    IDM_HELP_ABOUT;
    /// キーボードショートカット一覧（チートシート）を開く（#906、`F1`）。一覧は束縛テーブル
    /// [`BINDINGS`](crate::presentation::keyboard::binding::BINDINGS) と
    /// [`command_registry`](crate::presentation::command_registry) の `category` から
    /// 組み立てるため、キー割当を変えても手で追随する必要がない。
    IDM_HELP_SHORTCUTS;

    // Context Menu Specific IDs
    IDM_FILE_PROPERTIES;
    IDM_EDIT_CUT;
    IDM_EDIT_RESTORE;

    // ===== ごみ箱（#1326）=====
    //
    // [`IDM_EDIT_RESTORE`] はごみ箱を開いているときにしか意味を持たないが、そこへ辿り着く
    // 導線がツリーのごみ箱ノードしか無く、ツリーを隠すと到達できなかった。以下の 3 つで
    // 「開く → 戻す／空にする」をメニューとコマンドパレットからも通す。
    /// アクティブペインでごみ箱を開く。既定のキー割当は持たない（#1381）。
    IDM_GO_RECYCLE_BIN;
    /// アクティブペインで仮想ごみ箱（#1434）の退避フォルダーを開く。キー割当は持たない。
    IDM_GO_VIRTUAL_TRASH;
    /// ごみ箱の全項目を元の場所へ戻す。ごみ箱を開いているときだけ有効。
    IDM_EDIT_RESTORE_ALL;
    /// ごみ箱を空にする（恒久削除）。確認は OS のダイアログに任せる。
    IDM_EDIT_EMPTY_RECYCLE_BIN;

    // ===== キーボードアクション用コマンド ID（#878）=====
    //
    // 従来キーボードの match で直接コントローラーを呼んでいたアクションへ Command ID を付与し、
    // chord→Command ID 束縛テーブル（[`keyboard::binding`](crate::presentation::keyboard::binding)）
    // と `WM_COMMAND` ディスパッチへ合流させる。

    // -- list ファイル操作 --
    /// `N`: 空ファイルを新規作成。
    IDM_FILE_NEW;
    /// `E`: カーソル行のファイルをエディターで開く（#1886 / #1490）。開くアプリは
    /// 設定 `[editor] command` の指定があればそれ、無ければ関連付けの `edit` 動詞。
    /// `[editor] multiple` を設定した利用者だけがチェック済みの複数選択に到達する。
    IDM_FILE_EDIT;
    /// `I`: リスト選択項目のシェルのプロパティシート（コマンド名 `information`）。
    /// `A`=[`IDM_FILE_PROPERTIES`]（`attributes`）の属性変更ダイアログとは別動作（#1528）。
    IDM_FILE_INFO;
    /// `B`: 選択ファイルを複製。
    IDM_FILE_DUPLICATE;
    /// `X`: 選択ファイルを実行。
    IDM_FILE_EXECUTE;
    /// `V`: 選択ファイルを**設定に登録したビューアーアプリ**で開く（#855）。関連付けの既定アプリ
    /// （`X`=[`IDM_FILE_EXECUTE`]）とも edit 動詞（`E`=[`IDM_FILE_EDIT`]）とも独立した
    /// 閲覧専用アプリの枠。未登録・ディレクトリ・非ローカルではトーストで知らせて起動しない。
    IDM_FILE_VIEW;
    /// `P`: 選択項目を圧縮（アーカイブ作成）。
    IDM_FILE_COMPRESS;
    /// `U`: 選択アーカイブを展開。
    IDM_FILE_EXTRACT;
    /// 選択ファイルを指定サイズのパートへ分割（#868）。既定のキー割当は持たない。
    IDM_FILE_SPLIT;
    /// 選択した連番の先頭（`.001`）から元のファイルを結合（#868）。既定のキー割当は持たない。
    IDM_FILE_JOIN;
    /// `T`: 選択項目のタイムスタンプを更新。
    IDM_FILE_TIMESTAMP;
    /// 選択項目の `Zone.Identifier`（Mark of the Web）を一括削除する（#1373）。
    /// 既定のキー割当は持たない。フォルダーは配下を再帰。
    IDM_FILE_UNBLOCK;
    /// `^`（CARET）: カレントフォルダーをピン留めにトグル（#657）。`Q`=登録フォルダーと対。
    /// リスト選択項目の [`IDM_TOGGLE_PINNED_ITEM`] とは別（カレント自身が対象）。
    IDM_PIN_FOLDER;
    /// `Shift+C`: 選択項目を登録フォルダーへコピー転送。
    IDM_TRANSFER_REGISTERED_COPY;
    /// `Shift+M`: 選択項目を登録フォルダーへ移動転送。
    IDM_TRANSFER_REGISTERED_MOVE;
    /// 選択項目を登録フォルダーの階層メニュー（カスケード宛先メニュー, #1359）で選んだ
    /// フォルダーへコピー転送。既定キーなし（パレット・`[keybindings]` の名前指定・
    /// 登録フォルダーダイアログの［階層から選ぶ…］から）。
    IDM_TRANSFER_CASCADE_COPY;
    /// [`IDM_TRANSFER_CASCADE_COPY`] の移動版（#1359）。
    IDM_TRANSFER_CASCADE_MOVE;

    // -- ツリーフォーカス版（同キーだが list と別動作）--
    /// ツリー `I`: ツリー選択パスのシェルのプロパティシート（コマンド名 `folder-information`）。
    /// list `I`=[`IDM_FILE_INFO`] とは別経路（パス指定）。
    IDM_TREE_INFO;
    /// ツリー `A`: ツリー選択パスの属性（コマンド名 `folder-attributes`）。
    /// list `A`=[`IDM_FILE_PROPERTIES`] とは別経路（パス指定）。
    IDM_TREE_ATTRIBUTES;
    /// ツリー `T`: ツリー選択パスのタイムスタンプ更新（現状は未実装の予約 no-op）。
    IDM_TREE_TIMESTAMP;

    // -- 表示モード / Omnibar --
    /// `1`: 単一ペイン表示へ。
    IDM_VIEW_SINGLE_PANE;
    /// `2`: 2 ペイン表示へ。
    IDM_VIEW_DUAL_PANE;
    /// `4`: アドレスバー（Omnibar）編集モードへフォーカス（#676）。
    IDM_OMNIBAR_EDIT;

    // -- 選択 / ナビゲーション --
    /// `Space`: フォーカス項目の選択トグル＋次項目へ移動。
    IDM_SELECT_TOGGLE;
    /// `Home`: 全選択トグル（全選択 ⇄ 全解除）。常時全選択の [`IDM_EDIT_SELECT_ALL`] とは別。
    IDM_SELECT_ALL_TOGGLE;
    /// `Ctrl+Home`: フォーカス項目を先頭へ移す（#1390）。ツリーにフォーカスがあれば
    /// ルート側の先頭ノードへ、それ以外は一覧の先頭行へ。範囲選択はしない。
    IDM_CURSOR_FIRST;
    /// `Ctrl+End`: フォーカス項目を末尾へ移す（#1390）。[`IDM_CURSOR_FIRST`] の逆方向。
    IDM_CURSOR_LAST;
    /// `Ctrl+Shift+Home`: フォーカス項目を先頭まで範囲選択で移す（#1390）。
    /// [`IDM_CURSOR_FIRST`] のマーク連動版（#1423）。ツリーは単独選択のため範囲選択を無視する。
    IDM_EXTEND_TO_FIRST;
    /// `Ctrl+Shift+End`: フォーカス項目を末尾まで範囲選択で移す（#1390）。
    /// [`IDM_EXTEND_TO_FIRST`] の逆方向。
    IDM_EXTEND_TO_LAST;
    /// 直前に確定したパターンでマークをトグルする（#860）。該当行が全てマーク済みなら解除、
    /// そうでなければ付与。パターン未確定なら no-op。既定キーは持たない——#1525 で `End` を
    /// 手放し、ItemListView 既定の末尾移動へ戻した（メニューとコマンドパレットから起動する）。
    IDM_MARK_PATTERN_TOGGLE;
    /// 名前付きプリセットのポップアップから選んでマークする（#1487）。登録は設定ダイアログの
    /// 「一般 > パターンマーク」。既定キーは持たない（メニューとコマンドパレットから起動する）。
    IDM_MARK_PATTERN_PRESET;
    /// `L`: 移動先ダイアログ（Goto）を開く。
    IDM_NAV_GOTO;
    /// `\`（BACKSLASH）: カレントドライブのルートへ移動。
    IDM_NAV_ROOT;

    // -- タブ操作（Ctrl 併用）--
    /// `Ctrl+Insert`: カレントパスを新規タブで開く。
    IDM_TAB_NEW;
    /// `Ctrl+F4`: アクティブタブを閉じる。
    IDM_TAB_CLOSE;
    /// `Ctrl+PageUp`: 前のタブへ。
    IDM_TAB_PREV;
    /// `Ctrl+PageDown`: 次のタブへ。
    IDM_TAB_NEXT;
    /// カーソル位置のフォルダーを**バックグラウンドの**新規タブで開く（#1418）。中クリック・
    /// 右クリックメニューと同じ [`tab_ops::open_path_in_background_tab`] へ合流する。
    /// 対象はフォーカスのある側（ツリーなら選択ノード、それ以外は一覧のフォーカス行）。
    ///
    /// [`tab_ops::open_path_in_background_tab`]:
    ///     crate::presentation::keyboard::tab_ops::open_path_in_background_tab
    IDM_TAB_OPEN_IN_NEW_TAB;

    // -- タブ操作の拡充（#1428）--
    //
    // どれも既定キーを持たない。`Ctrl`+英字はインクリメンタルサーチの恒久予約帯で、
    // `Ctrl+1`〜`Ctrl+3` は修飾フォールバックで表示モード切替（単一 / 2 ペイン / ツリー）が
    // 既に動いている（`ctrl_fallback_preserves_non_alpha_commands` が固定している旧 dispatch
    // 互換）。空いている `Ctrl+4`〜`Ctrl+9` だけを配ると番号と桁がずれるので、#1379 の
    // 「空いていても配らない」に従って全てコマンドパレットと `[keybindings]` へ委ねる。

    /// アクティブタブと同じ場所を新規タブで開いて切り替える（#1428）。
    ///
    /// [`IDM_TAB_NEW`] との違いは**設定「新規タブで開く場所」（#1261）を見ない**こと。
    /// あちらはホーム設定なら `home://` を開くため、複製にならない。
    IDM_TAB_DUPLICATE;
    /// アクティブタブをもう一方のペインへ移動する（#1417）。コマンド自体は単一ペインで
    /// 淡色（`is_dual_pane`）。元ペインが 1 枚だけのときはここでは絞らず、実行側が
    /// `toast-tab-move-last` で説明する。右クリックメニュー（`TAB_MENU_ITEMS`）側の淡色化は
    /// 両方の条件を持つ [`tab_ops::transfer_availability`] を使う。
    ///
    /// [`tab_ops::transfer_availability`]:
    ///     crate::presentation::keyboard::tab_ops::transfer_availability
    IDM_TAB_MOVE_TO_OTHER_PANE;
    /// アクティブタブをもう一方のペインへ複製する（#1417）。コマンド自体は単一ペインで
    /// 淡色（`is_dual_pane`）。右クリックメニュー側の淡色化は
    /// [`tab_ops::transfer_availability`] を使う（複製に元ペインの枚数条件は無い）。
    IDM_TAB_COPY_TO_OTHER_PANE;
    /// アクティブタブ以外をすべて閉じる（#1428）。
    IDM_TAB_CLOSE_OTHERS;
    /// アクティブタブより左のタブをすべて閉じる（#1428）。
    IDM_TAB_CLOSE_LEFT;
    /// アクティブタブより右のタブをすべて閉じる（#1428）。
    IDM_TAB_CLOSE_RIGHT;
    /// 直近に閉じたタブを開き直す（#1343）。履歴（`PaneManager::closed_tabs`）が空なら何もしない。
    IDM_TAB_REOPEN_CLOSED;
    /// タブ一覧を Omnibar に開く（#1392）。開いているタブと閉じたタブを絞り込んで選び、
    /// 切り替える／開き直す。
    IDM_TAB_LIST;
    /// アクティブタブを 1 つ左へ動かす（#1428）。ドラッグ並べ替え（#901）のキーボード版で、
    /// 端では何もしない（巡回しない）。
    IDM_TAB_MOVE_LEFT;
    /// アクティブタブを 1 つ右へ動かす（#1428）。
    IDM_TAB_MOVE_RIGHT;
    /// 1 番目のタブへ切り替える（#1428）。存在しなければ何もしない。
    IDM_TAB_SELECT_1;
    /// 2 番目のタブへ切り替える（#1428）。
    IDM_TAB_SELECT_2;
    /// 3 番目のタブへ切り替える（#1428）。
    IDM_TAB_SELECT_3;
    /// 4 番目のタブへ切り替える（#1428）。
    IDM_TAB_SELECT_4;
    /// 5 番目のタブへ切り替える（#1428）。
    IDM_TAB_SELECT_5;
    /// 6 番目のタブへ切り替える（#1428）。
    IDM_TAB_SELECT_6;
    /// 7 番目のタブへ切り替える（#1428）。
    IDM_TAB_SELECT_7;
    /// 8 番目のタブへ切り替える（#1428）。
    IDM_TAB_SELECT_8;
    /// 最後のタブへ切り替える（#1428）。タブ枚数に依らず末尾を指す。
    IDM_TAB_SELECT_LAST;
    /// アクティブタブのロックをトグルする（#1395）。既定キーは持たない
    /// （コマンドパレット・`[keybindings]`・タブの右クリックメニューから起動する。メニューバーには
    /// 載らない）。
    IDM_TAB_TOGGLE_LOCK;
    /// 今の両ペインのタブ構成を名前付きで保存する（#1396）。既定キーは持たない
    /// （コマンドパレット・タブの右クリックメニューから起動する。メニューバーには載らない、
    /// `IDM_TAB_*` の方針は #1734 のまま）。
    IDM_TAB_SET_SAVE;
    /// 保存したタブセットを選んで**置き換える**（#1396）。
    IDM_TAB_SET_OPEN;
    /// 保存したタブセットを選んで**追記する**（#1396）。
    IDM_TAB_SET_APPEND;
    /// 保存したタブセットを選んで削除する（#1396）。
    IDM_TAB_SET_DELETE;
    /// アクティブタブのカスタム名を変更する（#1437）。既定キーは持たない
    /// （コマンドパレット・タブの右クリックメニューから起動する。メニューバーには載らない、
    /// `IDM_TAB_*` の方針は #1734 のまま）。実行はモーダル投函経由
    /// （[`ModalDialogKind::TabRename`] を post して開く、#1940）。
    ///
    /// [`ModalDialogKind::TabRename`]:
    ///     crate::presentation::windows::main_window::app_message::ModalDialogKind::TabRename
    IDM_TAB_RENAME;
    /// タブの色帯を外す（#1437）。タブの右クリックメニュー専用（`TabMenuCommand` 配送。
    /// パレット・メニューバーには載らない）。
    IDM_TAB_COLOR_NONE;
    /// タブの色帯を赤にする（#1437）。タブの右クリックメニュー専用。
    IDM_TAB_COLOR_RED;
    /// タブの色帯を橙にする（#1437）。タブの右クリックメニュー専用。
    IDM_TAB_COLOR_ORANGE;
    /// タブの色帯を黄にする（#1437）。タブの右クリックメニュー専用。
    IDM_TAB_COLOR_YELLOW;
    /// タブの色帯を緑にする（#1437）。タブの右クリックメニュー専用。
    IDM_TAB_COLOR_GREEN;
    /// タブの色帯を青にする（#1437）。タブの右クリックメニュー専用。
    IDM_TAB_COLOR_BLUE;
    /// タブの色帯を紫にする（#1437）。タブの右クリックメニュー専用。
    IDM_TAB_COLOR_PURPLE;
    /// タブの色帯を灰にする（#1437）。タブの右クリックメニュー専用。
    IDM_TAB_COLOR_GRAY;

    /// 選択項目の一括リネームダイアログを開く（#935、親 #43）。単一/複数で分岐する
    /// [`IDM_EDIT_RENAME`]（`R`）とは別に、メニュー・コマンドパレットから常に
    /// 一括リネームを開くための明示コマンド。
    IDM_BATCH_RENAME;

    /// フォーカス行をリストビュー内でその場編集する（#899、`F2`）。ダイアログを開く
    /// [`IDM_EDIT_RENAME`]（`R`・メニュー）とは入口が別で、確定後の改名ジョブ投入と Undo 登録は
    /// 同じ経路へ合流する。インラインで開始できない場合（ツリー・複数選択・`..`）はそのまま
    /// [`IDM_EDIT_RENAME`] と同じ動作へフォールバックする。
    IDM_EDIT_RENAME_INLINE;

    /// 選択ローカルファイルを Windows クリップボードへコピーする（#872）。既存の
    /// [`IDM_EDIT_COPY`]（`C`＝ペイン間転送）とは別動作で、`OleSetClipboard` に載せて
    /// Explorer など他アプリへ渡す。ローカル FS 限定。
    IDM_CLIPBOARD_COPY;
    /// 選択ローカルファイルを Windows クリップボードへ切り取る（#872）。コピーに加えて
    /// `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` を付与し、貼り付け側に移動を指示する。
    /// 既存の [`IDM_EDIT_CUT`]（`M`＝ペイン間転送）とは別動作。ローカル FS 限定。
    IDM_CLIPBOARD_CUT;
    /// Windows クリップボードのファイルをアクティブペインのカレントへ貼り付ける（#873）。
    /// `CFSTR_PREFERREDDROPEFFECT` に従ってコピー／移動を決め、外部ドロップ（#588）と同じ
    /// 転送経路へ流す。クリップボードに `CF_HDROP` があるときだけ有効。
    IDM_CLIPBOARD_PASTE;
    /// Windows クリップボードのファイルを、一覧で選んでいる**サブフォルダーの中へ**貼り付ける
    /// （#1501）。[`IDM_CLIPBOARD_PASTE`] との違いは宛先だけで、そこから先の 3 経路・可否判定・
    /// 転送・move の完了申告はすべて同じ実装を通る。対象は一覧の選択がちょうど 1 件の
    /// フォルダーのときだけで、ツリーにフォーカスがあるときは働かない。
    IDM_PASTE_INTO_FOLDER;
    /// NextFiler 自身のクリップボード履歴（#1433）から世代を選び、クリップボードへ載せ直して
    /// アクティブペインのカレントへ貼り付ける。一覧ポップアップは投函して開く。
    IDM_CLIPBOARD_PASTE_HISTORY;

    /// 選択項目のフルパスをテキストとしてクリップボードへコピーする（#863）。ファイルの実体を
    /// 載せる [`IDM_CLIPBOARD_COPY`] とは別で、載せるのは文字列（`CF_UNICODETEXT`）のみ。
    IDM_COPY_PATH;
    /// 選択項目の名前（拡張子込み）だけをテキストとしてクリップボードへコピーする（#863）。
    IDM_COPY_NAME;
    /// 選択項目が属するフォルダーのパスをテキストとしてクリップボードへコピーする（#863）。
    /// 既定のキー割当は持たず、コンテキストメニュー / メニューバー / コマンドパレットから実行する。
    IDM_COPY_PARENT_PATH;

    // ---- フルパスのコピーの書式違い（#1413）----
    //
    // 対象は [`IDM_COPY_PATH`] と同じ（選択項目のフルパス）で、綴りだけが違う。掲載は
    // コンテキストメニューの「パスのコピー」サブメニュー / コマンドパレット / `[keybindings]` で、
    // **メニューバーの「編集」には載せない**（3 件の帯が 8 件になり縦に伸びる）。
    // 区切りの入れ替え・`\\?\`・8.3 はローカル / UNC パスにしか意味が無いため、クラウドや
    // アーカイブの項目では基底表現のまま出る（`clipboard::path_text::PathFormat`）。

    /// 選択項目のフルパスを二重引用符で囲んでコピーする（#1413）。
    IDM_COPY_PATH_QUOTED;
    /// 選択項目のフルパスを区切りをフォワードスラッシュに替えてコピーする（#1413）。
    IDM_COPY_PATH_FORWARD_SLASH;
    /// 選択項目のフルパスを区切りを二重バックスラッシュに替えてコピーする（#1413）。
    /// ソースコード / JSON への埋め込み用。
    IDM_COPY_PATH_DOUBLE_BACKSLASH;
    /// 選択項目のフルパスを extended-length 形式（`\\?\…`）でコピーする（#1413）。
    IDM_COPY_PATH_EXTENDED;
    /// 選択項目のフルパスを 8.3 短縮形式でコピーする（#1413）。短縮名を引けなかった項目は
    /// 元のパスのまま出し、件数をトーストで知らせる。
    IDM_COPY_PATH_SHORT;
    /// 配下のフォルダーだけを相対パスの複数行テキストでコピーする（#1365）。別の場所の
    /// ［新規フォルダー作成］へ貼り付けると階層ごと作られる（フォルダー構成のテンプレート複製）。
    IDM_COPY_DIR_TREE;

    /// `O`: 逆ペインをアクティブペインのパスへ合わせる（#869）。2 ペイン表示時のみ有効で、
    /// 遷移は通常のナビゲーション（履歴に積む）として行い、フォーカスとアクティブペインは動かさない。
    IDM_PANE_SYNC_TO_OTHER;
    /// `Shift+O`: アクティブペインを逆ペインのパスへ合わせる（#869）。
    /// [`IDM_PANE_SYNC_TO_OTHER`] の逆方向。
    IDM_PANE_SYNC_FROM_OTHER;
    /// 左右ペインの表示内容を交換する（#1393、Total Commander の `cm_Exchange` 相当）。
    /// 合わせるだけの [`IDM_PANE_SYNC_TO_OTHER`] / [`IDM_PANE_SYNC_FROM_OTHER`] と違い、
    /// 2 ペインが**互いのパスへ**移動する。既定キーは持たない。
    IDM_PANE_SWAP;
    /// カーソル位置のフォルダー（ツリーにフォーカスがあれば選択ノード）を**もう一方のペイン**で
    /// 開く（#1496）。現在地を写す [`IDM_PANE_SYNC_TO_OTHER`] と違い、**現在地を保ったまま
    /// 選んだ場所だけを逆ペインへ送る**。単一ペイン表示なら 2 ペインにしてから開く。
    /// 既定キーは持たない（一覧 / ツリーの右クリックとパレットから起動する）。
    IDM_PANE_OPEN_IN_OTHER;
    /// `F6`: 反対側のペインへフォーカスを移す（#1404）。パスは動かさず、`Tab` 巡回の帯・
    /// ツリー・プレビューを経由せずペイン間だけを往復する。単一ペイン表示ではトーストで
    /// 何もしない。
    IDM_PANE_FOCUS_OTHER;
    /// 左＝ペイン 0 へフォーカスを移す（#1404）。ペイン 0 は単一ペイン表示でも常に在るので、
    /// 単一ペインでも効く。既定キー無し。
    IDM_PANE_FOCUS_LEFT;
    /// 右＝ペイン 1 へフォーカスを移す（#1404）。単一ペイン表示ではペイン 1 が無いため
    /// トーストで何もしない。既定キー無し。
    IDM_PANE_FOCUS_RIGHT;

    /// `G`: パターン一括マーク（#860）。Omnibar のマークモードを起動し、確定した
    /// ワイルドカードパターンに該当する行をまとめてマークする。既存のマークは保持する。
    IDM_MARK_PATTERN;
    /// `Shift+Home`: マーク反転（#860）。`..` を除く全行のマークを各々反転する。
    /// 全マークトグルの [`IDM_SELECT_ALL_TOGGLE`]（`Home`）と対になる。
    IDM_MARK_INVERT;
    /// マーク復元（#1394）。直前のファイル操作の実行前にマークしていた行を、同じ場所に
    /// 表示中のときだけ復元する。既定キーは持たない（#1379 原則1「空いているからといって
    /// 配らない」）。
    IDM_MARK_RESTORE;
    /// カーソル以降をマーク（#1346）。表示中の行のうちカーソル行から末尾まで（`..` を除く）
    /// を加算でマークする。既存のマークは保持する。フィルターで隠れた行はマークしない。
    /// 実行後は範囲マークの起点をカーソル行へ移す。既定キーは持たない。編集メニューは英字 26 字を使い切っているため数字を割る
    /// （`menu-s3-connect` と同じ扱い）。
    IDM_MARK_TO_END;
    /// カーソル以前をマーク（#1346）。[`IDM_MARK_TO_END`] と逆方向で、表示中の行のうち先頭
    /// からカーソル行までを加算でマークし、範囲マークの起点をカーソル行へ移す。既定キーは持たない。
    IDM_MARK_TO_START;
    /// 直前のマーク位置からの範囲マーク（#1346）。直前にマークした行からカーソル行までを
    /// 加算でマークし、実行後は起点をカーソル行へ更新する。起点が無い・フィルターで
    /// 隠れているときは何もせず `toast-mark-range-no-anchor` を出す。既定キーは持たない。
    IDM_MARK_RANGE_FROM_LAST;
    /// 同じ拡張子をマーク（#1459 M2、Directory Opus の Select SIMILAR 相当）。カーソル行と
    /// 同じ種別（ファイル/フォルダー）かつ同じ拡張子の表示中の行を加算でマークする。拡張子なし
    /// 同士も同じ扱い。カーソルが無い・`..` のときはトースト `toast-mark-similar-no-cursor` を
    /// 出す。既定キーは持たない。
    IDM_MARK_SAME_EXTENSION;
    /// 同じベース名をマーク（#1459 M2、Directory Opus の Select SIMILARBASE 相当）。カーソル行と
    /// 同じベース名（`Path::file_stem`）の表示中の行を、種別を問わず加算でマークする。カーソルが
    /// 無い・`..` のときはトースト `toast-mark-similar-no-cursor` を出す。既定キーは持たない。
    IDM_MARK_SAME_BASENAME;
    /// マークを逆ペインへ写す（#1459 M3、Directory Opus の Select SOURCETODEST 相当）。
    /// アクティブペインのマークの**名前**を、逆ペインの同名の表示中の行へ加算でマークする。
    /// 名前の同一性は両ペインの FS の厳しい方に従う。2 ペイン未満・どちらかが実フォルダーで
    /// ない一覧・マークが 0 件のときは何もせず断りのトーストを出す。既定キーは持たない。
    IDM_MARK_COPY_TO_OTHER;
    /// 逆ペインのマークを写す（#1459 M3、Directory Opus の Select DESTTOSOURCE 相当）。
    /// [`IDM_MARK_COPY_TO_OTHER`] と逆方向。既定キーは持たない。
    IDM_MARK_COPY_FROM_OTHER;
    /// フォルダー比較マーク（#861）。逆ペインと突き合わせ、条件ダイアログで選んだ差分
    /// （欠落 / 新しい / サイズ相違）に該当する行をまとめてマークする。既存のマークは保持する。
    /// 2 ペイン表示時のみ有効。既定キーは持たない（#1525 で `W` を手放した）。
    IDM_COMPARE_MARK;
    /// フォルダーの同期（#940）。アクティブペインから逆ペインへ、差分をプレビューしてから
    /// 転送する（ミラー / 更新）。既定キーは持たない（メニューとコマンドパレットから起動）。
    /// 2 ペイン表示時のみ有効。
    IDM_FOLDER_SYNC;
    /// 空フォルダーの検索（#941）。現在フォルダー配下を再帰走査し、実質空のフォルダーを
    /// `search://{現在フォルダー}?empty=folders` の検索結果として列挙する。結果は実体パスを
    /// 持つため、そのまま複数選択して削除（ゴミ箱・Undo 可）できる。既定キーは持たない
    /// （メニューとコマンドパレットから起動）。
    IDM_TOOLS_FIND_EMPTY_FOLDERS;

    /// ナビゲーション履歴を一つ戻る（#900）。マウスの戻るボタン（`XBUTTON1`）とコマンド
    /// パレットから呼ぶ。既定のキー割当は持たない（`Chord` が `Alt` 修飾を持たないため。#1037）。
    IDM_NAV_BACK;
    /// ナビゲーション履歴を一つ進む（#900）。マウスの進むボタン（`XBUTTON2`）とコマンド
    /// パレットから呼ぶ。[`IDM_NAV_BACK`] と対。
    IDM_NAV_FORWARD;
    /// ナビゲーション履歴の一覧ポップアップ（#1389）。`Alt+↓` とコマンドパレットから開き、
    /// 選んだ地点へ `NavKind::Jump` で移動する。
    IDM_NAV_HISTORY_LIST;
    /// 場所へ移動（#1425）を Omnibar に開く。登録フォルダー・ピン留め・ドライブ・定番フォルダー・
    /// 訪問履歴を 1 つの候補一覧に合流させて絞り込み、選んだ場所へ移動する。既定キーは無い。
    IDM_NAV_GO_TO_PLACE;

    /// `Ctrl+←`: 一つ前の有効ドライブのルートへ移動する（#1491、あふw の `Ctrl+←` 相当）。
    /// 対象は [`FileSystem::list_drives`](crate::domain::file_system::FileSystem::list_drives)
    /// が返す一覧＝ドライブバーに並ぶのと同じ集合で、端は巡回する。
    IDM_NAV_PREV_DRIVE;
    /// `Ctrl+→`: 一つ次の有効ドライブのルートへ移動する（#1491）。[`IDM_NAV_PREV_DRIVE`] と対。
    IDM_NAV_NEXT_DRIVE;

    /// 選択項目を指すショートカット（`.lnk`）をカレントフォルダーへ作成する（#882）。
    /// Ctrl+Shift ドロップ（#590）と同じ生成経路・同じ命名規則（`<元名> - ショートカット.lnk`、
    /// 衝突時は連番）で、宛先だけが「アクティブペインのカレント」に固定される。ローカル FS 限定。
    IDM_FILE_CREATE_SHORTCUT;

    /// ファイル一括作成（#2678）。種類（空ファイルか ShellNew テンプレート）・連番の書式・件数を
    /// ダイアログで指定し、カレントフォルダーへまとめて作る。ローカルの物理フォルダー限定
    /// （テンプレートからの新規作成 #884 と同じ）。既定キーは持たない。
    IDM_FILE_BULK_CREATE;

    /// カレントフォルダーを作業ディレクトリにしてターミナルを開く（#877）。起動先は
    /// Windows Terminal → `pwsh` → `powershell` の順にフォールバックする。対象は選択項目では
    /// なく**カレントフォルダー**なので、`..` にカーソルがあっても関係しない。ローカル FS 限定
    /// （UNC 共有を含む）。既定キーは持たない（メニュー・コマンドパレット・コンテキストメニュー
    /// から起動）。
    IDM_TOOLS_OPEN_TERMINAL;

    /// [`IDM_TOOLS_OPEN_TERMINAL`] を**管理者として**開く（#1360）。候補列も「既定の
    /// ターミナル アプリ」への追従（#1503）も通常版と共有し、違うのは `runas` verb で
    /// 起こすことだけ。UAC の同意ダイアログは OS が出す（同意しなかった場合は何もしない）。
    /// ローカル FS 限定。既定キーは持たない（メニューとコマンドパレットから起動）。
    /// **一覧の余白の右クリックには載せない**——Explorer の余白メニューにも無く、UAC を
    /// 伴う操作を右クリック直下の常設項目にすると誤操作が重い。
    IDM_TOOLS_OPEN_TERMINAL_ADMIN;

    /// カレントフォルダーを Windows のエクスプローラーで開く（#1360）。対象は選択項目では
    /// なく**カレントフォルダー**で、`explorer.exe <フォルダー>` を起こすだけ。ローカル FS
    /// 限定（UNC 共有を含む）。既定キーは持たない（メニュー・コマンドパレット・一覧の余白の
    /// 右クリックから起動）。
    IDM_TOOLS_OPEN_IN_EXPLORER;

    /// 現在のドライブを安全に取り外す（#1495）。対象はアクティブペインの**カレントフォルダーが
    /// あるドライブ**で、選択項目は見ない。ローカルのドライブ文字パスで、そのドライブが
    /// 取り外し可能と判定済みのときだけ有効。入口は `EjectController::start` に合流する。
    /// 既定キーは持たない（メニューとコマンドパレットから起動）。
    IDM_EJECT_DRIVE;

    /// アクティブペインの**カレントフォルダー**をドライブ文字へマウントする（`subst` 相当, #1414）。
    /// 空いている文字をポップアップで選ばせる（選択は `AppMessage::MountFolderRequested` へ
    /// 投函され、`DriveMountController::mount` に合流する）。ローカルの実体フォルダー限定。
    /// 既定キーは持たない（メニューとコマンドパレットから起動）。
    IDM_MOUNT_AS_DRIVE;

    /// アクティブペインのカレントがある `subst` ドライブのマウントを解除する（#1414）。
    /// カレントが subst ドライブ上のときだけ有効。入口は `DriveMountController::unmount` に
    /// 合流する。既定キーは持たない（メニューとコマンドパレットから起動）。
    IDM_UNMOUNT_DRIVE;

    /// ネットワークドライブを割り当てる（`net use` 相当, #1378）。OS 標準の割り当てダイアログを
    /// 開く（文字の選択・再接続・別の資格情報は OS が受け持つ）。カレントが UNC ならその共有を
    /// 初期値にする。#1329 の接続管理（アプリ内の保存接続）とは別物。既定キーは持たない
    /// （メニューとコマンドパレットから起動）。
    IDM_MAP_NETWORK_DRIVE;

    /// カレントがあるネットワークドライブを切断する（#1378）。カレントがネットワークドライブ上の
    /// ときだけ有効。入口は `NetworkDriveController::disconnect` に合流する。既定キーは持たない
    /// （メニューとコマンドパレットから起動）。
    IDM_DISCONNECT_NETWORK_DRIVE;

    /// ファイル検証（#643）。選択ファイルの MD5 / SHA-1 / SHA-256 を計算し、既知のハッシュを
    /// 貼り付けて一致を判定する。対象は選択中の**ファイル**（フォルダーと `..` は除く）で、
    /// `open_read` を持つ FS すべて（ローカル / アーカイブ内 / クラウド / 接続型）が対象。
    /// 既定キーは持たない（メニューとコマンドパレットから起動）。
    IDM_TOOLS_FILE_VERIFY;

    /// チェックサムファイルの作成（#1391）。選択ファイルの SHA-256 / SHA-1 / MD5 / CRC32 を
    /// 計算して `.sha256` / `.sha1` / `.md5` / `.sfv` を書き出す。既定キーは持たない。
    IDM_TOOLS_CREATE_CHECKSUM;

    /// チェックサムファイルで一括検証（#1391）。選択した `.sha256` 等の各行を、
    /// そのファイルのあるフォルダー基準で照合する。既定キーは持たない。
    IDM_TOOLS_VERIFY_CHECKSUM;

    /// テキストファイルの文字コード・改行コードの一括変換（#1369）。選択ファイルの中身を
    /// 書き換える（元は `.bak` に退避）。既定キーは持たない。
    IDM_TOOLS_CONVERT_TEXT;

    /// 画像ファイルそのものを左（反時計回り）/ 右（時計回り）へ回す（#2016）。選択した
    /// JPEG・PNG・BMP の画素を回して書き戻す（JPEG は無劣化で回せるときだけ黙って回す）。
    /// プレビュー内の表示だけの回転（`IDM_PREVIEW_ROTATE_*`, #1488）とは別物。既定キーは持たない。
    IDM_TOOLS_ROTATE_IMAGE_LEFT;
    IDM_TOOLS_ROTATE_IMAGE_RIGHT;

    /// 似た名前のフォルダーへの自動仕分けコピー / 移動（#1368）。選択項目を名前の類似度で
    /// このフォルダー / 反対側ペインのサブフォルダーへ振り分ける。既定キーは持たない。
    IDM_TOOLS_SORT_SIMILAR;

    /// 差分ツールで比較（#1382）。2 件のファイル（またはフォルダー）を外部の差分ツール
    /// （WinMerge など。`[diff] command`、未設定なら WinMerge を自動検出）へ渡す。対象は
    /// アクティブペインのマーク 2 件、なければ両ペインのカーソル項目（または各ペインのマーク 1 件）。
    /// 既定キーは持たない（#1379 の方針。メニュー・コマンドパレット・`[keybindings]` から起動）。
    IDM_TOOLS_EXTERNAL_DIFF;

    /// フォルダーサイズ計算（#39）。選択項目の合計サイズを配下まで数えて求める。フォルダーは
    /// 再帰的に走査し、ファイルは一覧のサイズをそのまま足す（「選択したものは合わせて何バイトか」）。
    /// 結果はステータスバーの合計と、行ごとのサイズ列に出る。`list_directory` を持つ FS すべてが
    /// 対象。既定キーは持たない（メニューとコマンドパレットから起動）。
    IDM_TOOLS_FOLDER_SIZE;

    /// ディスク使用量の計算（#1481）。論理合計に加えディスク占有（NTFS 圧縮・スパース・WOF・
    /// クラウドのオンライン専用を反映、ハードリンクは 1 回）を求める。ファイルごとにハンドルを
    /// 開くので [`IDM_TOOLS_FOLDER_SIZE`] より重い。ローカルのみ。既定キーは持たない
    /// （メニューとコマンドパレットから起動）。
    IDM_TOOLS_FOLDER_SIZE_ON_DISK;

    /// ファイルタイプサマリー（#1467）。今の一覧（チェックがあればその項目）の拡張子別の件数・
    /// サイズを集計して読むだけのダイアログに出す。**既に列挙済みの項目を畳むだけ**なので
    /// I/O は無く、FS の別も問わない。フォルダーは 1 行にまとめ、配下は数えない
    /// （それは [`IDM_TOOLS_FOLDER_SIZE`] の役目）。既定キーは持たない
    /// （メニューとコマンドパレットから起動）。
    IDM_TOOLS_FILE_TYPE_SUMMARY;

    /// ファイル一覧のエクスポート（#1366）。今の一覧（チェックがあればその項目）を CSV / TSV に
    /// 書き出す。列・形式・BOM・サブフォルダーの再帰はダイアログで選び、書き出しはジョブで行う。
    /// 既定キーは持たない（メニューとコマンドパレットから起動）。
    IDM_TOOLS_EXPORT_LIST;

    /// ユーザー定義外部コマンドのランチャーを開く（#867、`Shift+X`）。設定
    /// `[[user_commands]]` に登録した外部ツールをカーソル位置のポップアップに並べ、選んだ
    /// ものを選択ファイル（マクロ展開）を引数にして起動する。個々の登録は固定 id を持てない
    /// ため、ポップアップの項目は動的帯（[`USER_CMD_FIRST`]）で振る。登録 0 件のときは
    /// ポップアップを出さずトーストで知らせる。
    IDM_TOOLS_USER_COMMANDS;

    /// 重複ファイルの検索（#879）。選択フォルダー（無ければ現在フォルダー）配下を再帰走査し、
    /// **内容が一致する**ファイルを組にして出す。判定はサイズ → 先頭ブロックのハッシュ →
    /// 全体のハッシュの段階比較で、名前や更新日時は見ない。結果ダイアログから既存の削除へ
    /// 繋がる。既定キーは持たない（メニューとコマンドパレットから起動）。
    IDM_TOOLS_FIND_DUPLICATES;

    /// 通知履歴の一覧（#1411）。自動消去されたトーストを種別・本文・発生時刻の組で新しい順に
    /// 出す読むだけのダイアログ。控えているのは
    /// [`NotificationHistory`](crate::presentation::components::notification_history::NotificationHistory)
    /// で、セッション内の直近 50 件のみ（永続化しない）。既定キーは持たない
    /// （メニューとコマンドパレットから起動。`[keybindings]` で任意に割り当てられる）。
    IDM_TOOLS_NOTIFICATIONS;

    /// ジョブ一覧（#2019）。実行中・待機中のファイル操作ジョブを投入順に出し、選んだ 1 件を
    /// 中止する**モードレス**の窓を開く。器がモードレスなのは、一覧が開いている間じゅう
    /// ジョブの状態を反映し続ける＝`AppMessage` を処理し続けるためで、モーダルにすると
    /// #1940 / #1942 / #1957 が閉じた「モーダルループを跨ぐ `&mut WindowState`」の族へ戻る。
    /// 既定キーは持たない（メニューとコマンドパレットから起動。`[keybindings]` で任意に
    /// 割り当てられる）。
    IDM_TOOLS_JOB_LIST;

    /// 操作ログ（#1449）。`JobManager` を通ったファイル操作（Undo 対象外の恒久削除・圧縮・
    /// 展開・同期なども含む）の永続記録を、検索・エクスポートできる読むだけのダイアログで出す。
    /// 記録は exe の隣の `operation_log.jsonl`（再起動をまたいで残る）。既定キーは持たない
    /// （メニューとコマンドパレットから起動。`[keybindings]` で任意に割り当てられる）。
    IDM_TOOLS_OPERATION_LOG;

    /// タグの管理（#1317）。作成・改名・色変更・削除を行うダイアログを開く。付与/解除そのものは
    /// タグ一覧の帯（[`TAG_CMD_FIRST`]）が受け持つ。
    IDM_TAGS_MANAGE;

    /// タグのクイック付与ポップアップを開く（#1410）。登録済みタグを一覧の角に出したポップアップへ
    /// 並べ、**先頭 9 件には数字キー 1〜9 のアクセラレータ**を付ける。選ばれた項目は右クリックの
    /// 「タグ」サブメニューと同じタグ帯（[`TAG_CMD_FIRST`]）へ落ちるので、トグルの意味論は
    /// 1 か所（`TagController::handle_toggle_tag`）にとどまる。既定キーは持たない
    /// （コマンドパレットと `[keybindings]` から起動）。
    IDM_TAGS_QUICK;

    /// 選択項目のタグをすべて外す（#1410）。個々のタグを順に外す代わりの一発操作で、対象は
    /// タグ帯のトグルと同じ「アクティブペインの選択」。1 つも付いていなければ何も起きない。
    IDM_TAGS_CLEAR;

    /// 選択項目を新しい一時タグにまとめる（#1769）。自動採番の名前で作られ、`tags.toml` へは
    /// 保存されずプロセス終了で消える使い捨ての作業セット。既定キーは持たない。
    IDM_TAGS_NEW_TEMPORARY;

    /// タグの自動付与ルール（#1455）。名前パターンや条件（`type:` / `after:` …）に一致した
    /// 項目へ、手で付けたのと同じタグを**その場で**足すルールを編集するダイアログを開く。
    ///
    /// ルールが配るタグは付与表に書かない派生値なので、[`IDM_TAGS_CLEAR`] でも
    /// タグ帯のトグルでも外せない（詳細は
    /// [`tag_rule`](crate::application::tag_rule) のモジュール doc）。
    IDM_TAGS_RULES;

    /// 実体が見つからない付与の掃除（#1319）。アプリの外で消された・動かされたアイテムの
    /// キーは `tags.toml` に残り続けるので、利用者の明示操作で落とす。
    ///
    /// **列挙のたびに自動で落とす形は採らない。** 未接続のドライブや未ログインのクラウドでは
    /// 実体の有無を確かめられず、そこを「無い」と読むとその場所のタグが一斉に消える。
    IDM_TAGS_SWEEP;

    /// ウィンドウを主モニターの作業領域中央へ移動する（#1419）。モニター構成が変わって
    /// ウィンドウを見失ったときの手動の復帰手段で、起動時の自動復帰
    /// （`main_window::placement`）と同じ引き戻し先を使う。メニューバーには載せず、
    /// コマンドパレットと `[keybindings]` から起動する。既定キーは持たない。
    IDM_WINDOW_CENTER;

    /// 選択項目を指すリンク（シンボリックリンク / ハードリンク / ジャンクション）を作る
    /// （#1342）。宛先はコピーと同じく反対ペイン（1 ペインなら自分）を初期値にした入力
    /// ダイアログで訊き、そこで種類（シンボリック／ハード or ジャンクション）と相対パスかを
    /// 選ぶ。ショートカット（[`IDM_FILE_CREATE_SHORTCUT`]）が「カレント直下に `.lnk`」なのと
    /// 違い、こちらは出所と同じ名前で置くので宛先を訊かないと必ず衝突する。出所・宛先とも
    /// ローカル FS 限定。既定キーは持たない。
    IDM_FILE_CREATE_LINK;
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

/// ユーザー定義外部コマンド（#867）に貸し出すコマンド id 帯の先頭。
///
/// 登録は設定ファイルの内容で件数も並びも変わるため、「新規作成」テンプレート（#884）と
/// 同じく固定 id を振れない。**メニューへ並べた順の位置（slot）**を `USER_CMD_FIRST + slot`
/// として振り、選択された id を slot へ戻して**並べたのと同じ列**（`MenuEntries`）を引く。
///
/// slot の元は「`config.user_commands()` での位置」ではない（#1358 / PR #1923 レビュー P3）。
/// `patterns` の絞り込みが入ると両者はずれるうえ、この帯の上限（64 枠）を絞り込みの前に
/// 当てると、条件に合う登録が上限より後ろにあるときに到達できなくなる。
///
/// 帯は `IDM_*`（3 桁台）・テンプレート帯（`0x1000`）・シェルメニュー帯（`0x8000` 以降,
/// #797）のいずれとも重ならない位置に置く（`command_bands_are_mutually_disjoint`）。
pub const USER_CMD_FIRST: usize = 0x2000;
/// ユーザー定義外部コマンド帯の末尾（64 枠）。ランチャーは 1 画面に収まる件数で使うものなので、
/// テンプレート帯より狭くてよい。溢れた分はポップアップに載せない。
pub const USER_CMD_LAST: usize = USER_CMD_FIRST + 0x3F;

/// コマンド id がユーザー定義外部コマンド帯に属するなら、その index を返す（#867）。
pub fn user_cmd_index(id: usize) -> Option<usize> {
    (USER_CMD_FIRST..=USER_CMD_LAST)
        .contains(&id)
        .then(|| id - USER_CMD_FIRST)
}

/// 帯に載せられるユーザー定義外部コマンドの最大件数（#867）。
pub const USER_CMD_CAPACITY: usize = USER_CMD_LAST - USER_CMD_FIRST + 1;

/// ファイルタグ（#1317）の付与/解除に貸し出すコマンド id 帯の先頭。
///
/// 登録済みタグは利用者が作った数だけあり、並びも変わるため固定 id を振れない。コンテキスト
/// メニュー構築時の並び順 index を `TAG_CMD_FIRST + index` として振り、選択された id を index へ
/// 戻して**同じ並びのタグ一覧**を引く（テンプレート #884・ユーザーコマンド #867 と同じ作法）。
///
/// メニューは開くたびに組み直され、その場のタグ一覧をそのまま index の元にするので、
/// 「メニューを開いている最中に別経路でタグが増減する」ことは起こらない。
///
/// 帯は他のどの帯とも重ならない位置に置く（`command_bands_are_mutually_disjoint`）。
pub const TAG_CMD_FIRST: usize = 0x3000;
/// ファイルタグ帯の末尾（1024 枠, #2251）。
///
/// タグは利用者が作った数だけあり、一時タグ（#1769）は作成順で常に末尾に来る。以前の 64 枠では
/// 65 件目以降——とりわけ**作ったばかりの一時タグ**——がメニューからもクイック付与からも
/// 付け外しできなかった。ポップアップは作業領域を超えればスクロールするので、1024 枠まで
/// 広げた（`0x3400..`[`USER_ALIAS_CMD_FIRST`] は空けてある）。それでも溢れた分は載せず、
/// 件数を無効項目で示す（`TagController::add_tag_items`）。
///
/// メニューはタグ 1 件ごとに可否を判定しながら右クリックのたびに組むので、組み立ての手間は
/// 載せるタグ数に比例する。上限を上げたのはタグの多い利用者の右クリックを重くしうる判断でも
/// あり、さらに広げるなら組み立てのコストを先に測ること。
pub const TAG_CMD_LAST: usize = TAG_CMD_FIRST + 0x3FF;

/// コマンド id がファイルタグ帯に属するなら、その index を返す（#1317）。
pub fn tag_cmd_index(id: usize) -> Option<usize> {
    (TAG_CMD_FIRST..=TAG_CMD_LAST)
        .contains(&id)
        .then(|| id - TAG_CMD_FIRST)
}

/// 帯に載せられるタグの最大件数（#1317）。
pub const TAG_CMD_CAPACITY: usize = TAG_CMD_LAST - TAG_CMD_FIRST + 1;

/// `[keybindings]` からユーザー定義コマンドを名指しした束縛に貸し出す id 帯の先頭（#1344）。
///
/// **[`USER_CMD_FIRST`] を流用してはならない。** あちらはメニューへ並べた順の位置で、その
/// メニューを組んだときの列でしか意味を持たない（設定を並べ替えれば同じ位置が別の登録を指す）。
/// 束縛表は `[keybindings]` を読み直すまで据え置くので、並びの位置を焼き込むと
/// **並べ替えた瞬間にキーが別のコマンドを起動する**。
///
/// そこでこの帯が指すのは登録そのものではなく、`[keybindings]` が名指しした
/// **エイリアス文字列の slot** である。押下時に slot → エイリアス → その時点の
/// `config.user_commands()` と解決するため、並べ替えでも指す先が変わらない。
///
/// 表は設定ダイアログの OK で作り直され（[`binding::reload_from_config`]、#1409）、そのたびに slot の
/// 並びは変わりうる。**だから帯の id は表の版の中でだけ意味を持ち、版をまたいで運ばない**——
/// キー押下は同期で解決し、実行を投函で後回しにするマウスジェスチャ・ダブルクリックは投函の前に
/// エイリアスへ解決して運ぶ（`gesture::run_command`）。slot を使い回さない方式は、使われなくなった
/// エイリアスが 64 枠を占め続けるので採らない（PR#2370 レビュー）。
///
/// 帯は他のどの帯とも重ならない位置に置く（`command_bands_are_mutually_disjoint`）。
///
/// [`binding::reload_from_config`]: crate::presentation::keyboard::binding::reload_from_config
pub const USER_ALIAS_CMD_FIRST: usize = 0x4000;
/// ユーザー定義コマンド名指し帯の末尾（64 枠）。名指しできる登録の上限
/// （[`USER_CMD_CAPACITY`]）と同じ広さで足りる。
pub const USER_ALIAS_CMD_LAST: usize = USER_ALIAS_CMD_FIRST + 0x3F;

/// コマンド id がユーザー定義コマンド名指し帯に属するなら、その slot を返す（#1344）。
pub fn user_alias_cmd_slot(id: usize) -> Option<usize> {
    (USER_ALIAS_CMD_FIRST..=USER_ALIAS_CMD_LAST)
        .contains(&id)
        .then(|| id - USER_ALIAS_CMD_FIRST)
}

/// 帯に載せられる名指し束縛の最大件数（#1344）。
pub const USER_ALIAS_CMD_CAPACITY: usize = USER_ALIAS_CMD_LAST - USER_ALIAS_CMD_FIRST + 1;

/// プレビューの文字コード指定（#1361）のポップアップに貸し出すコマンド id 帯の先頭。
///
/// 候補は [`TextEncoding::MENU_CANDIDATES`] の静的な並びなので固定 id を振ることもできるが、そう
/// すると
/// 候補 1 つにつき `IDM_*`・レジストリ登録・ディスパッチ分岐が 1 組ずつ要る。ここで選ぶのは
/// 「同じコマンドに渡す引数」であって別々のコマンドではないため、他の動的ポップアップ
/// （#884 / #867 / #1317）と同じく index を id へ写す帯にする。
///
/// 先頭（`+ 0`）は「自動判別へ戻す」で、以降が `TextEncoding::MENU_CANDIDATES` の並び順。
/// 帯は他のどの帯とも重ならない位置に置く（`command_bands_are_mutually_disjoint`）。
///
/// [`TextEncoding::MENU_CANDIDATES`]: crate::application::preview::TextEncoding::MENU_CANDIDATES
pub const ENCODING_CMD_FIRST: usize = 0x5000;
/// 文字コード帯の末尾（16 枠）。候補は「自動判別」＋
/// [`TextEncoding::MENU_CANDIDATES`](crate::application::preview::TextEncoding::MENU_CANDIDATES)
/// で、1 ポップアップに並べて選べる範囲に収める（`encoding_band_holds_every_candidate` が
/// 収まりを見張る）。**各国語版 Windows の ANSI コードページを網羅するのは候補一覧ではなく
/// `TextEncoding::from_ansi_codepage` の役目**なので、ACP が増えてもこの帯は広がらない。
pub const ENCODING_CMD_LAST: usize = ENCODING_CMD_FIRST + 0x0F;

/// コマンド id が文字コード帯に属するなら、その index を返す（#1361）。
pub fn encoding_cmd_index(id: usize) -> Option<usize> {
    (ENCODING_CMD_FIRST..=ENCODING_CMD_LAST)
        .contains(&id)
        .then(|| id - ENCODING_CMD_FIRST)
}

/// 帯に載せられる文字コード候補の最大件数（#1361。「自動判別」を含む）。
pub const ENCODING_CMD_CAPACITY: usize = ENCODING_CMD_LAST - ENCODING_CMD_FIRST + 1;

/// 書庫のファイル名エンコーディング指定（#1502）のポップアップに貸し出す id 帯の先頭。
///
/// **[`ENCODING_CMD_FIRST`] を流用してはならない。** あちらが選ばせるのはテキスト**内容**の
/// 文字コード（[`TextEncoding`]）で、こちらは ZIP エントリ**名**の Windows コードページ番号。
/// 同じ index が別の意味を持つ 2 つの語彙を 1 本の帯に載せると、選んだ index を「どちらの表で
/// 引くか」が呼び出し文脈頼みになる（#1586 の「1 つの述語に 2 つの問いを兼ねさせない」）。
///
/// 先頭（`+ 0`）は「既定に戻す」で、以降が
/// [`archive_encoding::MENU_CANDIDATES`](crate::application::archive_encoding::MENU_CANDIDATES)
/// の並び順。帯は他のどの帯とも重ならない位置に置く（`command_bands_are_mutually_disjoint`）。
///
/// [`TextEncoding`]: crate::application::preview::TextEncoding
pub const ARCHIVE_ENCODING_CMD_FIRST: usize = 0x6000;
/// 書庫エンコーディング帯の末尾（16 枠）。候補は「既定」＋
/// [`archive_encoding::MENU_CANDIDATES`](crate::application::archive_encoding::MENU_CANDIDATES)
/// で、1 ポップアップに並べて選べる範囲に収める
/// （`archive_encoding_band_holds_every_candidate` が収まりを見張る）。
pub const ARCHIVE_ENCODING_CMD_LAST: usize = ARCHIVE_ENCODING_CMD_FIRST + 0x0F;

/// コマンド id が書庫エンコーディング帯に属するなら、その index を返す（#1502）。
pub fn archive_encoding_cmd_index(id: usize) -> Option<usize> {
    (ARCHIVE_ENCODING_CMD_FIRST..=ARCHIVE_ENCODING_CMD_LAST)
        .contains(&id)
        .then(|| id - ARCHIVE_ENCODING_CMD_FIRST)
}

/// 帯に載せられる書庫エンコーディング候補の最大件数（#1502。「既定」を含む）。
pub const ARCHIVE_ENCODING_CMD_CAPACITY: usize =
    ARCHIVE_ENCODING_CMD_LAST - ARCHIVE_ENCODING_CMD_FIRST + 1;

/// 開くアプリの選択メニュー（#1919）に貸し出すコマンド id 帯の先頭。
///
/// 1 行に複数の前置きを書いた振り分け（`[[open_rules]]` / `[[viewer.rules]]`）に一致した
/// ファイルを開くとき、どれで開くかをその場で選ばせるポップアップに使う。候補は設定の内容で
/// 件数も並びも変わるため固定 id を振れない。
///
/// **この帯の id は `WM_COMMAND` へ流さない。** 候補の並びは活性化した瞬間に確定させて
/// ポップアップへ持ち回る（`PopupRequest` の `data`）ので、選択の解決はポップアップを閉じた
/// 直後のその場で終わる。id だけを `WM_COMMAND` で投げると受信側は設定を読み直すしかなく、
/// 開いている隙に設定が変わっていれば**選んだのと違う外部プロセスが起動する**（#1440 /
/// #1358 で 2 度踏んだ形）。
///
/// 帯は他のどの帯とも重ならない位置に置く（`command_bands_are_mutually_disjoint`）。
pub const OPEN_WITH_CMD_FIRST: usize = 0x7000;
/// 開くアプリ選択帯の末尾（64 枠）。1 つのポップアップに並べて選ぶものなので、ユーザー定義
/// コマンド帯・タグ帯と同じ広さで足りる。溢れた分は載せず、**省略した件数をポップアップに
/// 明示する**（黙って消すと「全部出ている」と誤読される）。
pub const OPEN_WITH_CMD_LAST: usize = OPEN_WITH_CMD_FIRST + 0x3F;

/// コマンド id が開くアプリ選択帯に属するなら、その index を返す（#1919）。
pub fn open_with_cmd_index(id: usize) -> Option<usize> {
    (OPEN_WITH_CMD_FIRST..=OPEN_WITH_CMD_LAST)
        .contains(&id)
        .then(|| id - OPEN_WITH_CMD_FIRST)
}

/// 帯に載せられる開くアプリ候補の最大件数（#1919）。
pub const OPEN_WITH_CMD_CAPACITY: usize = OPEN_WITH_CMD_LAST - OPEN_WITH_CMD_FIRST + 1;

/// パターンマークのプリセット選択帯の先頭（#1487）。
///
/// `[[mark_pattern_presets]]` に登録したパターンを名前で呼び出すポップアップに使う。件数も
/// 並びも設定で変わるため固定 id を振れない。
///
/// **この帯の id は `WM_COMMAND` へ流さない。** 理由は [`OPEN_WITH_CMD_FIRST`] と同一
/// ——候補は活性化した瞬間に確定させてポップアップへ持ち回り（`PopupRequest` の `data`）、
/// 選択の解決は閉じた直後のその場で終わらせる。id だけを投げると受信側は設定を読み直す
/// しかなく、開いている隙に設定が変わっていれば**選んだのと違うパターンでマークが走る**。
pub const MARK_PRESET_CMD_FIRST: usize = 0x7100;
/// パターンマークのプリセット選択帯の末尾（64 枠）。**あふw の 32 件より広く取ってある**
/// ——出典の上限に合わせる理由が無く、他の帯と同じ広さにしておけば帯の管理が 1 種類で済む。
/// 溢れた分は載せず、省略した件数をポップアップに明示する。
pub const MARK_PRESET_CMD_LAST: usize = MARK_PRESET_CMD_FIRST + 0x3F;

/// コマンド id がパターンマークのプリセット帯に属するなら、その index を返す（#1487）。
pub fn mark_preset_cmd_index(id: usize) -> Option<usize> {
    (MARK_PRESET_CMD_FIRST..=MARK_PRESET_CMD_LAST)
        .contains(&id)
        .then(|| id - MARK_PRESET_CMD_FIRST)
}

/// 帯に載せられるプリセットの最大件数（#1487）。
pub const MARK_PRESET_CMD_CAPACITY: usize = MARK_PRESET_CMD_LAST - MARK_PRESET_CMD_FIRST + 1;

/// 即時フィルターのプリセット選択帯の先頭（#1356）。
///
/// 候補は組み込みの固定表（`filter_preset_menu::FilterPreset`）で件数も並びも変わらないが、
/// 選ぶのは「コマンド」ではなく「入力欄へ足すトークン」なので `IDM_*`（コマンド id）には
/// しない——`WM_COMMAND` へ流さず、ポップアップを閉じた直後にその場で解決する
/// （[`MARK_PRESET_CMD_FIRST`] と同じ扱い）。
pub const FILTER_PRESET_CMD_FIRST: usize = 0x7200;
/// 即時フィルターのプリセット選択帯の末尾（64 枠）。固定表は 6 件で、残りは利用者定義の
/// 保存したフィルター（#1451）が同じポップアップの下段に載るための枠——固定表と保存段の
/// 両方を 1 本の帯へ通しで振る（`filter_preset_menu::PresetChoice`）ので、他の帯と同じ広さに
/// してある。
pub const FILTER_PRESET_CMD_LAST: usize = FILTER_PRESET_CMD_FIRST + 0x3F;

/// コマンド id が即時フィルターのプリセット帯に属するなら、その index を返す（#1356）。
pub fn filter_preset_cmd_index(id: usize) -> Option<usize> {
    (FILTER_PRESET_CMD_FIRST..=FILTER_PRESET_CMD_LAST)
        .contains(&id)
        .then(|| id - FILTER_PRESET_CMD_FIRST)
}

/// 保存したフィルター（#1451）だけを出すポップアップの選択帯の先頭。
///
/// `[[saved_filters]]` に登録した条件を名前で呼び出す。件数も並びも設定で変わるため固定 id を
/// 振れない。[`MARK_PRESET_CMD_FIRST`] と同じ扱いで、この帯の id は `WM_COMMAND` へ流さず
/// ポップアップを閉じた直後にその場で解決する（候補は活性化した瞬間に値で運ぶ）。
pub const SAVED_FILTER_CMD_FIRST: usize = 0x7300;
/// 保存したフィルター選択帯の末尾（64 枠）。他の帯と同じ広さ。
pub const SAVED_FILTER_CMD_LAST: usize = SAVED_FILTER_CMD_FIRST + 0x3F;

/// コマンド id が保存したフィルター帯に属するなら、その index を返す（#1451）。
pub fn saved_filter_cmd_index(id: usize) -> Option<usize> {
    (SAVED_FILTER_CMD_FIRST..=SAVED_FILTER_CMD_LAST)
        .contains(&id)
        .then(|| id - SAVED_FILTER_CMD_FIRST)
}

/// 帯に載せられる保存したフィルターの最大件数（#1451）。
pub const SAVED_FILTER_CMD_CAPACITY: usize = SAVED_FILTER_CMD_LAST - SAVED_FILTER_CMD_FIRST + 1;

/// タブセット（#1396）だけを出すポップアップの選択帯の先頭。
///
/// 件数も並びも `tab_sets.toml` の中身次第で変わるため固定 id を振れない。
/// [`SAVED_FILTER_CMD_FIRST`] と同じ扱いで、この帯の id は `WM_COMMAND` へ流さずポップアップを
/// 閉じた直後にその場で解決する（候補は活性化した瞬間に値で運ぶ）。
pub const TAB_SET_CMD_BASE: usize = 0x7400;
/// タブセット選択帯の末尾（64 枠）。他の帯と同じ広さ。
pub const TAB_SET_CMD_LAST: usize = TAB_SET_CMD_BASE + 0x3F;

/// コマンド id がタブセット帯に属するなら、その index を返す（#1396）。
pub fn tab_set_cmd_index(id: usize) -> Option<usize> {
    (TAB_SET_CMD_BASE..=TAB_SET_CMD_LAST)
        .contains(&id)
        .then(|| id - TAB_SET_CMD_BASE)
}

/// 帯に載せられるタブセットの最大件数（#1396）。
pub const TAB_SET_CMD_CAPACITY: usize = TAB_SET_CMD_LAST - TAB_SET_CMD_BASE + 1;

/// カスケード宛先メニュー（#1359）の宛先フォルダー選択帯の先頭。
///
/// 項目は**開いた階層の分だけ後から増える**（子フォルダーは開いたときに列挙する）ので、
/// 並び順の index では振れない。メニューを出している間だけ生きる対応表
/// （`cascade_dest_menu::CascadeInbox`）が、項目を作るたびにここから順に払い出して宛先パスと
/// 組にする。[`MARK_PRESET_CMD_FIRST`] と同じ扱いで、この帯の id は `WM_COMMAND` へ流さず
/// ポップアップを閉じた直後にその場で解決する。
pub const CASCADE_DEST_CMD_FIRST: usize = 0x7500;
/// カスケード宛先メニューの選択帯の末尾。シェル帯（`0x8000`）の手前まで全部使う。
/// id を使うのはルートの登録フォルダーと、**開いたサブメニューの「このフォルダーへ」**だけ
/// （子フォルダーの項目は遅延サブメニューの key で、id を使わない）。つまり広さは「1 回の
/// メニューで開けるフォルダーの数」で、何階層もたどる用途なので広く取る。使い切ったら以降の
/// 「このフォルダーへ」は選べない形で出す（他の帯へはみ出さない）。
pub const CASCADE_DEST_CMD_LAST: usize = 0x7FFF;

/// コマンド id がカスケード宛先メニューの帯に属するなら、その通し番号を返す（#1359）。
pub fn cascade_dest_cmd_index(id: usize) -> Option<usize> {
    (CASCADE_DEST_CMD_FIRST..=CASCADE_DEST_CMD_LAST)
        .contains(&id)
        .then(|| id - CASCADE_DEST_CMD_FIRST)
}

/// カスケード宛先メニューの帯に載せられる宛先の最大件数（#1359）。
pub const CASCADE_DEST_CMD_CAPACITY: usize = CASCADE_DEST_CMD_LAST - CASCADE_DEST_CMD_FIRST + 1;

/// マウント先のドライブ文字を選ぶ帯の先頭（#1414）。26 枠（`A:`〜`Z:`）。タブセット帯の
/// 直後の空き（カスケード宛先帯の手前）に置く。
///
/// 他の帯と違い、id は**並び順 index ではなく文字そのもの**（`FIRST + (letter - 'A')`）を
/// 写す。空き文字の一覧は開いた瞬間のスナップショットだが、id が文字を直接表すので、
/// `WM_COMMAND` を通しても（一覧右クリックのサブメニューなど）別の文字へ取り違えない。
pub const MOUNT_LETTER_CMD_FIRST: usize = 0x7440;
/// マウント先の文字帯の末尾（26 枠）。
pub const MOUNT_LETTER_CMD_LAST: usize = MOUNT_LETTER_CMD_FIRST + 25;

/// ドライブ文字（大文字小文字を問わない英字）に対応するコマンド id。英字以外は `None`。
pub fn mount_letter_cmd_id(letter: char) -> Option<usize> {
    letter
        .is_ascii_alphabetic()
        .then(|| MOUNT_LETTER_CMD_FIRST + (letter.to_ascii_uppercase() as u8 - b'A') as usize)
}

/// コマンド id がマウント先の文字帯に属するなら、その文字（大文字）を返す（#1414）。
pub fn mount_letter_of_cmd(cmd: usize) -> Option<char> {
    (MOUNT_LETTER_CMD_FIRST..=MOUNT_LETTER_CMD_LAST)
        .contains(&cmd)
        .then(|| (b'A' + (cmd - MOUNT_LETTER_CMD_FIRST) as u8) as char)
}

/// メニューバー 1 項目のレイアウト要素。ラベルはコマンド id からレジストリ
/// （[`command_registry`](crate::presentation::command_registry)）の `menu_key` を引く。
pub enum MenuNode {
    /// コマンド項目。id からラベル・有効条件をレジストリで解決する。
    Item(usize),
    /// 区切り線。
    Separator,
}

/// コンテキストメニューの「パスのコピー」サブメニューに並ぶ項目（#863 / #1413）。掲載順そのもの。
///
/// 右クリックメニューの大半は選択やロケーションで中身が変わるため静的なレイアウトを持てないが、
/// **このサブメニューだけは条件分岐が無く常に同じ 9 項目**なので、[`MENUBAR`] と同じ形で
/// 定数として持てる。読み手は `main_window_actions::copy_path_submenu`
/// （組み立て）と `submenu_access_keys_are_unique` （アクセスキーの重複検査）の 2 つで、
/// **どちらも同じ 1 本の並びから導く**——書き写す形にすると、項目を足したときに片方だけ
/// 更新されて「メニューには出るが打鍵が死んでいる」状態が黙って生まれる。
pub const COPY_PATH_SUBMENU: &[MenuNode] = &[
    MenuNode::Item(IDM_COPY_PATH),
    MenuNode::Item(IDM_COPY_NAME),
    MenuNode::Item(IDM_COPY_PARENT_PATH),
    MenuNode::Separator,
    // 綴りだけが違う 5 種（#1413）。メニューバーの「編集」には載せないので、掲載はここと
    // コマンドパレット / `[keybindings]` だけになる。
    MenuNode::Item(IDM_COPY_PATH_QUOTED),
    MenuNode::Item(IDM_COPY_PATH_FORWARD_SLASH),
    MenuNode::Item(IDM_COPY_PATH_DOUBLE_BACKSLASH),
    MenuNode::Item(IDM_COPY_PATH_EXTENDED),
    MenuNode::Item(IDM_COPY_PATH_SHORT),
    MenuNode::Separator,
    // 実体ではなくフォルダー構成を写す（#1365）。パスの書式違いとは用途が違うので区切る。
    MenuNode::Item(IDM_COPY_DIR_TREE),
];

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
            MenuNode::Item(IDM_FILE_NEW_WINDOW),
            MenuNode::Separator,
            // ファイル一括作成（#2678）。カレントへ作る項目として、ショートカット・リンクの作成と
            // 同じ帯に置く。
            MenuNode::Item(IDM_FILE_BULK_CREATE),
            MenuNode::Item(IDM_FILE_CREATE_SHORTCUT),
            MenuNode::Item(IDM_FILE_CREATE_LINK),
            MenuNode::Separator,
            MenuNode::Item(IDM_FILE_EXIT),
        ],
    },
    MenuSection {
        title_key: "menu-dir",
        items: &[
            MenuNode::Item(IDM_DIR_NEW),
            // 選択項目をまとめて新しいフォルダーへ（#1412）。ダイアログの Shift+Enter と
            // 同じ結末で、修飾キーに隠れない入口をここに出す（Dolphin #1340 の提案）。
            MenuNode::Item(IDM_DIR_NEW_WITH_SELECTION),
            MenuNode::Separator,
            MenuNode::Item(IDM_TOGGLE_REGISTERED_FOLDER),
            MenuNode::Item(IDM_SHOW_REGISTERED_FOLDER_DIALOG),
            MenuNode::Separator,
            // ごみ箱を開く（#1326）。移動先を選ぶ項目なのでディレクトリへ置く。ツリーの
            // ごみ箱ノードと並ぶ 2 本目の入口で、ツリーを隠していても復元へ辿り着ける。
            MenuNode::Item(IDM_GO_RECYCLE_BIN),
            MenuNode::Item(IDM_GO_VIRTUAL_TRASH),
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
            MenuNode::Item(IDM_NET_S3_CONNECT),
            MenuNode::Item(IDM_NET_SEAFILE_CONNECT),
            MenuNode::Item(IDM_NET_MEGA_CONNECT),
            MenuNode::Item(IDM_NET_CONNECTIONS),
            MenuNode::Separator,
            MenuNode::Item(IDM_NET_M365_LOGIN),
            MenuNode::Item(IDM_NET_ODP_LOGIN),
            MenuNode::Item(IDM_NET_GD_LOGIN),
            MenuNode::Item(IDM_NET_DROPBOX_LOGIN),
            MenuNode::Item(IDM_NET_BOX_LOGIN),
            MenuNode::Item(IDM_NET_PCLOUD_LOGIN),
            MenuNode::Separator,
            MenuNode::Item(IDM_CLOUD_MANAGE),
        ],
    },
    MenuSection {
        title_key: "menu-edit",
        items: &[
            MenuNode::Item(IDM_EDIT_UNDO),
            MenuNode::Item(IDM_EDIT_REDO),
            MenuNode::Item(IDM_EDIT_UNDO_HISTORY),
            MenuNode::Separator,
            MenuNode::Item(IDM_EDIT_COPY),
            MenuNode::Item(IDM_EDIT_MOVE),
            MenuNode::Item(IDM_EDIT_DELETE),
            MenuNode::Item(IDM_EDIT_DELETE_PERMANENT),
            MenuNode::Item(IDM_EDIT_RENAME),
            MenuNode::Item(IDM_BATCH_RENAME),
            MenuNode::Separator,
            // ごみ箱（#1326）。復元・すべて復元はごみ箱を開いている間だけ有効になり、
            // それ以外では淡色で並ぶ（`apply_menu_enable`）。
            MenuNode::Item(IDM_EDIT_RESTORE),
            MenuNode::Item(IDM_EDIT_RESTORE_ALL),
            MenuNode::Item(IDM_EDIT_EMPTY_RECYCLE_BIN),
            MenuNode::Separator,
            MenuNode::Item(IDM_CLIPBOARD_COPY),
            MenuNode::Item(IDM_CLIPBOARD_CUT),
            MenuNode::Item(IDM_CLIPBOARD_PASTE),
            // 選択サブフォルダーへの直接貼り付け（#1501）。宛先だけが違う貼り付けなので
            // 真下に並べる。
            MenuNode::Item(IDM_PASTE_INTO_FOLDER),
            MenuNode::Item(IDM_CLIPBOARD_PASTE_HISTORY),
            MenuNode::Separator,
            MenuNode::Item(IDM_COPY_PATH),
            MenuNode::Item(IDM_COPY_NAME),
            MenuNode::Item(IDM_COPY_PARENT_PATH),
            MenuNode::Separator,
            MenuNode::Item(IDM_EDIT_SELECT_ALL),
            MenuNode::Item(IDM_MARK_PATTERN),
            MenuNode::Item(IDM_MARK_PATTERN_PRESET),
            MenuNode::Item(IDM_MARK_PATTERN_TOGGLE),
            MenuNode::Item(IDM_MARK_INVERT),
            MenuNode::Item(IDM_MARK_RESTORE),
            MenuNode::Item(IDM_MARK_TO_END),
            MenuNode::Item(IDM_MARK_TO_START),
            MenuNode::Item(IDM_MARK_RANGE_FROM_LAST),
            MenuNode::Item(IDM_MARK_SAME_EXTENSION),
            MenuNode::Item(IDM_MARK_SAME_BASENAME),
            MenuNode::Item(IDM_MARK_COPY_TO_OTHER),
            MenuNode::Item(IDM_MARK_COPY_FROM_OTHER),
            MenuNode::Item(IDM_COMPARE_MARK),
            MenuNode::Separator,
            MenuNode::Item(IDM_FOLDER_SYNC),
        ],
    },
    MenuSection {
        title_key: "menu-view",
        items: &[
            MenuNode::Item(IDM_VIEW_REFRESH),
            // 自動更新の一時停止（#1375）。明示的な再列挙（更新）の真下に置き、
            // 「自動で追う／追わない」を手動更新の隣で選べるようにする。
            MenuNode::Item(IDM_VIEW_AUTO_UPDATE),
            // 継続的パス同期（#1432）。自動更新の隣に置く（ウィンドウ全体のモード切替）。
            MenuNode::Item(IDM_VIEW_NAV_SYNC),
            // ペイン分割（#1496）。それまでは `1` / `2` キーと設定ダイアログのチェックボックス
            // だけが実行経路で、メニュー・パレットのどこにも現れなかった。ツリー / ツールバー /
            // ステータスバーと同じ「窓の部品」の帯へ、[UI 仕様](layout.md) §1 の表と同じ順で
            // 先頭に置く。2 項目は排他のラジオ（`checked`）。
            MenuNode::Item(IDM_VIEW_SINGLE_PANE),
            MenuNode::Item(IDM_VIEW_DUAL_PANE),
            MenuNode::Item(IDM_VIEW_TREE),
            // ツリー選択のロック（#1898）。ツリーの話なので［フォルダーツリー］の直下に置く。
            // チェック状態は `WM_INITMENUPOPUP` でメニューバーにしか当たらない
            // （`checkable_commands_are_listed_in_the_menubar`）ので、余白メニューだけでは
            // 足りない。ツリーが行で埋まって余白が無いときの入口にもなる。
            MenuNode::Item(IDM_TREE_LOCK),
            // 画面部品の表示（#1505）。ツリーと同じ「窓の部品を出す/しまう」なので隣へ置き、
            // この 3 つで 1 かたまりにする（次の帯からは表示モードの話になる）。
            MenuNode::Item(IDM_VIEW_TOOLBAR),
            MenuNode::Item(IDM_VIEW_FOLDER_BAR),
            MenuNode::Item(IDM_VIEW_STATUS_BAR),
            MenuNode::Item(IDM_VIEW_GRID),
            // アイコンサイズ段（#883）。`MenuNode` はサブメニューを持たないため、グリッド切替の
            // 直後に小さい順で平置きする。
            MenuNode::Item(IDM_VIEW_ICON_SIZE_MEDIUM),
            MenuNode::Item(IDM_VIEW_ICON_SIZE_LARGE),
            MenuNode::Item(IDM_VIEW_ICON_SIZE_EXTRA_LARGE),
            MenuNode::Separator,
            // 並べ替えの基準と昇降（#1480）。候補 7 件を平置きするとメニューが伸びるので、
            // 文字コード指定（#1361）と同じく選ぶと開くポップアップへ載せる。
            MenuNode::Item(IDM_VIEW_SORT_MENU),
            // グループ表示の基準（#880 / #1500 / #2570）。12 項目を平置きするとメニューが伸び、
            // 表示メニューのアクセスキーも尽きるので、並べ替えと同じく選ぶと開くポップアップへ載せる。
            MenuNode::Item(IDM_VIEW_GROUP_MENU),
            MenuNode::Separator,
            MenuNode::Item(IDM_VIEW_SHOW_HIDDEN),
            // サブフォルダー平坦化（#1424）。隠しファイル表示と同じ「どの行を見せるか」の帯に置く。
            MenuNode::Item(IDM_VIEW_FLATTEN_SUBFOLDERS),
            MenuNode::Item(IDM_VIEW_SUSPEND_GLOBAL_HIDE),
            // 即時フィルターのプリセット（#1356）。隠しファイル・常時非表示と同じ「どの行を
            // 見せるか」の帯に置く。候補は組み込みの固定表で、選ぶとトークンが入力欄へ足される。
            MenuNode::Item(IDM_FILTER_PRESET),
            // 即時フィルターの照合語の保持（#1347）。プリセットの隣に置く。
            MenuNode::Item(IDM_FILTER_HOLD),
            // 保持フィルターを操作にも適用するか（#2229）。保持そのものの直後に置く。
            MenuNode::Item(IDM_FILTER_HOLD_SCOPE),
            MenuNode::Item(IDM_VIEW_PREVIEW),
            MenuNode::Item(IDM_VIEW_INFO_PANE),
            MenuNode::Item(IDM_VIEW_PREVIEW_WINDOW),
            MenuNode::Item(IDM_VIEW_PREVIEW_WINDOW_TOPMOST),
            // 文字コードの指定（#1361）。候補は `MenuNode` にサブメニューが無いので平置きせず、
            // 選ぶと開くポップアップへ載せる（#867 と同じ扱い）。候補 8 件を表示メニューへ
            // 直に並べると、常用しない項目でメニューが倍近く伸びる。
            MenuNode::Item(IDM_PREVIEW_ENCODING),
            // 本文の続きを読み込む（#2002）。プレビューの右クリックが主な入口だが、
            // 「プレビューに関する操作」がここに並んでいるので同じ帯にも載せる。対象が無い
            // （テキストを映していない / 打ち切られていない）ときはコントローラーが
            // トーストで返すため、こちらも常設でよい。
            MenuNode::Item(IDM_PREVIEW_LOAD_FULL),
            // 書庫のファイル名エンコーディング（#1502）。同じ「文字コードを選び直す」操作なので
            // プレビュー側の隣に置く。対象（選択中の書庫 / 今いる書庫）が無いときはコントローラー
            // 側がトーストで返すため、ここは常設でよい。
            MenuNode::Item(IDM_ARCHIVE_ENCODING),
            // 書庫のパスワード（#2177）。同じ「書庫の読み方を指定する」操作なので文字コードの隣。
            // 対象が無いときはコントローラー側がトーストで返すため常設でよい。
            MenuNode::Item(IDM_ARCHIVE_PASSWORD),
            MenuNode::Separator,
            MenuNode::Item(IDM_VIEW_APPLY_VIEWPROPS),
            // 個別設定を捨てて既定へ戻す（#1492）。一括適用の逆向きなので同じ帯へ並べる。
            MenuNode::Item(IDM_VIEW_RESET_VIEWPROPS),
        ],
    },
    MenuSection {
        title_key: "menu-tools",
        items: &[
            MenuNode::Item(IDM_TOOLS_FIND_EMPTY_FOLDERS),
            MenuNode::Item(IDM_TOOLS_FOLDER_SIZE),
            // ディスク使用量（#1481）。論理サイズの計算の隣に置く——同じ走査で占有も求める版。
            MenuNode::Item(IDM_TOOLS_FOLDER_SIZE_ON_DISK),
            // ファイルタイプサマリー（#1467）。フォルダーサイズの隣に置く——どちらも
            // 「今いる場所の量」に答えるもので、配下まで数えるかどうかだけが違う。
            MenuNode::Item(IDM_TOOLS_FILE_TYPE_SUMMARY),
            // ファイル一覧のエクスポート（#1366）。サマリーと同じ「今の一覧（またはチェック）」を
            // 対象にするので隣に置く。
            MenuNode::Item(IDM_TOOLS_EXPORT_LIST),
            MenuNode::Item(IDM_TOOLS_FIND_DUPLICATES),
            MenuNode::Item(IDM_TOOLS_FILE_VERIFY),
            // チェックサムファイル（#1391）。ファイルの検証と同じ「配布物の検証」の帯。
            MenuNode::Item(IDM_TOOLS_CREATE_CHECKSUM),
            MenuNode::Item(IDM_TOOLS_VERIFY_CHECKSUM),
            // 文字コード・改行コードの変換（#1369）。選んだファイルの中身を書き換える道具で、
            // チェックサムと同じ「選択ファイルを対象にするダイアログ起動」の帯に置く。
            MenuNode::Item(IDM_TOOLS_CONVERT_TEXT),
            // 画像の回転（#2016）。文字コード変換と同じ「選んだファイルの中身を書き換える道具」。
            MenuNode::Item(IDM_TOOLS_ROTATE_IMAGE_LEFT),
            MenuNode::Item(IDM_TOOLS_ROTATE_IMAGE_RIGHT),
            // 似た名前のフォルダーへの仕分け（#1368）。選択項目を対象にするダイアログ起動の帯に置く。
            MenuNode::Item(IDM_TOOLS_SORT_SIMILAR),
            MenuNode::Item(IDM_TOOLS_EXTERNAL_DIFF),
            MenuNode::Item(IDM_TOOLS_OPEN_TERMINAL),
            // 管理者版とエクスプローラー（#1360）。通常版の直後に置いて「同じ場所を別の
            // 開き方で」という並びにする。
            MenuNode::Item(IDM_TOOLS_OPEN_TERMINAL_ADMIN),
            MenuNode::Item(IDM_TOOLS_OPEN_IN_EXPLORER),
            MenuNode::Separator,
            // ドライブの安全な取り外し（#1495）。端末系とは性質が違う（デバイス操作）ので
            // 区切りを挟む。
            MenuNode::Item(IDM_EJECT_DRIVE),
            // フォルダーのドライブ文字へのマウントと解除（#1414）。同じ「ドライブの割り当て」の
            // 操作なので取り外しの直後に並べる。
            MenuNode::Item(IDM_MOUNT_AS_DRIVE),
            MenuNode::Item(IDM_UNMOUNT_DRIVE),
            // ネットワークドライブの割り当てと切断（#1378）。OS のネットワーク接続（`net use`）
            // のドライブ割り当てで、#1329 の接続管理（アプリ内の保存接続）とは別物。同じ
            // 「ドライブ文字の操作」なのでマウントの直後に並べる。
            MenuNode::Item(IDM_MAP_NETWORK_DRIVE),
            MenuNode::Item(IDM_DISCONNECT_NETWORK_DRIVE),
            MenuNode::Separator,
            // 分割・結合（#868）。既定のキー割当を持たないので、ここが唯一の常設の入口
            // （ほかはコマンドパレットと `[keybindings]` での任意割当）。低頻度の操作ほど
            // キーを覚えていないため、メニューから探せる場所に置く。
            MenuNode::Item(IDM_FILE_SPLIT),
            MenuNode::Item(IDM_FILE_JOIN),
            // ブロックの解除（#1373）。分割・結合と同じく既定のキー割当を持たないので、
            // メニューが唯一の常設の入口（ほかはパレットと `[keybindings]`）。
            MenuNode::Item(IDM_FILE_UNBLOCK),
            MenuNode::Separator,
            // 登録した外部ツールのランチャー（#867）。個々の登録はここに並べず、選ぶと開く
            // ポップアップへ載せる——メニューバーは起動時に 1 度だけ組み立てるので、設定を
            // 変えたのに次の起動まで反映されない状態になる。
            MenuNode::Item(IDM_TOOLS_USER_COMMANDS),
            MenuNode::Separator,
            // 通知履歴（#1411）。ヘルプ（アプリの使い方の説明）でも表示メニュー（窓の部品と
            // 表示モードのトグル帯）でもなく、単発で開く実用ダイアログの帯であるここへ置く。
            // 既定キーを持たないので、メニューが唯一の常設の入口（ほかはパレットと
            // `[keybindings]` での任意割当）。
            MenuNode::Item(IDM_TOOLS_NOTIFICATIONS),
            // ジョブ一覧（#2019）。通知履歴と同じ「単発で開く実用ダイアログ」の帯へ置く。
            // 既定キーを持たないので、メニューが唯一の常設の入口。
            MenuNode::Item(IDM_TOOLS_JOB_LIST),
            // 操作ログ（#1449）。通知履歴・ジョブ一覧と同じ「単発で開く実用ダイアログ」の帯。
            // 既定キーを持たないので、メニューが唯一の常設の入口。
            MenuNode::Item(IDM_TOOLS_OPERATION_LOG),
        ],
    },
    MenuSection {
        title_key: "menu-settings",
        items: &[
            MenuNode::Item(IDM_SETTINGS_OPEN),
            MenuNode::Separator,
            MenuNode::Item(IDM_SETTINGS_EXPORT),
            MenuNode::Item(IDM_SETTINGS_IMPORT),
        ],
    },
    MenuSection {
        title_key: "menu-help",
        items: &[
            MenuNode::Item(IDM_HELP_SHORTCUTS),
            MenuNode::Separator,
            MenuNode::Item(IDM_HELP_ABOUT),
        ],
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
    /// 宣言順の自動採番（#1158）にした今、重複は原理的に起きない。それでも残すのは、採番方式を
    /// 将来また手書きへ戻したときにこの検査が真っ先に効くようにするため。値の重複はコンパイル
    /// エラーにならず、#862 では新設の完全削除 id が [`IDM_EDIT_CUT`] と衝突して Shift+Delete が
    /// 「切り取り」を実行するという形で**実機で初めて**露見した。
    #[test]
    fn menu_ids_are_unique() {
        let mut seen: HashMap<usize, &str> = HashMap::new();
        for &(name, id) in ALL_MENU_IDS {
            if let Some(prev) = seen.insert(id, name) {
                panic!(
                    "コマンド id {id} が {prev} と {name} で重複している。\
                     id は define_menu_ids! が宣言順に振るので、値を手で書かないこと\
                     （menu.rs 冒頭の採番規約）"
                );
            }
        }
    }

    /// id が [`MENU_ID_BASE`] からの連番であること（#1158）。
    ///
    /// 「宣言順に 1 ずつ」という採番方式そのものの番人。`MenuIdIndex` の判別子に手で値を付ける
    /// などしてこの性質が崩れると、帯の上限（`shellnew_band_is_disjoint_from_other_ids`）まで
    /// 気づけないまま飛び番が入りうる。
    #[test]
    fn menu_ids_are_a_contiguous_block_from_base() {
        let expected: Vec<usize> = (MENU_ID_BASE..MENU_ID_BASE + ALL_MENU_IDS.len()).collect();
        let actual: Vec<usize> = ALL_MENU_IDS.iter().map(|&(_, id)| id).collect();
        assert_eq!(
            actual, expected,
            "id は MENU_ID_BASE から宣言順の連番であること（define_menu_ids! が振る）"
        );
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

    /// チェック状態を持つコマンド（#1266）がメニューバーに載っていること。
    ///
    /// 反映は `WM_INITMENUPOPUP` で開いたサブメニューへ `CheckMenuItem` を当てる形なので、
    /// メニューバーに無いコマンドに `checked` を付けても状態はどこにも出ない（`hmenu` に無い
    /// id への `CheckMenuItem` は no-op）。定義だけ足して掲載を忘れる、を防ぐ。
    #[test]
    fn checkable_commands_are_listed_in_the_menubar() {
        use crate::presentation::command_registry::COMMANDS;

        let listed: Vec<usize> = MENUBAR
            .iter()
            .flat_map(|s| s.items.iter())
            .filter_map(|n| match n {
                MenuNode::Item(id) => Some(*id),
                MenuNode::Separator => None,
            })
            .collect();
        // 並べ替えコマンド（#1480）はキー・パレットから呼ぶもので、メニューバー直下には載せない
        // （表示メニューの `IDM_VIEW_SORT_MENU` が開くポップアップ（`sort_menu`）にチェック付きで
        // 載る）ため、この検査の対象から外す。
        let sort_ids = [
            // グループ化の 12 基準（#2570）も `IDM_VIEW_GROUP_MENU` のポップアップ（`group_menu`）に載る。
            IDM_VIEW_GROUP_NONE,
            IDM_VIEW_GROUP_NAME,
            IDM_VIEW_GROUP_TYPE,
            IDM_VIEW_GROUP_MODIFIED,
            IDM_VIEW_GROUP_CREATED,
            IDM_VIEW_GROUP_SIZE,
            IDM_VIEW_GROUP_DATE_TAKEN,
            IDM_VIEW_GROUP_DIMENSIONS,
            IDM_VIEW_GROUP_TITLE,
            IDM_VIEW_GROUP_ARTIST,
            IDM_VIEW_GROUP_ALBUM,
            IDM_VIEW_GROUP_PAGES,
            IDM_VIEW_SORT_NAME,
            IDM_VIEW_SORT_SIZE,
            IDM_VIEW_SORT_MODIFIED,
            IDM_VIEW_SORT_CREATED,
            IDM_VIEW_SORT_TYPE,
            IDM_VIEW_SORT_ASCENDING,
            IDM_VIEW_SORT_DESCENDING,
            // 副キー（#1462）の 5 つも並べ替えポップアップのサブメニューに載る。
            IDM_VIEW_SORT_THEN_NAME,
            IDM_VIEW_SORT_THEN_SIZE,
            IDM_VIEW_SORT_THEN_MODIFIED,
            IDM_VIEW_SORT_THEN_CREATED,
            IDM_VIEW_SORT_THEN_TYPE,
            // メタデータ（#2571）の 6 + 6 つも同じサブメニューに載る。
            IDM_VIEW_SORT_DATE_TAKEN,
            IDM_VIEW_SORT_DIMENSIONS,
            IDM_VIEW_SORT_TITLE,
            IDM_VIEW_SORT_ARTIST,
            IDM_VIEW_SORT_ALBUM,
            IDM_VIEW_SORT_PAGES,
            IDM_VIEW_SORT_THEN_DATE_TAKEN,
            IDM_VIEW_SORT_THEN_DIMENSIONS,
            IDM_VIEW_SORT_THEN_TITLE,
            IDM_VIEW_SORT_THEN_ARTIST,
            IDM_VIEW_SORT_THEN_ALBUM,
            IDM_VIEW_SORT_THEN_PAGES,
        ];
        for c in COMMANDS
            .iter()
            .filter(|c| c.checked.is_some() && !sort_ids.contains(&c.id))
        {
            assert!(
                listed.contains(&c.id),
                "checked を持つコマンド id {} がメニューバーに載っていない",
                c.id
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
        let source = crate::source_of!("menu.rs");
        let strays: Vec<&str> = source
            .lines()
            .filter(|l| l.trim_start().starts_with("pub const IDM_"))
            .collect();
        assert!(
            strays.is_empty(),
            "IDM_* は define_menu_ids! の中で定義すること（マクロ外の定義は重複検査に載らない）: {strays:?}"
        );
    }

    /// 動的帯（#884 の新規作成テンプレート / #867 のユーザー定義外部コマンド / #1317 のタグ）が、
    /// `IDM_*` ともシェル帯（#797）とも、互いとも重ならないこと。
    ///
    /// 重なると、選んだ項目が無関係なコマンドとして実行される（#862 と同じ壊れ方）。帯は
    /// 動的に配るため個々の id を重複検査に載せられないので、境界で見張る。
    ///
    /// **比較は総当たり**にしてある。帯を足したときに組み合わせを書き足す形だと、足した帯だけ
    /// 検査から漏れても緑のままになる。
    #[test]
    fn command_bands_are_mutually_disjoint() {
        // (帯の名前, 先頭, 末尾)。`IDM_*` より上、シェル帯より下で、互いに重ならないこと。
        // **帯を足したらここへ 1 行足す**（下の総当たりが自動で見る）。
        let bands = [
            (
                "新規作成テンプレート帯",
                SHELLNEW_CMD_FIRST,
                SHELLNEW_CMD_LAST,
            ),
            ("ユーザー定義外部コマンド帯", USER_CMD_FIRST, USER_CMD_LAST),
            ("タグ帯", TAG_CMD_FIRST, TAG_CMD_LAST),
            (
                "ユーザー定義コマンド名指し帯",
                USER_ALIAS_CMD_FIRST,
                USER_ALIAS_CMD_LAST,
            ),
            ("文字コード帯", ENCODING_CMD_FIRST, ENCODING_CMD_LAST),
            (
                "書庫エンコーディング帯",
                ARCHIVE_ENCODING_CMD_FIRST,
                ARCHIVE_ENCODING_CMD_LAST,
            ),
            ("開くアプリ選択帯", OPEN_WITH_CMD_FIRST, OPEN_WITH_CMD_LAST),
            (
                "パターンマークのプリセット帯",
                MARK_PRESET_CMD_FIRST,
                MARK_PRESET_CMD_LAST,
            ),
            (
                "即時フィルターのプリセット帯",
                FILTER_PRESET_CMD_FIRST,
                FILTER_PRESET_CMD_LAST,
            ),
            (
                "保存したフィルター帯",
                SAVED_FILTER_CMD_FIRST,
                SAVED_FILTER_CMD_LAST,
            ),
            ("タブセット帯", TAB_SET_CMD_BASE, TAB_SET_CMD_LAST),
            (
                "カスケード宛先メニュー帯",
                CASCADE_DEST_CMD_FIRST,
                CASCADE_DEST_CMD_LAST,
            ),
            (
                "マウント先の文字帯",
                MOUNT_LETTER_CMD_FIRST,
                MOUNT_LETTER_CMD_LAST,
            ),
        ];

        for &(band, first, last) in &bands {
            assert!(first <= last, "{band} の範囲が逆転している");
            for &(name, id) in ALL_MENU_IDS {
                assert!(
                    id < first,
                    "{name} = {id} が{band}（{first:#x} 以降）に入っている"
                );
            }
            assert!(
                last < SHELL_CMD_FIRST as usize,
                "{band}がシェル帯へ踏み込んでいる"
            );
        }

        for (i, left) in bands.iter().enumerate() {
            for right in &bands[i + 1..] {
                assert!(
                    left.2 < right.1 || right.2 < left.1,
                    "{} と {} が重なっている",
                    left.0,
                    right.0
                );
            }
        }
    }

    /// マウント先の文字帯（#1414）は A..=Z の全部が id ↔ 文字で往復し、帯の外は `None`。
    ///
    /// 小文字は大文字へ読み替える。ずれると「選んだのと違うドライブ文字へマウントする」形で
    /// 現れる。
    #[test]
    fn mount_letter_band_roundtrip() {
        for letter in 'A'..='Z' {
            let id = mount_letter_cmd_id(letter).expect("A..=Z は帯に載る");
            assert_eq!(mount_letter_of_cmd(id), Some(letter));
            assert_eq!(mount_letter_cmd_id(letter.to_ascii_lowercase()), Some(id));
        }
        assert_eq!(mount_letter_cmd_id('A'), Some(MOUNT_LETTER_CMD_FIRST));
        assert_eq!(mount_letter_cmd_id('Z'), Some(MOUNT_LETTER_CMD_LAST));
        assert_eq!(mount_letter_cmd_id('1'), None);
        assert_eq!(mount_letter_cmd_id('é'), None);
        assert_eq!(mount_letter_of_cmd(MOUNT_LETTER_CMD_FIRST - 1), None);
        assert_eq!(mount_letter_of_cmd(MOUNT_LETTER_CMD_LAST + 1), None);
        assert_eq!(mount_letter_of_cmd(IDM_MOUNT_AS_DRIVE), None);
        assert_eq!(mount_letter_of_cmd(TAB_SET_CMD_BASE), None);
        assert_eq!(mount_letter_of_cmd(CASCADE_DEST_CMD_FIRST), None);
        assert_eq!(mount_letter_of_cmd(0), None);
    }

    /// タグ帯（#1317）も id ↔ index が往復すること。
    ///
    /// ずれると「メニューで選んだのと違うタグが付く」形で現れる。境界の外を `None` にするのは、
    /// `IDM_*` や別の帯の id を index として読まないため。
    #[test]
    fn tag_cmd_index_round_trips() {
        assert_eq!(tag_cmd_index(TAG_CMD_FIRST), Some(0));
        assert_eq!(tag_cmd_index(TAG_CMD_LAST), Some(TAG_CMD_CAPACITY - 1));
        assert_eq!(tag_cmd_index(TAG_CMD_FIRST - 1), None);
        assert_eq!(tag_cmd_index(TAG_CMD_LAST + 1), None);
        assert_eq!(tag_cmd_index(IDM_TAGS_MANAGE), None);
        assert_eq!(tag_cmd_index(IDM_TAGS_NEW_TEMPORARY), None);
        assert_eq!(tag_cmd_index(USER_CMD_FIRST), None);
        assert_eq!(tag_cmd_index(SHELLNEW_CMD_FIRST), None);
    }

    /// 文字コード帯（#1361）も id ↔ index が往復すること。
    ///
    /// ずれると「選んだのと違う文字コードで読み直す」形で現れる。帯の先頭は「自動判別へ戻す」
    /// なので、index 0 が候補一覧の先頭とは別物である点にも注意（対応表は
    /// `PreviewController::encoding_for_index`）。
    #[test]
    fn encoding_cmd_index_round_trips() {
        assert_eq!(encoding_cmd_index(ENCODING_CMD_FIRST), Some(0));
        assert_eq!(
            encoding_cmd_index(ENCODING_CMD_LAST),
            Some(ENCODING_CMD_CAPACITY - 1)
        );
        assert_eq!(encoding_cmd_index(ENCODING_CMD_FIRST - 1), None);
        assert_eq!(encoding_cmd_index(ENCODING_CMD_LAST + 1), None);
        assert_eq!(encoding_cmd_index(IDM_PREVIEW_ENCODING), None);
        assert_eq!(encoding_cmd_index(USER_CMD_FIRST), None);
        assert_eq!(encoding_cmd_index(TAG_CMD_FIRST), None);
        assert_eq!(encoding_cmd_index(SHELLNEW_CMD_FIRST), None);
    }

    /// 帯の広さが候補数（「自動判別」＋ [`TextEncoding::MENU_CANDIDATES`]）を収めきること（#1361）。
    ///
    /// 候補を足したときに帯を広げ忘れると、末尾の候補が黙ってポップアップから落ちる。
    ///
    /// [`TextEncoding::MENU_CANDIDATES`]: crate::application::preview::TextEncoding::MENU_CANDIDATES
    #[test]
    fn encoding_band_holds_every_candidate() {
        let needed = 1 + crate::application::preview::TextEncoding::MENU_CANDIDATES.len();
        assert!(
            needed <= ENCODING_CMD_CAPACITY,
            "文字コード候補 {needed} 件に対し帯は {ENCODING_CMD_CAPACITY} 枠しかない"
        );
    }

    /// 書庫エンコーディング帯（#1502）も id ↔ index が往復すること。
    ///
    /// ずれると「選んだのと違うコードページで書庫を読み直す」形で現れる。**文字コード帯
    /// （#1361）の id を取り違えないこと**を明示的に押さえる——この 2 本は隣り合う id 帯で、
    /// index の意味（`TextEncoding` の並び / コードページ候補の並び）が別物なので、混ざると
    /// 「1 つ隣の文字コードが選ばれる」ではなく「まったく別の表を引く」形で壊れる。
    #[test]
    fn archive_encoding_cmd_index_round_trips() {
        assert_eq!(
            archive_encoding_cmd_index(ARCHIVE_ENCODING_CMD_FIRST),
            Some(0)
        );
        assert_eq!(
            archive_encoding_cmd_index(ARCHIVE_ENCODING_CMD_LAST),
            Some(ARCHIVE_ENCODING_CMD_CAPACITY - 1)
        );
        assert_eq!(
            archive_encoding_cmd_index(ARCHIVE_ENCODING_CMD_FIRST - 1),
            None
        );
        assert_eq!(
            archive_encoding_cmd_index(ARCHIVE_ENCODING_CMD_LAST + 1),
            None
        );
        assert_eq!(archive_encoding_cmd_index(IDM_ARCHIVE_ENCODING), None);
        assert_eq!(archive_encoding_cmd_index(IDM_ARCHIVE_PASSWORD), None);
        assert_eq!(archive_encoding_cmd_index(ENCODING_CMD_FIRST), None);
        assert_eq!(archive_encoding_cmd_index(ENCODING_CMD_LAST), None);
        assert_eq!(archive_encoding_cmd_index(USER_CMD_FIRST), None);
        assert_eq!(archive_encoding_cmd_index(TAG_CMD_FIRST), None);
        assert_eq!(archive_encoding_cmd_index(SHELLNEW_CMD_FIRST), None);
        // 逆向きも見る。プレビュー側の帯読みが書庫側の id を拾わないこと。
        assert_eq!(encoding_cmd_index(ARCHIVE_ENCODING_CMD_FIRST), None);
    }

    /// 帯の広さが候補数（「既定」＋ [`archive_encoding::MENU_CANDIDATES`]）を収めきること（#1502）。
    ///
    /// 候補を足したときに帯を広げ忘れると、末尾の候補が黙ってポップアップから落ちる。
    ///
    /// [`archive_encoding::MENU_CANDIDATES`]: crate::application::archive_encoding::MENU_CANDIDATES
    #[test]
    fn archive_encoding_band_holds_every_candidate() {
        let needed = 1 + crate::application::archive_encoding::MENU_CANDIDATES.len();
        assert!(
            needed <= ARCHIVE_ENCODING_CMD_CAPACITY,
            "書庫エンコーディング候補 {needed} 件に対し帯は {ARCHIVE_ENCODING_CMD_CAPACITY} 枠しかない"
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
        // 別の動的帯（#867 / #1317）の id をテンプレートとして受け取らない。
        assert_eq!(shellnew_cmd_index(USER_CMD_FIRST), None);
        assert_eq!(shellnew_cmd_index(TAG_CMD_FIRST), None);
    }

    /// ユーザー定義外部コマンド帯（#867）も id ↔ index が往復すること。
    ///
    /// ずれると「ランチャーで選んだのと違うコマンドが起動する」形で現れる。境界の外を
    /// `None` にするのは、`IDM_*` や別の帯の id を index として読まないため。
    #[test]
    fn user_cmd_index_round_trips() {
        assert_eq!(user_cmd_index(USER_CMD_FIRST), Some(0));
        assert_eq!(user_cmd_index(USER_CMD_LAST), Some(USER_CMD_CAPACITY - 1));
        assert_eq!(user_cmd_index(USER_CMD_FIRST - 1), None);
        assert_eq!(user_cmd_index(USER_CMD_LAST + 1), None);
        assert_eq!(user_cmd_index(IDM_TOOLS_USER_COMMANDS), None);
        assert_eq!(user_cmd_index(SHELLNEW_CMD_FIRST), None);
        assert_eq!(user_cmd_index(TAG_CMD_FIRST), None);
        // 名指し帯（#1344）は「並び順 index」ではなく「エイリアスの slot」なので、
        // 取り違えると並べ替え耐性のある側と無い側が入れ替わる。
        assert_eq!(user_cmd_index(USER_ALIAS_CMD_FIRST), None);
        assert_eq!(user_cmd_index(OPEN_WITH_CMD_FIRST), None);
    }

    /// 開くアプリ選択帯（#1919）も id ↔ index が往復すること。
    ///
    /// ずれると「メニューで選んだのと違うアプリでファイルが開く」形で現れる。他の帯の id を
    /// index として読まないことも一緒に押さえる——この帯の index は**そのポップアップに
    /// 並べた候補の位置**でしかなく、別の帯の意味づけとは互換が無い。
    #[test]
    fn open_with_cmd_index_round_trips() {
        assert_eq!(open_with_cmd_index(OPEN_WITH_CMD_FIRST), Some(0));
        assert_eq!(
            open_with_cmd_index(OPEN_WITH_CMD_LAST),
            Some(OPEN_WITH_CMD_CAPACITY - 1)
        );
        assert_eq!(open_with_cmd_index(OPEN_WITH_CMD_FIRST - 1), None);
        assert_eq!(open_with_cmd_index(OPEN_WITH_CMD_LAST + 1), None);
        assert_eq!(open_with_cmd_index(USER_CMD_FIRST), None);
        assert_eq!(open_with_cmd_index(TAG_CMD_FIRST), None);
        assert_eq!(open_with_cmd_index(ARCHIVE_ENCODING_CMD_FIRST), None);
        // 未選択（0）を index 0 と読まない。`TrackPopupMenu` は「選ばれなかった」を 0 で返す。
        assert_eq!(open_with_cmd_index(0), None);
    }

    /// ユーザー定義コマンド名指し帯（#1344）も id ↔ slot が往復すること。
    ///
    /// この帯だけは index ではなく**エイリアスの slot** を運ぶ。ずれると「割り当てたキーが
    /// 別のユーザーコマンドを起動する」形で現れる——並び順に依存しない仕組みを入れた当の
    /// 目的が失われるので、境界を明示的に押さえる。
    #[test]
    fn user_alias_cmd_slot_round_trips() {
        assert_eq!(user_alias_cmd_slot(USER_ALIAS_CMD_FIRST), Some(0));
        assert_eq!(
            user_alias_cmd_slot(USER_ALIAS_CMD_LAST),
            Some(USER_ALIAS_CMD_CAPACITY - 1)
        );
        assert_eq!(user_alias_cmd_slot(USER_ALIAS_CMD_FIRST - 1), None);
        assert_eq!(user_alias_cmd_slot(USER_ALIAS_CMD_LAST + 1), None);
        assert_eq!(user_alias_cmd_slot(IDM_TOOLS_USER_COMMANDS), None);
        assert_eq!(user_alias_cmd_slot(USER_CMD_FIRST), None);
        assert_eq!(user_alias_cmd_slot(TAG_CMD_FIRST), None);
        assert_eq!(user_alias_cmd_slot(SHELLNEW_CMD_FIRST), None);
    }

    /// 同じ階層に並ぶ項目のアクセスキーが重複しないこと（#1666）。
    ///
    /// 重複しても打鍵は死なない（`find_by_mnemonic` が候補を巡回する）が、**1 回押しても実行
    /// されない**項目が生まれ、どれが選ばれるかは並び順で決まる。起票時の ja はネットワーク
    /// メニューで `M` が 3 項目（SMB 共有の管理 / Microsoft 365 ログイン / 接続先の管理）、
    /// 編集メニューで `Y` が 2 項目（やり直し / フォルダーの同期）に割り当たっていた。
    ///
    /// 見るのは [`MENUBAR`] と [`COPY_PATH_SUBMENU`]、それにツリーの余白メニュー
    /// （`TREE_BLANK_MENU_COMMANDS`、#1752 / #1468）。右クリックメニューの残りは選択や
    /// ロケーションに応じて実行時に組み立てるので、並ぶ組み合わせが静的に決まらない
    /// （「パスのコピー」とツリーの余白は条件分岐が無く常に同じ並びなので測れる、#1413）。
    /// ツリーの余白の 3 項目はメニューバーに 1 つも載らないため、ここで測らないと誰も測らない。
    /// ネットワークのログアウト項目もここには載らないが、
    /// `login_and_logout_share_their_access_key`（`i18n`）が
    /// ログインと同じ文字であることを保証するので、差し替わった姿もこの検査で覆われる。
    #[test]
    fn menubar_access_keys_are_unique_within_each_menu() {
        use crate::infrastructure::i18n::menu_access_key;
        use crate::presentation::command_registry;

        fn collect_duplicates(
            locale: &str,
            menu: &str,
            entries: &[(&str, &String)],
            out: &mut Vec<String>,
        ) -> usize {
            let mut seen: HashMap<char, &str> = HashMap::new();
            let mut measured = 0usize;
            for (key, label) in entries {
                // 表記そのもの（末尾 `(&X)` か）は i18n 側の検査が見る。ここは重複だけ。
                let Some(access_key) = menu_access_key::of(label) else {
                    continue;
                };
                measured += 1;
                let access_key = access_key.to_ascii_uppercase();
                if let Some(previous) = seen.insert(access_key, key) {
                    out.push(format!(
                        "  {locale} / {menu}: {access_key} が {previous} と {key} で重複"
                    ));
                }
            }
            measured
        }

        let labels_by_locale = menu_access_key::labels_by_locale();
        assert!(
            labels_by_locale.len() >= 2,
            "突き合わせるロケールが足りない: {:?}",
            labels_by_locale.keys().collect::<Vec<_>>()
        );

        let mut violations = Vec::new();
        let mut measured = 0usize;
        for (locale, labels) in &labels_by_locale {
            let label_of = |key: &'static str| {
                labels
                    .get(key)
                    .unwrap_or_else(|| panic!("{locale} カタログに {key} が無い"))
            };
            let titles: Vec<(&str, &String)> = MENUBAR
                .iter()
                .map(|section| (section.title_key, label_of(section.title_key)))
                .collect();
            measured += collect_duplicates(locale, "メニューバー", &titles, &mut violations);
            for section in MENUBAR {
                let items: Vec<(&str, &String)> = section
                    .items
                    .iter()
                    .filter_map(|node| match node {
                        MenuNode::Item(id) => {
                            let key = command_registry::by_id(*id)
                                .and_then(|command| command.menu_key)
                                .unwrap_or_else(|| panic!("id {id} に menu_key が無い"));
                            Some((key, label_of(key)))
                        }
                        MenuNode::Separator => None,
                    })
                    .collect();
                measured += collect_duplicates(locale, section.title_key, &items, &mut violations);
            }
            // コンテキストの「パスのコピー」サブメニュー（#1413）。フルパスの書式違い 5 種は
            // ここが唯一のメニュー掲載先で、メニューバーを見るだけでは重複を測れない。
            let submenu: Vec<(&str, &String)> = COPY_PATH_SUBMENU
                .iter()
                .filter_map(|node| match node {
                    MenuNode::Item(id) => {
                        let key = command_registry::by_id(*id)
                            .and_then(|command| command.menu_key)
                            .unwrap_or_else(|| panic!("id {id} に menu_key が無い"));
                        Some((key, label_of(key)))
                    }
                    MenuNode::Separator => None,
                })
                .collect();
            assert_eq!(submenu.len(), 9, "「パスのコピー」サブメニューの項目数");
            measured += collect_duplicates(
                locale,
                "パスのコピー（コンテキスト）",
                &submenu,
                &mut violations,
            );
            // ツリーの余白メニュー（#1752 / #1468）。ここも条件分岐が無く並びが静的に決まる
            // ——メニューバーには 1 つも載らないので、ここで測らないと誰も測らない。
            let tree_blank: Vec<(&str, &String)> =
                crate::presentation::windows::main_window_actions::TREE_BLANK_MENU_COMMANDS
                    .iter()
                    .map(|&id| {
                        let key = command_registry::by_id(id)
                            .and_then(|command| command.menu_key)
                            .unwrap_or_else(|| panic!("id {id} に menu_key が無い"));
                        (key, label_of(key))
                    })
                    .collect();
            assert_eq!(tree_blank.len(), 5, "ツリー余白メニューの項目数");
            measured += collect_duplicates(
                locale,
                "ツリーの余白（コンテキスト）",
                &tree_blank,
                &mut violations,
            );
            // タブの右クリックメニュー（#1734）。ツリー余白と同じ条件——`IDM_TAB_*` は
            // メニューバーに 1 つも載らず、並びは `TAB_MENU_ITEMS` で静的に決まるので、
            // ここで測らないと誰も測らない。
            let tab_menu: Vec<(&str, &String)> =
                crate::presentation::windows::main_window_actions::TAB_MENU_ITEMS
                    .iter()
                    .map(|item| {
                        let key = command_registry::by_id(item.command)
                            .and_then(|command| command.menu_key)
                            .unwrap_or_else(|| panic!("id {} に menu_key が無い", item.command));
                        (key, label_of(key))
                    })
                    .collect();
            assert_eq!(tab_menu.len(), 13, "タブの右クリックメニューの項目数");
            measured +=
                collect_duplicates(locale, "タブ（コンテキスト）", &tab_menu, &mut violations);
        }
        // 空回り防止。ロケールごとにメニューバー 8 + 項目 74 + サブメニュー 8 + ツリー余白 3
        // + タブ 13（#1437 で「タブ名を変更」が 1 増。「タブの色」サブメニューは
        // `TAB_MENU_ITEMS` に乗らないためここでは測らない）を測る。
        assert!(
            measured >= 192,
            "アクセスキーを {measured} 件しか測れていない（レイアウトかカタログの読み出しが壊れている）"
        );
        assert!(
            violations.is_empty(),
            "同じメニューでアクセスキーが重複している:\n{}",
            violations.join("\n")
        );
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

#[cfg(test)]
mod id_probe {
    //! 実機検証スクリプト向けのコマンド id 一覧出力（`#[ignore]`・CI 非対象）。
    //!
    //! 実機で「メニュー項目を押した」ことにするには `WM_COMMAND` を `PostMessage` するしかなく、
    //! そこには **id の実値**が要る。ところが値は宣言順の自動採番（#1158）なので、検証スクリプトへ
    //! 固定値を書くと**リベースで別のコマンドを叩く**（#1164 で実際に 121→108 とずれ、
    //! 「モーダルが出ない＝回帰」と誤読しかけた）。検証のたびにここから実値を引く。
    //!
    //! ```text
    //! cargo test --lib menu::id_probe -- --ignored --nocapture
    //! ```

    /// 全コマンド id を `名前=値` で 1 行ずつ出す。
    #[test]
    #[ignore]
    fn print_all_menu_ids() {
        for (name, id) in super::ALL_MENU_IDS {
            eprintln!("{name}={id}");
        }
    }
}
