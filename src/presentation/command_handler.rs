//! `WM_COMMAND` のディスパッチ。
//!
//! # 「宣言した表がそのままディスパッチ」（#1197）
//!
//! 各ハンドラーの分岐は [`dispatch_commands!`] が生成する。マクロは同じ入力から
//! `handle`（`match`）と、そのハンドラーが処理する id の一覧 `HANDLED_IDS` を**同時に**導くため、
//! 「表には載っているのに分岐が無い」というずれが原理的に起きない。チェーン自身も
//! [`command_chain!`] が生成し、全ハンドラーの `HANDLED_IDS` を束ねた
//! [`HANDLED_ID_TABLES`] を同じ列挙から作る（ハンドラーを足して束ね忘れる、も塞ぐ）。
//!
//! これは #1183 の再発防止。`IDM_HELP_ABOUT` は id 定義・メニューバー掲載・コマンド
//! レジストリ登録まで揃っていたのにここへ分岐が無く、**コンパイルも clippy も `cargo test` も
//! 全緑のまま、実機で「メニュー項目を押しても何も起きない」としてだけ**現れた。
//! `every_command_id_reaches_a_handler`（`tests.rs`）が `HANDLED_ID_TABLES` の網羅を見張る。
//! 検査は表を読むだけでハンドラーを一度も呼ばないので、モーダルダイアログも実ファイル操作も
//! 起きない（総当たりで実行する形は CI で復帰しなくなる）。

use crate::presentation::components::menu;
use crate::presentation::windows::window_state::{FocusedPane, WindowState};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

/// マーク（チェック）集合をそのまま対象として消費する**ファイル操作**コマンド（#1484）。
///
/// 「チェック無しで操作キーを押したときの既定動作」（[`UnmarkedAction`]）が働くのはこの表に
/// 載っている id だけ。`WM_COMMAND` はメニューバー・コマンドバー・パレット・キー割当の
/// **全部が合流する 1 点**なので、門番も表もここに 1 つで足りる——入口ごとに置くと、入口を
/// 足すたびに取りこぼしが再発する（#1672 と同じ型）。
///
/// # 何を載せるか
///
/// **マーク集合を対象に、ファイルを作る / 変える / 消す / 別の場所へ運ぶコマンド**だけ。
/// 逆に載せないのは次の 4 種類で、どれも「マークが無い＝対象が無い」と言えないもの:
///
/// - **読み取り専用**（`IDM_FILE_INFO` の情報表示・`IDM_COPY_PATH*`・重複検索・サイズ計算）。
///   止めても守るものが無く、`Nothing` を選んだ利用者が情報すら見られなくなる。
/// - **カーソル 1 件に固有**（開く・編集・ビューアー・その場改名）。対象はマーク集合ではなく
///   `NavigationController::get_focused_item` から来るので、マークの有無と関係がない。
/// - **貼り付け**（`IDM_CLIPBOARD_PASTE` / `IDM_PASTE_INTO_FOLDER`）。運ばれるのは
///   クリップボードの中身で、マーク集合ではない。
/// - **タグ**（`IDM_TAGS_*`）。ファイルの実体に触れず、同じキーでいつでも外せる。
///
/// クリップボードへの複写 / 切り取りは**載せる**。それ自体は何も壊さないが、載せないと
/// 「`C` は何も起きないのに `Ctrl+C` はカーソル行を拾う」という非対称ができる——利用者から
/// 見ればどちらも「マークせずに押した操作キー」で、区別する理由が無い。
///
/// [`UnmarkedAction`]: crate::domain::confirm_policy::UnmarkedAction
pub const MARK_CONSUMING_COMMANDS: &[(usize, MarkTarget)] = &[
    // 転送（ペイン間・階層再現・集中・別名・条件付き・除外・登録フォルダー・新しいフォルダーへ移す）
    (menu::IDM_EDIT_COPY, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_MOVE, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_CUT, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_COPY_KEEP_FOLDERS, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_MOVE_KEEP_FOLDERS, MarkTarget::FollowsFocus),
    // 集中複写（#1479）・別名（#1473）は基本形と同じ `transfer_paths_inner` から採る。
    (menu::IDM_EDIT_COPY_FLATTEN, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_MOVE_FLATTEN, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_COPY_AS, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_MOVE_AS, MarkTarget::FollowsFocus),
    // 条件付き（#1451）・除外（#1406）はポップアップ / ダイアログを投函してから採るが、門番は
    // `WM_COMMAND` の時点で効くので、止まればポップアップ / ダイアログ自体が開かない（#2271）。
    (menu::IDM_EDIT_COPY_FILTERED, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_MOVE_FILTERED, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_COPY_EXCLUDING, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_MOVE_EXCLUDING, MarkTarget::FollowsFocus),
    (menu::IDM_TRANSFER_REGISTERED_COPY, MarkTarget::FollowsFocus),
    (menu::IDM_TRANSFER_REGISTERED_MOVE, MarkTarget::FollowsFocus),
    // カスケード宛先メニュー（#1359）もポップアップを投函してから採る（#2271 と同じ）。
    (menu::IDM_TRANSFER_CASCADE_COPY, MarkTarget::FollowsFocus),
    (menu::IDM_TRANSFER_CASCADE_MOVE, MarkTarget::FollowsFocus),
    // 新しいフォルダーへ移す（#1412）は、そもそも一覧にフォーカスがあるときしか移動を提示
    // しない（`can_offer_move_into_new_dir`）ので、ツリーにフォーカスがあればマークを消費しない。
    (menu::IDM_DIR_NEW_WITH_SELECTION, MarkTarget::FollowsFocus),
    // 削除・復元
    (menu::IDM_EDIT_DELETE, MarkTarget::FollowsFocus),
    (menu::IDM_EDIT_DELETE_PERMANENT, MarkTarget::FollowsFocus),
    // 条件付き削除（#2240）も上の条件付き転送と同じくポップアップの前で止まる（#2271）。
    (menu::IDM_EDIT_DELETE_FILTERED, MarkTarget::FollowsFocus),
    // ごみ箱からの復元はマーク集合を元の場所へ**戻す**（`handle_restore_items` が
    // `get_selected_paths` を読む）。「すべて復元」と「ごみ箱を空にする」はマークを見ないので
    // 載せない——対象が選択ではなくごみ箱の中身全部で、「マークが無い」が意味を持たない。
    (menu::IDM_EDIT_RESTORE, MarkTarget::FollowsFocus),
    // クリップボードへ載せる
    (menu::IDM_CLIPBOARD_COPY, MarkTarget::FollowsFocus),
    (menu::IDM_CLIPBOARD_CUT, MarkTarget::FollowsFocus),
    // 作る / 変える
    (menu::IDM_FILE_CREATE_SHORTCUT, MarkTarget::FollowsFocus),
    (menu::IDM_FILE_CREATE_LINK, MarkTarget::FollowsFocus),
    (menu::IDM_FILE_COMPRESS, MarkTarget::FollowsFocus),
    (menu::IDM_BATCH_RENAME, MarkTarget::FollowsFocus),
    // 展開だけは**カレントが書庫の中かどうかで対象の採り方が変わる**（#1364）。
    (menu::IDM_FILE_EXTRACT, MarkTarget::ListOnlyInArchive),
    // ここから下は**フォーカスを見ない**。どれもアクティブペインの一覧から対象を採る。
    (menu::IDM_FILE_DUPLICATE, MarkTarget::ListOnly),
    // 引き上げ（#1439）は `pane_selection_entries` から採る。
    (menu::IDM_EDIT_LIFT_CONTENTS, MarkTarget::ListOnly),
    (menu::IDM_FILE_SPLIT, MarkTarget::ListOnly),
    (menu::IDM_FILE_JOIN, MarkTarget::ListOnly),
    // 属性変更・日時変更の一覧版。ツリー版は `IDM_TREE_ATTRIBUTES` / `IDM_TREE_TIMESTAMP` と
    // いう**別のコマンド**で、そちらはマークを見ないので表に載せない。
    (menu::IDM_FILE_PROPERTIES, MarkTarget::ListOnly),
    (menu::IDM_FILE_TIMESTAMP, MarkTarget::ListOnly),
    // ブロックの解除（#1373）も `collect_targets` から採る一覧版。
    (menu::IDM_FILE_UNBLOCK, MarkTarget::ListOnly),
];

/// ツリーが出ているときだけ実行するコマンド（#2742）。
///
/// どれもレジストリでは `enabled: is_tree_visible` だが、`enabled` が効くのはメニューと
/// パレットの**表示**と、`steps` の実行直前の検査（`CommandSequenceController` が列を止めて
/// トーストで知らせる）だけ。`[keybindings]` から届く実行は可否を見ない。隠れたツリーに
/// 作用すると、絞り込みは見えない入力欄へ打鍵を吸わせ（#1447 の対策が入口側で効かない）、
/// 折りたたみ・展開は終了時に `expanded_tree_nodes` へ保存されて次の起動まで残る。
/// 門番で止めたときは何も知らせない（押したキーが効かないだけ。ツリーが見えていないこと
/// 自体が理由を示している）。
///
/// 余白メニューの表（`TREE_BLANK_MENU_COMMANDS`）と今は中身が同じだが、意味は別で独立に
/// 保つ——あちらは「余白に並べる項目」、こちらは「ツリー表示中だけ実行できる項目」。
///
/// 門番は [`MARK_CONSUMING_COMMANDS`] と同じく `WM_COMMAND` の合流点に 1 つだけ置く。
/// `enabled` を実行時に評価する汎用の関門にはしない——全コマンドの実行可否が変わるうえ、
/// `command_context` が埋めない欄を読む述語を巻き込む（#1468 の罠）。表とレジストリの
/// ずれは `tree_visible_gate_matches_the_registry`（`tests.rs`）が見張る。
pub const TREE_VISIBLE_COMMANDS: &[usize] = &[
    menu::IDM_TREE_REVEAL_CURRENT,
    menu::IDM_TREE_COLLAPSE_ALL,
    menu::IDM_TREE_COLLAPSE_OTHERS,
    menu::IDM_TREE_FILTER,
    // `TreeController::toggle_lock` も入口で同じ検査を持つ（テストから直に呼ばれる経路の分）。
    menu::IDM_TREE_LOCK,
];

/// [`MARK_CONSUMING_COMMANDS`] の各コマンドが**対象をどこから採るか**（#1484）。
///
/// ツリーにフォーカスがあるときの扱いがこれで変わる。**「フォーカスがツリーなら素通り」を
/// 一律に適用してはいけない**——フォーカスを見ないコマンドまで素通りすると、ツリーを選んだ
/// まま実行した複製・分割・属性変更が一覧の未マークなカーソル行をそのまま操作する
/// （PR#1914 のレビュー指摘）。
///
/// # 分類の仕方
///
/// ハンドラーが対象を採る式を見る。`FileOperationController::get_selected_*` /
/// `selection_operation_*`（`last_focused_pane` で分岐する）なら [`FollowsFocus`]、
/// `panes[active_idx]` を直に引いて `Pane::get_selected_*` / `pane_selection_entries` を
/// 呼ぶなら [`ListOnly`]。
///
/// **コマンド 1 つに対して式が 1 つとは限らない。** ハンドラーが文脈で分岐して両方を持つなら、
/// その分岐を写した変種（[`ListOnlyInArchive`]）にする——片方だけ見て分類すると、もう片方の
/// 文脈で門番が実際の対象採取とずれる（PR#1914 の 2 巡目の指摘）。
///
/// [`FollowsFocus`]: Self::FollowsFocus
/// [`ListOnly`]: Self::ListOnly
/// [`ListOnlyInArchive`]: Self::ListOnlyInArchive
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkTarget {
    /// 対象がフォーカスに追随する。ツリーにフォーカスがあるときの対象はツリーのノードで、
    /// **マークという概念が無い**ので門番は素通りする。
    FollowsFocus,
    /// フォーカスに関係なく、対象は常にアクティブペインの一覧の選択。ツリーにフォーカスが
    /// あっても消費するのはマーク集合なので、**門番は常に効く**。
    ListOnly,
    /// **アクティブペインが書庫の中にいるときだけ**一覧固定（#1364）。
    ///
    /// 展開（`handle_extract_paths`）がこれ。カレントが書庫なら `extract_from_open_archive`
    /// へ分岐し、そこは `pane_selection_entries`＝一覧固定（ツリーは書庫の外のフォルダーを
    /// 指しうるので、あちらから引くと「展開」が別の場所のコピーに化けるため）。書庫の外では
    /// `get_selected_paths` を通るので [`FollowsFocus`] と同じ。
    ///
    /// [`FollowsFocus`]: Self::FollowsFocus
    ListOnlyInArchive,
}

/// コマンド id ごとの分岐と、その id 一覧 `HANDLED_IDS` を同じ入力から生成する（#1197）。
///
/// 呼び出し側は「id → 処理」だけを並べる。`Some(LRESULT(0))` の return は生成側が付けるため
/// 各アームには書かない（該当なしは `None` を返して次のハンドラーへ落ちる）。
///
/// ```ignore
/// dispatch_commands! {
///     /// ハンドラーの説明。
///     NetworkHandler(window, state, id_val);
///     // 固定 id ではない前処理（動的な id 帯など）は prelude へ。ここで宣言した変数は
///     // 各アームから見える。
///     prelude {
///         let active_idx = state.ui.pane_manager.active_pane_index();
///     }
///     // アームの説明は `//` で書く（`///` は match アームには付かず `unused_doc_comments` になる）。
///     menu::IDM_NET_M365_LOGIN => { Self::handle_m365_login(window, state); }
///     // 同じ処理へ合流する id は `|` で並べる（どちらも HANDLED_IDS に載る）。
///     menu::IDM_EDIT_MOVE | menu::IDM_EDIT_CUT => { Self::transfer(state, window, true); }
/// }
/// ```
///
/// `window` / `state` / `id_val` の名前を呼び出し側が渡すのは、マクロ内で作った束縛が
/// 衛生性（hygiene）により呼び出し側のトークンから見えないため。
macro_rules! dispatch_commands {
    (
        $(#[$handler_attr:meta])*
        $handler:ident($window:ident, $state:ident, $id_val:ident);
        $( prelude { $($prelude:tt)* } )?
        $( $( menu::$id:ident )|+ => $body:block )*
    ) => {
        impl $handler {
            /// このハンドラーが処理するコマンド id の一覧（#1197）。下の `handle` の `match` と
            /// 同じ入力から生成されるので、片方だけ足す/消すことができない。
            pub const HANDLED_IDS: &'static [usize] = &[$($(menu::$id,)+)*];

            $(#[$handler_attr])*
            pub fn handle(
                $window: HWND,
                $state: &mut WindowState,
                id: u32,
            ) -> Option<LRESULT> {
                let $id_val = id as usize;
                $($($prelude)*)?
                match $id_val {
                    $(
                        $(menu::$id)|+ => {
                            $body
                            Some(LRESULT(0))
                        }
                    )*
                    _ => None,
                }
            }
        }
    };
}

// `macro_rules!` の可視範囲はテキスト順なので、これを使う子モジュールの宣言は必ずこの下に置く。
pub mod auth_orchestrator;
pub mod control;
pub mod file_ops;
pub mod navigation;
pub mod network;
pub mod view;

#[cfg(test)]
mod tests;

pub struct CommandHandler;

/// id ベースのハンドラーを順に試すチェーンと、その `HANDLED_IDS` を束ねた
/// [`HANDLED_ID_TABLES`] を同じ列挙から生成する（#1197）。
///
/// 並びがそのまま優先順位。id 単位で重複が無いため実際には順序に依存しないが、先に置いた
/// ハンドラーが勝つ点は従来どおり。
///
/// コントロール通知（`ControlEventHandler`）はコマンド id ではなくコントロール ID と
/// 通知コードで分岐するため、この列挙には載せずチェーンの最後へ手で置く。
macro_rules! command_chain {
    ($($module:ident::$handler:ident),* $(,)?) => {
        /// id ベースの各ハンドラーが処理する id の一覧（#1197）。網羅検査の基準。
        pub const HANDLED_ID_TABLES: &[&[usize]] = &[$($module::$handler::HANDLED_IDS),*];

        impl CommandHandler {
            /// # Safety
            ///
            /// This function is unsafe because it handles Win32 messages which may involve raw pointers.
            pub unsafe fn handle(
                window: HWND,
                state: &mut WindowState,
                wparam: WPARAM,
                _lparam: LPARAM,
            ) -> LRESULT {
                let id = (wparam.0 as u32) & 0xFFFF;
                let code = ((wparam.0 >> 16) as u32) & 0xFFFF;

                // 隠れたツリーへ作用するコマンドの門番（#2742）。何もせず返す。
                if !Self::passes_tree_visibility_gate(state, id as usize) {
                    return LRESULT(0);
                }

                // 直前のマークの控え（#1394）。門番と同じ表・同じフォーカス判定で「この操作が
                // 一覧のマークを消費するか」を決める——別の表を持つと片方だけ直される。門番より
                // **前**に置くのは、門番がカーソル行をマークへ読み替えた後に控えると、利用者が
                // 付けていないマークを「直前のマーク」として覚えてしまうため。
                if Self::consumes_list_marks(state, id as usize) {
                    let _ = crate::presentation::windows::window_state::MarkMemoryController::capture(
                        state,
                    );
                }

                // マーク無しで操作コマンドが来たときの門番（#1484）。**チェーンより前**に置く
                // ——各ハンドラーの中で見ると、載せ忘れたハンドラーだけが素通りする。
                if !Self::passes_unmarked_gate(state, id as usize) {
                    return LRESULT(0);
                }

                $(
                    if let Some(res) = $module::$handler::handle(window, state, id) {
                        return res;
                    }
                )*

                if let Some(res) = control::ControlEventHandler::handle(window, state, id, code) {
                    return res;
                }

                LRESULT(0)
            }
        }
    };
}

command_chain! {
    navigation::NavigationHandler,
    view::ViewHandler,
    file_ops::FileOpsHandler,
    network::NetworkHandler,
}

impl CommandHandler {
    /// [`TREE_VISIBLE_COMMANDS`] のコマンドは、ツリーが出ていなければ通さない（#2742）。
    ///
    /// 見るのは `LayoutState::show_tree_view` の直読みだけ。`command_context` を組んで
    /// `enabled` を評価する形にすると、述語が読む欄の埋め方に門番が依存する（#1468）。
    fn passes_tree_visibility_gate(state: &WindowState, id: usize) -> bool {
        state.ui.layout_state.show_tree_view || !TREE_VISIBLE_COMMANDS.contains(&id)
    }

    /// マークが 1 件も無いまま [`MARK_CONSUMING_COMMANDS`] のコマンドが来たときの門番（#1484）。
    ///
    /// `false` を返したらコマンドは実行されない。**設定を解くのは、チェックが 1 件も無いと
    /// 分かってから**——マーク済みの通常経路（＝コピー・移動・削除のほぼ全部）のディスパッチに、
    /// コマンド 1 回ごとの TOML 解析を負わせない（#1917）。**消せるのはマーク済みの経路だけ**
    /// ——マークが 1 件も無いときは、既定の `Operate` を確かめるためにここで設定を解く。
    /// その手前で払うのはチェック集合の空判定 1 回で、これは `O(1)`。
    ///
    /// # 見る順序
    ///
    /// 1. 表に載っていない id は素通り（`WM_COMMAND` の大半はここで返る）。
    /// 2. [`MarkTarget::FollowsFocus`] のコマンドは、フォーカスが一覧に無ければ素通り。
    ///    ツリーの対象はノードそのもので、**マークという概念が無い**——ここを見ないと、
    ///    ツリーで押した削除が「マークが無い」で黙って死ぬ。**[`MarkTarget::ListOnly`] は
    ///    素通りさせない**。あちらの対象はフォーカスに関係なく一覧のマーク集合なので、
    ///    素通りするとツリーを選んだまま押した複製が未マークのカーソル行を複製する。
    /// 3. アクティブペインに一覧が無ければ素通り（チェック集合を問い合わせる先が無い）。
    /// 4. チェックが 1 件でもあれば素通り（＝マーク有りの通常経路）。
    /// 5. 設定を解く。
    ///
    /// `Mark` でカーソル行をチェックするのは `Space`（`IDM_SELECT_TOGGLE`）と**同じ
    /// `toggle_selection`**。チェック 0 件のときしかここへ来ないので、トグルは必ず「付ける」
    /// 側に働く。
    ///
    /// **`..` は種別で見て弾く**（`FileOpsHandler::toggle_selection_and_advance` と同じ形）。
    /// 実ビューの `on_toggle_check` も `..` を弾くが、そこに預けるとモックが弾かない分だけ
    /// テストが実ビューより優しくなる（#1104 の形）。`..` にカーソルがあるときは何もチェック
    /// せず操作も起きない＝`Nothing` と同じ結末で、これが正しい——`..` はファイル操作の
    /// 対象にならない（#1274）。
    ///
    /// カーソルは進めない。`Space` が進めるのは連続してマークを付けるためで、こちらは
    /// 「押した操作をマークに読み替える」——進めると、もう一度同じキーを押したときの対象が
    /// 目で見ている行とずれる。
    /// アクティブペインが書庫の中を開いているか（[`MarkTarget::ListOnlyInArchive`] の判定材料）。
    ///
    /// 見るのは**アクティブペインのカレント**。`handle_extract_paths` が分岐に使うのと同じ値で、
    /// フォーカスの所在とは無関係——ツリーにフォーカスがあっても、展開が書庫の中の分岐へ入るかは
    /// 一覧が今どこを開いているかで決まる。
    fn active_pane_is_in_archive(state: &WindowState) -> bool {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .is_some_and(|pane| pane.get_current_path().is_in_archive())
    }

    /// `id` が**今の文脈で**アクティブペインの一覧のマーク集合を対象に取るか。
    ///
    /// [`MARK_CONSUMING_COMMANDS`] に載っていて、かつフォーカスに追随するコマンドならフォーカスが
    /// 一覧にあるとき（ツリーにあれば対象はツリーのノード）。門番（#1484）とマークの控え（#1394）が
    /// 共有する——判定が 2 つあると、片方だけがツリー越しの操作を一覧の操作と取り違える。
    fn consumes_list_marks(state: &WindowState, id: usize) -> bool {
        let Some((_, target)) = MARK_CONSUMING_COMMANDS.iter().find(|(cmd, _)| *cmd == id) else {
            return false;
        };
        let follows_focus = match target {
            MarkTarget::FollowsFocus => true,
            MarkTarget::ListOnly => false,
            MarkTarget::ListOnlyInArchive => !Self::active_pane_is_in_archive(state),
        };
        !(follows_focus && state.ui.layout_state.last_focused_pane != FocusedPane::ListView)
    }

    fn passes_unmarked_gate(state: &mut WindowState, id: usize) -> bool {
        use crate::domain::confirm_policy::UnmarkedAction;

        if !Self::consumes_list_marks(state, id) {
            return true;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        let Some(list_view) = state
            .ui
            .pane_manager
            .panes
            .get(active_idx)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
        else {
            return true;
        };
        if list_view.has_any_checked() {
            return true;
        }
        let action = state.confirmation_policy().unmarked;
        if action == UnmarkedAction::Operate {
            return true;
        }
        if action == UnmarkedAction::Mark
            && let Some(index) = list_view.get_focused_item_index()
        {
            let is_parent_dir = usize::try_from(index)
                .ok()
                .and_then(|i| list_view.item_at(i))
                .is_some_and(|item| item.file_type == crate::domain::FileType::ParentDir);
            if !is_parent_dir {
                list_view.toggle_selection(index);
            }
        }
        false
    }
}
