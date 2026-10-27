//! コマンドの単一レジストリ（#876）。
//!
//! メニューバー（[`menu`](crate::presentation::components::menu)）・コマンドバー
//! （[`toolbar`](crate::presentation::components::toolbar)）・コマンドパレット（#42、Omnibar の
//! Command モード）が、かつて各々別々に持っていた「id → 表示名 / glyph / 検索エイリアス /
//! 有効条件」のカタログをここへ一本化する。各画面は本レジストリからメタデータと有効条件を
//! 引き、**どのコマンドをどこにどの順で並べるか**（レイアウト）だけを各画面側に持つ。
//!
//! 設定由来のユーザー定義コマンド（#1344）は静的な [`COMMANDS`] に載せられないため、
//! [`user_entries`] が別の層として持つ。パレットの候補（[`palette_candidates`]）と
//! `[keybindings]` の引き当ては両方の層をまたいで解決する。
//!
//! コマンド id（`IDM_*`）の定義自体は従来どおり
//! [`menu`](crate::presentation::components::menu) が唯一の正典で、本レジストリはそれを参照する。
//! 実行経路も不変で、各画面はクリック/選択時に `WM_COMMAND(id)` をメインウィンドウへ送り、
//! 既存の [`CommandHandler`](crate::presentation::command_handler::CommandHandler) の 5 段
//! ディスパッチへ合流する（本レジストリは実行を行わない）。

pub mod user_entries;

use crate::presentation::components::menu;
use crate::presentation::glyph_icon::glyph;
use crate::presentation::keyboard::binding::{self, Chord};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_BACK;
use windows::Win32::UI::WindowsAndMessaging::{
    CheckMenuItem, EnableMenuItem, HMENU, MENU_ITEM_FLAGS, MF_BYCOMMAND, MF_CHECKED, MF_ENABLED,
    MF_GRAYED, MF_UNCHECKED,
};

/// キー割当のフォーカス文脈。同じ chord がフォーカス位置で別コマンドになる現状を表現する
/// （#878。#1530 で [`keyboard::binding`](crate::presentation::keyboard::binding) から移設）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// リストビューにフォーカスがある。
    List,
    /// ツリービューにフォーカスがある。
    Tree,
    /// フォーカス非依存（リスト / ツリー両方）。実行先コントローラーがフォーカス
    /// （`last_focused_pane`）に応じて対象を選ぶコマンド（削除 / コピー / 移動 / 名前の変更 等）や、
    /// 表示モード・タブ操作・`L` / `\` のようにフォーカスに依らないコマンドに使う。
    Any,
}

/// ショートカット一覧（#906）でコマンドを束ねる見出し（#1530 で
/// [`keyboard::binding`](crate::presentation::keyboard::binding) から移設）。
///
/// 一覧の並びはこの enum の宣言順で、各カテゴリ内は [`COMMANDS`] の宣言順になる。
/// メニューの節・コマンドパレットの並びとは独立に、「キーを覚えるときの探しやすさ」だけで決める。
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
    /// 上のどれにも属さない入力モード・ヘルプ・ネットワーク接続。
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

/// 1 コマンドの定義。4 画面ぶんのメタデータと有効条件を 1 か所へ集約する。
///
/// `name_key` はツールバー / パレット / ツールチップで使う平文の表示名（`cmd-*`）。
/// メニューバーはニーモニック付きの別文言を使うため、掲載するコマンドは `menu_key`（`menu-*`）を
/// 併せ持つ。パレット・ツールバーに載らずメニュー専用のコマンドは `cmd-*` キーを持たないため、
/// その場合 `name_key` には `menu_key` と同じキーを入れておく（`name_key` はそれらの画面では
/// 参照されない）。
pub struct Command {
    /// コマンド id（`menu::IDM_*`）。実行時に `WM_COMMAND(id)` として送る。
    pub id: usize,
    /// コマンド名。全コマンドで**一意**な英語名で、パレットのドロップダウンにも常に併記する
    /// （#1355）。命名規約は `docs/dev/specs/operations/commands.md` 参照。
    pub name: &'static str,
    /// 表示名の i18n キー（`cmd-*`）。ツールバー / パレット / ツールチップ用。
    pub name_key: &'static str,
    /// メニュー掲載時のラベルの i18n キー（`menu-*`、ニーモニック付き）。非掲載は `None`。
    ///
    /// メニューバーだけでなく**右クリックメニュー**もここから引く（ツリー余白 #1752 /
    /// タブ #1734）。右クリックメニューが独自に文言を持つと、同じコマンドがパレットと
    /// メニューで別の名前になる。
    pub menu_key: Option<&'static str>,
    /// コマンドバーのボタングリフ（`glyph_icon::glyph`）。右クリックメニューの「パスのコピー」
    /// サブメニューもここから引く（メニューバーはアイコンを持たない）。
    ///
    /// Fluent グリフで表せないコマンドは独自アイコン（#2607。`glyph_icon` の予約帯の名札で、
    /// 原本は SVG）を持つ。`None` は「コマンドバーに置く意味が薄い」コマンドだけで、その分類は
    /// テストの `NOT_FOR_COMMAND_BAR` が持つ（#2606）。`None` のコマンドをバーに置くと仮グリフ
    /// （稲妻）になる（`toolbar::commands::glyph_for`）。
    pub glyph: Option<u16>,
    /// パレット検索用のエイリアス（[`name`](Self::name) の短縮形・別名）。0 個でもよい。
    ///
    /// コマンド名とエイリアスを合わせた語空間は**全体で一意**で、1 つの語は必ず 1 コマンドを
    /// 指す（#1355。`aliases_are_globally_unique` が見張る）。パレット非掲載は空。
    pub aliases: &'static [&'static str],
    /// コマンドパレット（#42）に掲載するか。`WM_COMMAND` 配線済みのコマンドだけ `true`。
    pub in_palette: bool,
    /// このコマンドが効くフォーカス文脈（#878 / #1530）。
    ///
    /// `config.toml` の `[keybindings]` でユーザーがキーを割り当てたとき、その chord をどの
    /// スコープへ載せるかを決める。**設定では変更できない**（chord のみ差し替え可能）。
    /// 同じキーがフォーカスで別コマンドになるのは `I` / `A` / `T` のリスト版 / ツリー版だけで、
    /// それ以外は [`Scope::Any`]——実行先コントローラーが `last_focused_pane` で対象を選ぶため。
    pub scope: Scope,
    /// ショートカット一覧（`F1`、#906）での見出し分け。
    ///
    /// **既定キーの有無に関わらず全コマンドが持つ**（#1530）。一覧に出るのは実際にキーが
    /// 割り当たっているコマンドだけなので、既定キーの無いコマンドは利用者が
    /// `[keybindings]` で割り当てた時点でこのカテゴリの節へ現れる。
    pub category: Category,
    /// 現在の文脈で実行可能か判定する純粋関数。文脈非依存のコマンドは [`always`] を指す。
    pub enabled: fn(&CommandContext) -> bool,
    /// トグルコマンドの「いま ON か」を判定する純粋関数（#1266）。トグルでないコマンドは
    /// `None`＝チェック状態を持たない（[`apply_menu_check`] は触らない）。
    ///
    /// 状態はペイン / フォルダー単位で変わるため、実行時ではなく**メニューを開くたび**に
    /// [`CommandContext`] から引き直す。コマンド実行時に更新する形だと、ペイン切替・タブ切替・
    /// フォルダー移動で表示が取り残される。
    pub checked: Option<fn(&CommandContext) -> bool>,
}

/// 実行可否とトグル状態の判定に必要な、現在の UI 状態。
///
/// 「操作対象があるか」は `Pane::get_selected_items` と同じ意味に揃える（チェック集合が空なら
/// フォーカス行が対象になる）。ここがずれるとボタンは押せるのに何も起きない／押せないのに
/// メニューからは実行できる、という不一致になる。
///
/// **例外は `..`（`ParentDir`）にフォーカスがあるとき**（#1274）。`get_selected_items` は `..` を
/// 落とす（対象が無い）が、`has_target` は真のままにする——「開く」（`X`）は `..` でも上へ移動
/// として正当に働き、その対象はここではなく `NavigationController::get_focused_item` から来る。
/// ここを偽にすると開くまでグレーになり、[`needs_target`] のポリシー（「実行できるのに押せない」
/// のほうが害が大きい）に反する。代わりに `..` 上でのファイル操作は空振りする。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommandContext {
    /// 操作対象がある（チェック済みが 1 件以上、またはフォーカス行がある）。
    pub has_target: bool,
    /// 一覧に項目がある。
    pub has_items: bool,
    /// フォーカスが**一覧**にある（ツリーではない）。
    ///
    /// [`has_target`](Self::has_target) が「対象があるか」だけを答えるのに対し、こちらは
    /// 「その対象が一覧の選択か」を分ける。ツリーの選択は 1 件でありその場所そのものなので、
    /// 「散らばった選択をまとめて新しいフォルダーへ」（#1412）のように**一覧の選択でしか
    /// 意味を持たない**コマンドはこれを見る。
    pub list_focused: bool,
    /// **一覧の**操作対象がちょうど 1 件で、それがフォルダー（#1501）。
    ///
    /// 「選んだサブフォルダーの中へ貼り付ける」のように、宛先が 1 つに定まらないと意味を持たない
    /// コマンドが見る。数え方は `Pane::get_selected_file_items` と同じ規則
    /// （チェック集合が空ならフォーカス行 1 件へフォールバックし、`..` は対象にしない）。
    ///
    /// フォーカスの所在は見ない（ツリーにフォーカスがあっても一覧の選択で立つ）。**一覧の
    /// 選択でしか意味を持たないコマンドは [`list_focused`](Self::list_focused) と併せて見ること**
    /// ——ツリーにフォーカスがあるときの利用者の対象はツリーのノードなので、一覧の選択で
    /// 実行すると対象を取り違える。
    ///
    /// 判定はチェック件数（`ItemListViewSpec::checked_count`、O(1)）と対象 1 行の種別だけを
    /// 見る。選択が動くたびに通るホットパス（#1266）なので、対象列を組む
    /// `get_selected_file_items`（全行走査）はここでは使えない。
    pub single_folder_target: bool,
    /// アクティブペインのカレントが書き込み可能（アーカイブ等の読み取り専用 FS では false）。
    pub writable: bool,
    /// **操作対象**を書き換えられる（#1328）。削除・名前の変更のように、カレントではなく
    /// 選択項目そのものを消す／書き換えるコマンドの可否。
    ///
    /// [`writable`](Self::writable) と分けているのは、対象の FS がアクティブペインのカレントと
    /// 一致するとは限らないため（ツリーにフォーカスがあるときの対象はツリーのノードで、
    /// ローカルを開いたままクラウドのノードを消す、といった正当な操作がある）。一致が確定する
    /// フォーカス（コンテンツペイン）のときだけ `writable` と同じ値を入れ、確定しないときは
    /// 真のままにする（[`needs_writable_target`] のポリシー）。
    ///
    /// 判定の源は FS の `as_writable()` だけで、「アーカイブかどうか」は見ない。#1477 で ZIP
    /// （物理書庫）が書き込み可能になり（`ArchiveFileSystem::as_writable()` が `Some`）、ここも
    /// 実行時ガードも自動的に開いた。ネストした書庫と ZIP 以外は従来どおり読み取り専用。
    pub target_writable: bool,
    /// アクティブペインの一覧の行が、カレントの FS ではなく**行ごとに実 FS を引く**一覧か。
    /// 横断集約一覧（`pinned://` / `tag://{id}`, #1644）と、Shell 一覧（`shell:Desktop` 等、
    /// ごみ箱を除く, #2408。行の実パスをローカル FS で運ぶ）の 2 つ。
    ///
    /// どちらも項目の FS はカレントの FS（読み取り専用のセクション疑似 FS／`ShellFileSystem`）
    /// ではない。つまり [`target_writable`](Self::target_writable) が偽でも
    /// **対象そのものは書き換えられる**——ツリーにフォーカスがあるときと同じ形の食い違いで、
    /// 同じ扱い（真のまま通し、実行側の最後の砦に任せる）にする。開くのは移動と削除だけ
    /// （[`needs_movable_target`] / [`needs_deletable_target`]）。Shell 一覧に限って開く
    /// 改名・引き上げは [`shell_listing`](Self::shell_listing) が受け持つ。
    ///
    /// **検索結果は含めない**。あちらの対象 FS はペインの `SearchFileSystem` そのもの
    /// （基底 FS へ委譲する）なので、`target_writable` が既に正しく答えている。
    ///
    /// 判定はカレントパスの形だけを見る（`FileOperationController::rows_resolve_own_fs`）ので、
    /// 選択が動くたびに通るホットパス（#1266）へ入れても FS には触らない。
    pub rows_resolve_own_fs: bool,
    /// アクティブペインが **Shell 一覧**（`shell:Desktop` 等、ごみ箱を除く, #2414）を開いている。
    ///
    /// [`rows_resolve_own_fs`](Self::rows_resolve_own_fs) の Shell 側だけ。行は実パスで、実行側が
    /// 全行を 1 本のローカル FS へ解くので、改名・一括改名（[`needs_renamable_target`]）と引き上げ
    /// （[`needs_liftable_target`]）も実る。横断集約一覧を含めないのは、`pinned://` の行（ピン）は
    /// 改名を断り、引き上げは宛先（行の親）が一覧ごとに定まらないため——開くと「押せるのに
    /// 警告で返る」になる。判定はパスの形だけ（`FileOperationController::is_shell_listing`）。
    pub shell_listing: bool,
    /// 選択が**同期フォルダーのルートそのもの**（#2449）。
    ///
    /// 門番 `FileOperationController::synced_root_selection` と同じ 1 本の判定（ツリーの同期節直下の
    /// ノード、または一覧フォーカスでカレントが `sync://`）。構造とパスの形だけを見るので FS は引かない
    /// （選択が動くたびに通るホットパス, #1266）。消す・動かすとクラウド側まで影響するため、門番は
    /// 移動・削除・切り取りを断る。真ならそれらを淡色にする（[`needs_movable_target`] /
    /// [`needs_deletable_target`] / [`needs_movable_source`]）。ツリーフォーカスでは `target_writable`
    /// が常に真なので、これが無いと「押せるのに断られる」になる。ピン節のノードは対象外
    /// （削除はピン解除へ振り替わる）。
    pub synced_root_target: bool,
    /// ツリーにフォーカスがあり、選択ノードが**改名できない疑似ノード**（#2461）。
    ///
    /// セクション見出し・ドライブ・クラウドルート・ピン留め・同期フォルダー項目など。改名の合流点
    /// `FileOperationController::rename_target` の拒否と同じ 1 本の述語
    /// （`FileOperationController::unrenamable_tree_selection`）で埋める。ツリーフォーカスでは
    /// `target_writable` が常に真なので、これが無いと名前の変更・一括リネームが「押せるのに
    /// 何も起きない」になる。真なら [`needs_renamable_target`] で淡色にする。
    pub unrenamable_tree_target: bool,
    /// 親フォルダーがある（ルートでは false）。
    pub has_parent: bool,
    /// Windows クリップボードに貼り付け可能なファイル（`CF_HDROP`）が載っている（#873）。
    /// `WM_CLIPBOARDUPDATE` を機に文脈を取り直すことで、他アプリのコピーにも追随する。
    pub clipboard_has_files: bool,
    /// Windows クリップボードに、ファイルとして貼り付けられるテキストか画像が載っている
    /// （スマートペースト, #1367）。ファイル（[`clipboard_has_files`](Self::clipboard_has_files)）
    /// が無いときだけ使われ、作れるのはローカルの物理フォルダーに限られる。
    pub clipboard_has_content: bool,
    /// 自前のクリップボード履歴（#1433）に 1 世代以上ある。
    pub clipboard_history_nonempty: bool,
    /// アクティブペインのカレントが**実体のあるディレクトリ**（#873）。検索結果ロケーション
    /// （#482）は複数の実フォルダーの寄せ集めで書き込み先になる実体を持たないが、
    /// `SearchFileSystem::as_writable()` は base FS へ委譲するため `writable` だけでは弾けない。
    pub has_real_dest: bool,
    /// アクティブペインのカレントが**ローカル物理フォルダー**（#882）。ショートカット
    /// （`.lnk`）はシェルのローカルパスを指す仕組みなので、クラウド／アーカイブ／疑似 FS を
    /// 開いているときは生成先にできない。`writable` では弾けない（クラウドは書き込み可）。
    pub local_dest: bool,
    /// アクティブペインのカレントが**ローカルのドライブ文字パス**（`E:\…`）にあり、そのドライブが
    /// 取り外し可能と判定済み（#1495）。ドライブの安全な取り外しの有効条件。
    ///
    /// 判定の I/O は背景スレッドが済ませたキャッシュ（`application::removable_drives`）を
    /// 読むだけで、パスの形の判定と合わせて UI スレッドで払ってよい軽さ（ホットパスで埋める）。
    pub drive_ejectable: bool,
    /// アクティブペインのカレントが**`subst` で張られたドライブ上**（`E:\…` の `E:` が
    /// `QueryDosDeviceW` で subst と判定できる, #1414）。マウント解除の有効条件。
    ///
    /// `QueryDosDeviceW` は I/O をしないので UI スレッドで払ってよい（ホットパスで埋める）。
    pub drive_is_subst: bool,
    /// アクティブペインのカレントが**ネットワークドライブ上**（`E:\…` の `E:` が
    /// `WNetGetConnectionW` で接続中か永続割り当ての未接続と引ける, #1378）。切断の有効条件。
    ///
    /// 接続情報を引くだけ（所要時間の実測は `network_drive::drive_connection` の doc。ホットパスで埋める）。
    pub drive_is_network: bool,
    /// アクティブペインのカレントが**ごみ箱の文脈**か（#1326 / #1586）。ごみ箱（シェル名前
    /// 空間）とその配下に加え、**ごみ箱を基点にした検索結果**（`search://`）でも真になる。
    ///
    /// 復元・全復元はごみ箱の中でしか意味を持たない。以前は `always` で有効だったため
    /// パレットに常時載り、通常フォルダーで実行すると（対象があれば）ごみ箱の照合に失敗した
    /// 旨のモーダル、対象が無ければ無反応、という到達不能な状態だった。
    ///
    /// 検索結果を含めるのは、**項目側からはごみ箱だと判定できない**ため（#1586）。検索結果の
    /// 項目が持つのは `C:\$Recycle.Bin\…\$R…` というローカルの物理パスで、シェル名前空間では
    /// ない。基点を見る以外に手がかりが無い。
    ///
    /// 判定はカレントパスの形だけを見る（`VirtualPath::is_recycle_bin`）ので、選択が動くたびに
    /// 通るホットパス（#1266）へ入れても FS へは触らない。
    pub in_recycle_bin: bool,
    /// アクティブペインのカレントが**検索結果**（`VirtualPath::Search`）で、かつごみ箱を
    /// 基点にしたものではない（#2261）。
    ///
    /// 複製（`needs_duplicatable_target`）だけが見る。検索結果は [`has_real_dest`](Self::has_real_dest)
    /// が偽（実体のある単一の宛先を持たない）だが、複製先は項目ごとの元の親フォルダーに決まる
    /// ため、`has_real_dest` の代わりにこちらで有効化する。ごみ箱を基点にした検索を除くのは、
    /// 複製先が導けない（`search_hit_parent` が `None` を返す）ため——押しても実行側の
    /// トースト止まりになる。
    ///
    /// 判定はカレントパスの形だけを見る（`VirtualPath::is_recycle_bin` / `Search`）ので、
    /// 選択が動くたびに通るホットパス（#1266）へ入れても FS へは触らない。
    pub in_search_view: bool,
    /// アクティブタブのナビゲーション履歴に戻り先がある（#900）。
    pub can_go_back: bool,
    /// アクティブタブのナビゲーション履歴に進み先がある（#900）。
    pub can_go_forward: bool,

    // ===== トグルコマンドの現在状態（#1266）=====
    //
    // ここから下は「実行可否」ではなく「いま ON か」を表す。メニューのチェックマークへ
    // 反映するために持つ（[`Command::checked`]）。既定（`Default`）は全て OFF。
    //
    // 埋めるのは原則 `StatusUiController::menu_command_context`（`WM_INITMENUPOPUP` 用）だけで、
    // 選択が動くたびに走る `command_context` は `false` のまま残す。隠しファイルの解決が
    // config 読み取りを伴うため、ホットパスへ入れると矢印キー 1 打ごとに UI スレッドで
    // ファイル I/O が走る。
    //
    // **例外は `tree_visible`（#1468）。** ここは `checked` だけでなく `enabled` の述語
    // （[`is_tree_visible`]）としても使われており、ホットパス側で `false` に固定すると
    // コマンドパレットの候補から該当コマンドが丸ごと消える（`palette_candidates` が
    // `(c.enabled)(ctx)` で絞るため）。**`enabled` から参照するフィールドをここへ足すときは、
    // `command_context` 側も埋めること。**
    /// ツリーペインを表示している（`IDM_VIEW_TREE`）。ウィンドウ全体の状態。
    ///
    /// チェック表示（`IDM_VIEW_TREE`）と有効条件（`tree-collapse-all` 等）の両方が見る。
    pub tree_visible: bool,
    /// ツールバー（コマンドバー）を表示している（`IDM_VIEW_TOOLBAR`、#1505）。
    /// ウィンドウ全体の状態。
    pub toolbar_visible: bool,
    /// フォルダーバーを表示している（`IDM_VIEW_FOLDER_BAR`、#1431）。
    pub folder_bar_visible: bool,
    /// ステータスバーを表示している（`IDM_VIEW_STATUS_BAR`、#1505）。ウィンドウ全体の状態。
    pub status_bar_visible: bool,
    /// アクティブコンテンツペインの表示モードがグリッド（`IDM_VIEW_GRID`、#535）。
    /// ペイン / タブ単位で変わる。
    pub grid_view: bool,
    /// アクティブペインのカレントフォルダーで隠しファイルを表示している
    /// （`IDM_VIEW_SHOW_HIDDEN`、#835）。フォルダー単位で変わる。
    pub show_hidden: bool,
    /// アクティブペインのカレントが平坦化検索（`IDM_VIEW_FLATTEN_SUBFOLDERS`、#1424）か。
    /// `menu_command_context` だけで埋める（判定はパスの形だけを見るので I/O は伴わないが、
    /// 他のトグル欄と同じ方針に揃える）。`command_context` 側は既定の `false` のままで、
    /// `enabled` から参照しない。
    pub flattened: bool,
    /// プレビューペインを表示している（`IDM_VIEW_PREVIEW`、#795）。ウィンドウ全体の状態。
    ///
    /// **プレビュータブを映しているときだけ**真（#1507）。詳細タブを映している間は
    /// [`info_pane_visible`](Self::info_pane_visible) が真になり、二つが同時に真になることはない。
    pub preview_visible: bool,
    /// 詳細ペインを表示している（`IDM_VIEW_INFO_PANE`、#1507）。ペインが開いていて、かつ
    /// 詳細タブを映しているときだけ真。
    pub info_pane_visible: bool,
    /// サイドペインを別窓で表示する設定か（`IDM_VIEW_PREVIEW_WINDOW`、#1443）。
    /// `layout_state.preview_floating`。ペインが閉じていても設定としては保たれる。
    pub preview_floating: bool,
    /// 別窓を常に最前面にする設定か（`IDM_VIEW_PREVIEW_WINDOW_TOPMOST`、#1443）。
    pub preview_window_topmost: bool,
    /// サイドペインが開いている（タブはどちらでもよい、#2611）。チェック表示用の上の 2 つと
    /// 違い**`enabled` の述語**（`switch-side-pane-tab`）が見るので、`tree_visible` と同じく
    /// ホットパスの `command_context` でも埋める（`LayoutState` の bool を読むだけ）。
    pub side_pane_open: bool,
    /// アクティブコンテンツペインのグリッドアイコンサイズ段（#883）。表示メニューの
    /// 「中/大/特大アイコン」はこの 1 つの値からラジオ的に**どれか 1 つだけ**チェックする
    /// （3 つを別々の bool にすると、同時に 2 つチェックが付く状態を型で許してしまう）。
    ///
    /// 表示モードとは独立で、詳細表示中でも段は保持される（＝チェックは「次にグリッドにした
    /// ときのサイズ」を指す）。`Default` は既定段の中。
    pub icon_size: crate::presentation::itemviews::item_list_view::IconSize,
    /// 自動更新（ディレクトリ監視）を一時停止中（`IDM_VIEW_AUTO_UPDATE`、#1375）。
    /// ウィンドウ全体の状態で、セッション限り（config へ保存しない）。
    pub auto_update_paused: bool,
    /// 継続的パス同期（ナビゲーション同期）がオン（`IDM_VIEW_NAV_SYNC`、#1432）。ウィンドウ全体の
    /// 状態で、セッション限り（config へ保存しない）。
    pub nav_sync_on: bool,
    /// ツリー選択のロック中（`IDM_TREE_LOCK`、#1898）。ウィンドウ全体の状態で、セッション限り
    /// （config へ保存しない）。余白メニューのチェック表示用。
    pub tree_locked: bool,
    /// 常時非表示パターンを一時解除中（`IDM_VIEW_SUSPEND_GLOBAL_HIDE`、#1457）。ウィンドウ全体の
    /// 状態で、セッション限り（config へ保存しない）。
    pub global_hide_suspended: bool,
    /// アクティブタブの即時フィルターが保持中（`IDM_FILTER_HOLD`、#1347）。タブ単位の状態で、
    /// セッション限り（config へ保存しない）。
    pub filter_held: bool,
    /// 保持フィルターを操作にも適用する設定（`IDM_FILTER_HOLD_SCOPE`、#2229）。設定
    /// `[filter] held_scopes_operations` から読む。config へ保存する設定値そのものなので、
    /// タブや状態を跨いで固定（[`AppConfig::held_filter_scopes_operations`]）。
    pub held_filter_scoped: bool,
    /// 2 ペイン表示中（`IDM_VIEW_DUAL_PANE`、#1496）。表示メニューの「1 ペイン表示 /
    /// 2 ペイン表示」はこの 1 つの値からラジオ的に**どちらか一方だけ**チェックする
    /// （2 つの bool にすると、同時にチェックが付く状態を型で許してしまう）。
    /// ウィンドウ全体の状態で、読み取りに FS も config も触らない。
    pub dual_pane: bool,
    /// アクティブコンテンツペインのグループ表示の基準（#880）。グループ化のポップアップ（#2570）の
    /// 「グループ化しない」と 11 の基準はこの 1 つの値からラジオ的に**どれか 1 つだけ**チェックする
    /// （`icon_size` と同じ理由で、基準ごとの bool にはしない）。
    /// `None` はグループ化しない＝`Default`。
    pub group_role: Option<crate::application::item_model::SortRole>,
    /// アクティブコンテンツペインの現在のソート（利用者から見た基準と降順か、#1480）。
    /// 並べ替えコマンドの「基準 5 つ」と「昇順/降順」はこの 1 つの値からラジオ的に
    /// それぞれ**ちょうど 1 つだけ**チェックする。`None` はビュー未初期化でチェック無し。
    pub sort: Option<crate::application::item_model::SortSpec>,
}

// ===== 有効条件の述語 =====
//
// 判定は**確実に外せる条件だけ**で行う。押せるのに何も起きないのは軽い不満で済むが、
// 実行できるのにグレーで押せないのは機能の喪失なので、迷ったら有効にする。

/// 文脈に依らず常に有効。
pub fn always(_: &CommandContext) -> bool {
    true
}
/// 操作対象があるときだけ有効（コピー / プロパティ）。
///
/// 対象を**書き換える**コマンド（削除 / 名前の変更 / 複製 …）は
/// [`needs_writable_target`] を使う。コピーがこちらに残るのは、読み取り専用の場所から
/// 取り出すコピーが正当な操作だから（アーカイブの中身を外へコピーする、が代表）。
fn needs_target(ctx: &CommandContext) -> bool {
    ctx.has_target
}
/// カレントが書き込み可能で、かつ**実体のある宛先**を持つときだけ有効
/// （新規フォルダー / 新規ファイル, #2256）。
///
/// 対象ではなく**カレント**へ書くコマンド用。対象を書き換えるコマンドは
/// [`needs_writable_target`] を使う（見るフィールドが違う）。`has_real_dest` まで見るのは
/// 検索結果ロケーション（`search://`）のため——`SearchFileSystem::as_writable()` は基底 FS へ
/// 委譲するので `writable` だけでは真になり、押せば基底 FS へ無効な正規 URL が渡って実行時に
/// 必ず失敗する（[`needs_real_dest_target`] と同じ理由）。
fn needs_writable_real_dest(ctx: &CommandContext) -> bool {
    ctx.writable && ctx.has_real_dest
}
/// 操作対象があり、かつその対象を書き換えられるときだけ有効
/// （削除 / 完全削除 / 名前の変更 / 一括リネーム / 複製 / タイムスタンプ / 移動、#1328）。
///
/// アーカイブ等の読み取り専用 FS を開いていると、これらは確認ダイアログまで進んだうえで
/// ジョブ層まで行って失敗していた。`writable`（＝カレントの可否）ではなく
/// [`CommandContext::target_writable`] を見るのが要点で、対象の FS がアクティブペインの
/// カレントと一致するとは限らないため——ツリーフォーカス時は `target_writable` が真のままに
/// なり、「実行できるのに押せない」を作らない。
///
/// **淡色表示だけがこの見送りを持つ**。実行側（`FileOperationController::writable_or_warn`）は
/// 対象と FS を一組で決める（#1545）ので、フォーカスの所在に関係なく必ず判定する。ここで
/// 同じ解決をしないのは、ノードの FS を引くにはルーターを通す必要があり、アーカイブなら実体を
/// 開くことになるため——`CommandContext` はメニューを開くたび・選択が変わるたびに作られる
/// ホットパス（#1266）で、そこに置けない。結果として、ツリーの読み取り専用ノードは淡色に
/// ならずに実行でき、警告トーストで返る。
fn needs_writable_target(ctx: &CommandContext) -> bool {
    ctx.has_target && ctx.target_writable
}
/// 操作対象があり、それを**移動できる**ときだけ有効（移動, #1644）。
///
/// [`needs_writable_target`] に**横断集約一覧を足したもの**。`pinned://` / `tag://{id}` の項目は
/// 別の場所の実体を指すので、カレントの FS（読み取り専用のセクション疑似 FS）が書き込み不可でも移動
/// できる。ここを `needs_writable_target` のままにすると、FS 横断の移動が**メニューからは
/// 永久に押せない**（D&D では効く、という食い違いになる）。
///
/// **移動と削除に足す**。リネーム・複製・タイムスタンプは対象の実 FS を引かないと可否が
/// 決まらず、実行側にも per-item に解く経路が無い——有効にしても「押せるのに警告で返る」を
/// 作るだけになる。削除は #1757 で per-item の器が入ったので
/// [`needs_deletable_target`] 側も同じ扱いにしてある。
///
/// **同期フォルダーのルートは除く**（#2449）。門番（`synced_root_selection`）が断るので、
/// [`CommandContext::synced_root_target`] が真なら淡色にする。
fn needs_movable_target(ctx: &CommandContext) -> bool {
    ctx.has_target && !ctx.synced_root_target && (ctx.target_writable || ctx.rows_resolve_own_fs)
}
/// 操作対象があり、それを**動かし元にできる**ときだけ有効（切り取り・登録フォルダーへの移動・
/// 階層メニューへの移動, #2449）。
///
/// これらは対象の FS を見ないので [`needs_target`] だったが、同期フォルダーのルートは門番が
/// 断るため、[`CommandContext::synced_root_target`] が真なら淡色にする。コピー系は対象の
/// 書き換えを伴わないので `needs_target` のまま。
fn needs_movable_source(ctx: &CommandContext) -> bool {
    needs_target(ctx) && !ctx.synced_root_target
}
/// 操作対象があり、それを**改名できる**ときだけ有効（名前の変更 / 一括リネーム, #1328 / #2414）。
///
/// [`needs_writable_target`] に **Shell 一覧**を足したもの。カレントの FS（`ShellFileSystem`）は
/// 書き込めないが、行は実パスで、実行側（`FileOperationController::rename_target`）がローカル FS へ
/// 解いて改名する。横断集約一覧は足さない（[`CommandContext::shell_listing`] の doc）。
///
/// **ツリーの疑似ノードは除く**（#2461）。合流点が断るので
/// [`CommandContext::unrenamable_tree_target`] が真なら淡色にする。
fn needs_renamable_target(ctx: &CommandContext) -> bool {
    !ctx.unrenamable_tree_target
        && (needs_writable_target(ctx) || (ctx.has_target && ctx.shell_listing))
}
/// 操作対象があり、それを**消せる**ときだけ有効（削除 / 完全削除, #1328 / #1600 / #1757）。
///
/// [`needs_writable_target`] に**ごみ箱と横断集約一覧を足したもの**。ごみ箱の項目は
/// `WritableFileSystem` を通らない（`ShellFileSystem` は `as_writable()` を持たない）が、シェルの `delete` verb で
/// 恒久削除できる——実測でごみ箱項目が持つ verb は `undelete` / `cut` / `delete` /
/// `properties` の 4 つで、SFGAO にも `SFGAO_CANDELETE` が立つ（#1564 の実測表）。
///
/// **リネームと一括リネームは [`needs_writable_target`] のまま据え置く**。`rename` verb は
/// ごみ箱項目に存在せず、有効にしても「押せるのに実らない」を作るだけになる。同じ理由で
/// 移動・複製・タイムスタンプも足さない。
///
/// ごみ箱では通常削除も恒久削除として実行する（既にごみ箱にある項目をごみ箱へ送る意味が無い。
/// Explorer も同じ）。その分岐は実行側（`FileOperationController::handle_delete_selection`）が
/// 持ち、ここは「消せるか」だけを答える。
///
/// **横断集約一覧を足すのは #1757 から**。それまでは per-item FS の削除の器が無く、有効に
/// しても「押せるのに警告で返る」だけだった。器が入った今は移動と同じ扱いで、`tag://{id}` の
/// 行は実体の削除、`pinned://` の行はピン留めの解除（#1755）へ実行側が振り分ける
/// ——どちらも押せて実る。
///
/// **同期フォルダーのルートは除く**（#2449）。門番が断るので
/// [`CommandContext::synced_root_target`] が真なら淡色にする（ピン節のノードは対象外）。
fn needs_deletable_target(ctx: &CommandContext) -> bool {
    !ctx.synced_root_target
        && (needs_writable_target(ctx)
            || needs_recycle_bin_target(ctx)
            || (ctx.has_target && ctx.rows_resolve_own_fs))
}
/// カレントが書き込み可能で実体のある宛先を持ち、**一覧の**操作対象があるときだけ有効
/// （選択項目をまとめて新しいフォルダーへ, #1412 / #2256）。
///
/// [`needs_writable_real_dest`]（作成先はカレント）に「一覧の選択がある」を足したもの。実行側の
/// `FileOperationController::can_offer_move_into_new_dir` と**同じ規則**にしてある——
/// ずれると、押せるのにチェックボックスの出ないダイアログが開く（＝素の作成と同じ結末）。
fn needs_writable_and_list_target(ctx: &CommandContext) -> bool {
    ctx.writable && ctx.has_target && ctx.list_focused && ctx.has_real_dest
}
/// フォルダーの中身を引き上げられるときだけ有効（#1439 / #2414）。
///
/// [`needs_writable_and_list_target`]（宛先はカレント）に **Shell 一覧**を足したもの。Shell 一覧の
/// カレント（`::{GUID}`）は宛先にならないが、実行側（`handle_lift_contents`）は行の親を宛先にして
/// ローカル FS で運ぶ（親が割れていれば実行時に断る）。
fn needs_liftable_target(ctx: &CommandContext) -> bool {
    needs_writable_and_list_target(ctx) || (ctx.shell_listing && ctx.has_target && ctx.list_focused)
}
/// 親フォルダーがあるときだけ有効（上へ）。
fn needs_parent(ctx: &CommandContext) -> bool {
    ctx.has_parent
}
/// 一覧に項目があるときだけ有効（すべて選択）。
fn needs_items(ctx: &CommandContext) -> bool {
    ctx.has_items
}
/// クリップボードにファイルがあり、かつ貼り付け先（アクティブペインのカレント）が実体のある
/// 書き込み可能なディレクトリのときだけ有効（クリップボードから貼り付け, #873）。
///
/// 貼り付け先は座標ではなく常にアクティブペインのカレントなので、ここでの `writable` /
/// `has_real_dest` は実際の宛先とずれない（コピー / 移動 / 削除で書き込み可否を見ない理由は
/// [`needs_writable_real_dest`] のコメントを参照）。`has_real_dest` まで見るのは、検索結果ロケーションが
/// `writable == true` になりつつ実行時には必ず拒否されるため（有効なのに押すと警告、を防ぐ）。
///
/// ファイルが無くテキストか画像だけがあるとき（スマートペースト, #1367）は、カレントが
/// ローカルの物理フォルダーのときだけ有効。中身は「新規作成」テンプレート（#884）と同じ経路で
/// ローカルへ直接書くので、クラウド／アーカイブには**原理的に**作れない（[`needs_local_dest`] と
/// 同じ「迷ったら有効にする」の例外）。
fn needs_paste(ctx: &CommandContext) -> bool {
    ctx.writable
        && ctx.has_real_dest
        && (ctx.clipboard_has_files || (ctx.clipboard_has_content && ctx.local_dest))
}
/// クリップボード履歴から貼り付け（#1433）の可否。宛先はカレントなので [`needs_paste`] と同じく
/// カレントの材料（書き込み可否・実体の有無）を見る。載せ直す世代は履歴側にあるため、
/// 実際のクリップボードの中身（`clipboard_has_files` など）は見ない。
fn needs_paste_history(ctx: &CommandContext) -> bool {
    needs_writable_real_dest(ctx) && ctx.clipboard_history_nonempty
}
/// クリップボードにファイルがあり、一覧で**ちょうど 1 件のフォルダー**を選んでいるときだけ
/// 有効（選択フォルダーへ貼り付け, #1501）。
///
/// [`needs_paste`] と違い `writable` / `has_real_dest` は**見ない**。どちらもアクティブペインの
/// **カレント**を表す材料で、このコマンドの宛先は選択フォルダー＝カレントとは別の場所だから
/// である。実際にずれるのは検索結果（`search://`）で、カレントは実体を持たない（`has_real_dest`
/// が偽）のに、行が指すフォルダーは基底 FS の実体なので**貼り付けられる**——ここでカレントの
/// 材料を見ると、押せば実る操作がグレーになる（[`needs_writable_target`] と同じポリシー）。
///
/// 宛先の FS の書き込み可否は、パスと FS を一組で解いた実行側
/// （`FileOperationController::handle_paste_into_folder` の `writable_or_warn` と
/// `evaluate_drop`）が最後の砦として見る。
///
/// テキストか画像だけのとき（スマートペースト, #1367）は、カレントがローカルの物理フォルダー
/// のときだけ有効にする。テキストはほぼ常にクリップボードにあるので、これが無いとクラウドや
/// 書庫でフォルダーを選ぶたびに「押すと必ず断られる」項目が出る。ローカルのフォルダーの子は
/// ローカルなので、カレントで決めてよい。検索結果など横断のビューでは淡色になる（行の実体が
/// ローカルでも）——その場合は宛先を開いてから貼る。宛先の最終判定は実行側
/// （`FileOperationController::paste_clipboard_content`）が持つ。
fn needs_paste_into_folder(ctx: &CommandContext) -> bool {
    (ctx.clipboard_has_files || (ctx.clipboard_has_content && ctx.local_dest))
        && ctx.list_focused
        && ctx.single_folder_target
}
/// 操作対象があり、かつカレントがローカル物理フォルダーのときだけ有効
/// （ショートカット作成, #882）。
///
/// ここで宛先の種別まで見るのは、`.lnk` がローカルパスを指す Windows シェルの仕組みで、
/// クラウド／アーカイブ／疑似 FS では**原理的に**作れないため（「迷ったら有効にする」の例外）。
/// 選択側がローカルかどうかは実行時に判定して警告トーストで返す（ツリーフォーカス時の対象や
/// pinned:// のローカルピンなど、カレントの FS だけでは決まらないため）。
fn needs_local_dest(ctx: &CommandContext) -> bool {
    ctx.has_target && ctx.local_dest
}
/// カレントがローカル物理フォルダーのときだけ有効（ターミナルをここで開く, #877）。
///
/// [`needs_local_dest`] と同じ種別の判定だが、対象は選択項目ではなく**カレントフォルダー**
/// なので `has_target` は見ない（何も選択していなくても開ける）。ローカル限定なのは、
/// ターミナルの作業ディレクトリに渡せるのが OS のファイルシステムパスだけのため
/// （クラウド／アーカイブ／疑似 FS には対応する実体が無い）。
fn needs_local_folder(ctx: &CommandContext) -> bool {
    ctx.local_dest
}
/// カレントがローカルのドライブ文字パスで、そのドライブが取り外し可能と判定済みのときだけ有効
/// （ドライブの安全な取り外し, #1495）。
fn needs_ejectable_drive(ctx: &CommandContext) -> bool {
    ctx.drive_ejectable
}
/// カレントが `subst` ドライブ上のときだけ有効（マウント解除, #1414）。
fn needs_subst_drive(ctx: &CommandContext) -> bool {
    ctx.drive_is_subst
}
/// カレントがネットワークドライブ上のときだけ有効（切断, #1378）。
fn needs_network_drive(ctx: &CommandContext) -> bool {
    ctx.drive_is_network
}
/// 操作対象があり、かつカレントが**実体のあるフォルダー**のときだけ有効
/// （ファイルの分割 / 結合, #868）。
///
/// `has_real_dest` まで見るのは検索結果ロケーション（`search://`）のため。分割・結合の出力先は
/// 常にアクティブペインのカレントで、検索結果は複数の実フォルダーの寄せ集めなので書き込み先に
/// できない。**`writable` だけでは弾けない**——`SearchFileSystem::as_writable()` は基底 FS へ
/// 委譲するので真になる（圧縮が同じ穴に落ちないのは `as_compressible()` を委譲していないから
/// で、こちらは汎用の読み書きしか使わないぶん自前で見る必要がある）。
fn needs_real_dest_target(ctx: &CommandContext) -> bool {
    ctx.has_target && ctx.has_real_dest
}
/// 操作対象があり、それを書き換えられ（[`needs_writable_target`]）、かつ複製先を持つときだけ
/// 有効（複製, #2256 / #2261）。
///
/// 複製先は通常ビューでは対象と同じフォルダー（アクティブペインのカレント）なので、
/// `has_real_dest` まで見るのは検索結果ロケーション（`search://`）が実体を持たないため
/// ——[`needs_writable_real_dest`] と同じ理由。ただし検索結果は**別の複製先を持つ**
/// （各項目の元の親フォルダー、#2261）ので、`has_real_dest` が偽でも
/// [`CommandContext::in_search_view`] が真ならここは通す。タグの横断集約（`tag://{id}`）は
/// `in_search_view` が偽のままなので、`has_real_dest` が偽の限り引き続き無効になる。
fn needs_duplicatable_target(ctx: &CommandContext) -> bool {
    needs_writable_target(ctx) && (ctx.has_real_dest || ctx.in_search_view)
}
/// ごみ箱を開いていて、かつ操作対象があるときだけ有効（復元, #1326）。
///
/// 復元の実体はシェルの `undelete` verb で、**ごみ箱名前空間の項目にしか存在しない**
/// （素のファイル項目では `E_INVALIDARG`）。通常フォルダーで実行できる余地が無いので、
/// 「迷ったら有効にする」の例外として文脈で外す。外した結果はパレットの候補から消えること
/// （#876）で、押しても何も起きないコマンドが一覧に残らなくなる。
fn needs_recycle_bin_target(ctx: &CommandContext) -> bool {
    ctx.in_recycle_bin && ctx.has_target
}
/// ごみ箱を開いているときだけ有効（すべて復元, #1326）。
///
/// 対象は一覧の選択ではなくごみ箱の全項目なので `has_target` は見ない（何も選択していなくても
/// 実行できる）。空のごみ箱で実行しても実害は無い（`has_items` を見ないのは、シェル名前空間の
/// 列挙が非同期で入る途中に押せなくなるのを避けるため）。
fn needs_recycle_bin(ctx: &CommandContext) -> bool {
    ctx.in_recycle_bin
}
/// 履歴に戻り先があるときだけ有効（戻る, #900）。履歴が空でも `prepare_go_back` は再列挙へ
/// フォールバックするので実害は無いが、押しても何も起きないボタンは出さない。
fn needs_history_back(ctx: &CommandContext) -> bool {
    ctx.can_go_back
}
/// 履歴に進み先があるときだけ有効（進む, #900）。
fn needs_history_forward(ctx: &CommandContext) -> bool {
    ctx.can_go_forward
}
/// 戻り先か進み先のどちらかがあるときだけ有効（履歴の一覧, #1389）。
fn needs_history_any(ctx: &CommandContext) -> bool {
    ctx.can_go_back || ctx.can_go_forward
}

// ===== トグル状態の述語（#1266）=====
//
// [`Command::checked`] 用。有効条件の述語と同じく `CommandContext` だけを見る純粋関数にして、
// メニュー・ツールバーのどこから引いても同じ答えになるようにする。

/// ツールバー表示中（`IDM_VIEW_TOOLBAR`、#1505）。
fn is_toolbar_visible(ctx: &CommandContext) -> bool {
    ctx.toolbar_visible
}

/// フォルダーバー表示中（`IDM_VIEW_FOLDER_BAR`、#1431）。
fn is_folder_bar_visible(ctx: &CommandContext) -> bool {
    ctx.folder_bar_visible
}
/// ステータスバー表示中（`IDM_VIEW_STATUS_BAR`、#1505）。
fn is_status_bar_visible(ctx: &CommandContext) -> bool {
    ctx.status_bar_visible
}
/// ツリー表示中（`IDM_VIEW_TREE`）。
fn is_tree_visible(ctx: &CommandContext) -> bool {
    ctx.tree_visible
}
/// グリッド表示中（`IDM_VIEW_GRID`、#535）。
fn is_grid_view(ctx: &CommandContext) -> bool {
    ctx.grid_view
}
/// 隠しファイル表示中（`IDM_VIEW_SHOW_HIDDEN`、#835）。
fn is_show_hidden(ctx: &CommandContext) -> bool {
    ctx.show_hidden
}
/// サブフォルダー平坦化中（`IDM_VIEW_FLATTEN_SUBFOLDERS`、#1424）。
fn is_flattened(ctx: &CommandContext) -> bool {
    ctx.flattened
}
/// 自動更新を一時停止中（`IDM_VIEW_AUTO_UPDATE`、#1375）。
fn is_auto_update_paused(ctx: &CommandContext) -> bool {
    ctx.auto_update_paused
}
/// 継続的パス同期がオン（`IDM_VIEW_NAV_SYNC`、#1432）。
fn is_nav_sync_on(ctx: &CommandContext) -> bool {
    ctx.nav_sync_on
}
/// ツリー選択のロック中（`IDM_TREE_LOCK`、#1898）。
fn is_tree_locked(ctx: &CommandContext) -> bool {
    ctx.tree_locked
}
/// 常時非表示パターンを一時解除中（`IDM_VIEW_SUSPEND_GLOBAL_HIDE`、#1457）。
fn is_global_hide_suspended(ctx: &CommandContext) -> bool {
    ctx.global_hide_suspended
}
/// 即時フィルターが保持中（`IDM_FILTER_HOLD`、#1347）。
fn is_filter_held(ctx: &CommandContext) -> bool {
    ctx.filter_held
}
/// 保持フィルターが操作にも適用される設定（`IDM_FILTER_HOLD_SCOPE`、#2229）。
fn is_held_filter_scoped(ctx: &CommandContext) -> bool {
    ctx.held_filter_scoped
}
/// プレビューペイン表示中（`IDM_VIEW_PREVIEW`、#795）。
fn is_preview_visible(ctx: &CommandContext) -> bool {
    ctx.preview_visible
}
/// サイドペインを別窓で表示する設定（`IDM_VIEW_PREVIEW_WINDOW`、#1443）。
fn is_preview_floating(ctx: &CommandContext) -> bool {
    ctx.preview_floating
}

/// 別窓を常に最前面にする設定（`IDM_VIEW_PREVIEW_WINDOW_TOPMOST`、#1443）。
fn is_preview_window_topmost(ctx: &CommandContext) -> bool {
    ctx.preview_window_topmost
}

/// 詳細ペイン表示中（`IDM_VIEW_INFO_PANE`、#1507）。
fn is_info_pane_visible(ctx: &CommandContext) -> bool {
    ctx.info_pane_visible
}
/// サイドペインが開いている（タブはどちらでもよい。`IDM_VIEW_SWITCH_SIDE_PANE_TAB`、#2611）。
fn is_side_pane_open(ctx: &CommandContext) -> bool {
    ctx.side_pane_open
}
/// アイコンサイズが中（`IDM_VIEW_ICON_SIZE_MEDIUM`、#883）。
fn is_icon_size_medium(ctx: &CommandContext) -> bool {
    ctx.icon_size == crate::presentation::itemviews::item_list_view::IconSize::Medium
}
/// アイコンサイズが大（`IDM_VIEW_ICON_SIZE_LARGE`、#883）。
fn is_icon_size_large(ctx: &CommandContext) -> bool {
    ctx.icon_size == crate::presentation::itemviews::item_list_view::IconSize::Large
}
/// アイコンサイズが特大（`IDM_VIEW_ICON_SIZE_EXTRA_LARGE`、#883）。
fn is_icon_size_extra_large(ctx: &CommandContext) -> bool {
    ctx.icon_size == crate::presentation::itemviews::item_list_view::IconSize::ExtraLarge
}

/// 単一ペイン表示中（`IDM_VIEW_SINGLE_PANE`、#1496）。2 ペイン版と排他。
fn is_single_pane(ctx: &CommandContext) -> bool {
    !ctx.dual_pane
}
/// 2 ペイン表示中（`IDM_VIEW_DUAL_PANE`、#1496）。単一ペイン版と排他。
fn is_dual_pane(ctx: &CommandContext) -> bool {
    ctx.dual_pane
}

/// 現在のソートの基準が `role` か（#1480）。ビュー未初期化（`None`）ではどれも偽。
fn is_sort_role(ctx: &CommandContext, role: crate::application::item_model::SortRole) -> bool {
    ctx.sort.map(|s| s.primary().0) == Some(role)
}
fn is_sort_name(ctx: &CommandContext) -> bool {
    is_sort_role(ctx, crate::application::item_model::SortRole::Name)
}
fn is_sort_size(ctx: &CommandContext) -> bool {
    is_sort_role(ctx, crate::application::item_model::SortRole::Size)
}
fn is_sort_modified(ctx: &CommandContext) -> bool {
    is_sort_role(ctx, crate::application::item_model::SortRole::ModifiedTime)
}
fn is_sort_created(ctx: &CommandContext) -> bool {
    is_sort_role(ctx, crate::application::item_model::SortRole::CreatedTime)
}
fn is_sort_type(ctx: &CommandContext) -> bool {
    is_sort_role(ctx, crate::application::item_model::SortRole::Type)
}
fn is_sort_date_taken(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::DateTaken,
        ),
    )
}
fn is_sort_dimensions(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Dimensions,
        ),
    )
}
fn is_sort_title(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Title,
        ),
    )
}
fn is_sort_artist(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Artist,
        ),
    )
}
fn is_sort_album(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Album,
        ),
    )
}
fn is_sort_pages(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::PageCount,
        ),
    )
}
fn is_sort_ascending(ctx: &CommandContext) -> bool {
    ctx.sort.map(|s| !s.primary().1) == Some(true)
}
fn is_sort_descending(ctx: &CommandContext) -> bool {
    ctx.sort.map(|s| s.primary().1) == Some(true)
}

/// 並べ替えの副キー（#1462）に `role` が含まれるか。主キーと同じ基準は含まれない（偽）。
fn is_sort_then(ctx: &CommandContext, role: crate::application::item_model::SortRole) -> bool {
    ctx.sort
        .is_some_and(|s| s.secondary().iter().any(|&(r, _)| r == role))
}
fn is_sort_then_name(ctx: &CommandContext) -> bool {
    is_sort_then(ctx, crate::application::item_model::SortRole::Name)
}
fn is_sort_then_size(ctx: &CommandContext) -> bool {
    is_sort_then(ctx, crate::application::item_model::SortRole::Size)
}
fn is_sort_then_modified(ctx: &CommandContext) -> bool {
    is_sort_then(ctx, crate::application::item_model::SortRole::ModifiedTime)
}
fn is_sort_then_created(ctx: &CommandContext) -> bool {
    is_sort_then(ctx, crate::application::item_model::SortRole::CreatedTime)
}
fn is_sort_then_type(ctx: &CommandContext) -> bool {
    is_sort_then(ctx, crate::application::item_model::SortRole::Type)
}
fn is_sort_then_date_taken(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::DateTaken,
        ),
    )
}
fn is_sort_then_dimensions(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Dimensions,
        ),
    )
}
fn is_sort_then_title(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Title,
        ),
    )
}
fn is_sort_then_artist(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Artist,
        ),
    )
}
fn is_sort_then_album(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Album,
        ),
    )
}
fn is_sort_then_pages(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::PageCount,
        ),
    )
}

/// グループ表示の基準が `role`（`None` はグループ化しない）か（#880 / #1500 / #2570）。12 項目は排他。
fn is_group_role(
    ctx: &CommandContext,
    role: Option<crate::application::item_model::SortRole>,
) -> bool {
    ctx.group_role == role
}
fn is_group_none(ctx: &CommandContext) -> bool {
    is_group_role(ctx, None)
}
fn is_group_name(ctx: &CommandContext) -> bool {
    is_group_role(ctx, Some(crate::application::item_model::SortRole::Name))
}
fn is_group_type(ctx: &CommandContext) -> bool {
    is_group_role(ctx, Some(crate::application::item_model::SortRole::Type))
}
fn is_group_modified(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::ModifiedTime),
    )
}
fn is_group_created(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::CreatedTime),
    )
}
fn is_group_size(ctx: &CommandContext) -> bool {
    is_group_role(ctx, Some(crate::application::item_model::SortRole::Size))
}
fn is_group_date_taken(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::DateTaken,
        )),
    )
}
fn is_group_dimensions(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Dimensions,
        )),
    )
}
fn is_group_title(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Title,
        )),
    )
}
fn is_group_artist(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Artist,
        )),
    )
}
fn is_group_album(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Album,
        )),
    )
}
fn is_group_pages(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::PageCount,
        )),
    )
}

/// 全コマンドの単一ソース（3 画面の和集合）。
///
/// 並びはパレットの同点タイブレーク（安定ソート）にも効くため、パレット掲載コマンドは
/// おおむね種別ごとにまとめて宣言する。
pub const COMMANDS: &[Command] = &[
    // ===== ファイル / ナビゲーション =====
    Command {
        id: menu::IDM_FILE_OPEN,
        name: "open",
        name_key: "cmd-file-open",
        menu_key: None,
        glyph: Some(glyph::OPEN),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // `A`: NextFiler 独自の属性変更ダイアログ。**Windows の「プロパティ」ではない**——
    // そちらは `I` の [`menu::IDM_FILE_INFO`]（`information`）で、`properties` の綴りも
    // あちらが持つ（#1528）。
    Command {
        id: menu::IDM_FILE_PROPERTIES,
        name: "attributes",
        name_key: "cmd-file-properties",
        menu_key: None,
        glyph: Some(glyph::PROPERTIES),
        aliases: &["attr"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_NAV_UP,
        name: "go-up",
        name_key: "cmd-nav-up",
        menu_key: None,
        glyph: Some(glyph::UP),
        // 「back」は履歴の戻る（[`menu::IDM_NAV_BACK`]、#900）へ譲る。親移動と履歴移動は
        // 別物なので、同じ語で両方が候補に出ると選び分けられない。
        aliases: &["up", "parent"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: needs_parent,
        checked: None,
    },
    // ナビゲーション履歴の戻る / 進む（#900）。入口はマウスのサイドボタン（XBUTTON1/2）・
    // キーボードの `Alt+←` / `Alt+→`（#1037）・コマンドバーのボタン（#1038）で、メニューバーには
    // 載せない（`IDM_NAV_UP` と同じくキーボード / パレット / マウス専用）。
    Command {
        id: menu::IDM_NAV_BACK,
        name: "go-back",
        name_key: "cmd-nav-back",
        menu_key: None,
        glyph: Some(glyph::BACK),
        aliases: &["back"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: needs_history_back,
        checked: None,
    },
    Command {
        id: menu::IDM_NAV_FORWARD,
        name: "go-forward",
        name_key: "cmd-nav-forward",
        menu_key: None,
        glyph: Some(glyph::FORWARD),
        aliases: &["forward"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: needs_history_forward,
        checked: None,
    },
    // ナビゲーション履歴の一覧ポップアップ（#1389）。戻る / 進むと同じくメニューバーには
    // 載せない。既定キーは `Alt+↓`（TC の `cm_DirectoryHistory` 相当）。
    Command {
        id: menu::IDM_NAV_HISTORY_LIST,
        name: "history-list",
        name_key: "cmd-nav-history-list",
        menu_key: None,
        glyph: Some(glyph::HISTORY),
        aliases: &["history", "dir-history"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: needs_history_any,
        checked: None,
    },
    // 場所へ移動（#1425）。Omnibar の `Go` モードを開く。**既定キーは無い**——#1379 の原則 1
    // （空きがあっても配らない）に従い、パレットと `[keybindings]` から呼ぶ。登録フォルダーの
    // 一覧（`Ctrl+B`）は管理 UI と転送先の選択を兼ねるので置き換えない。ドライブは必ず 1 台は
    // あるので `always`。メニューバーには載せない。
    Command {
        id: menu::IDM_NAV_GO_TO_PLACE,
        name: "go-to-place",
        name_key: "cmd-nav-go-to-place",
        menu_key: None,
        glyph: Some(glyph::GO_TO),
        aliases: &["places", "jump"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // 前後の有効ドライブへの巡回（#1491）。メニューバーには載せない（履歴の戻る / 進むと同じく
    // キーボード / パレット専用）。ドライブが 1 台でも行き先はあるので `always`。
    // 既定キーは `Ctrl+←` / `Ctrl+→`（あふw と同じ）。矢印は素通し集合なので**完全一致レーン**
    // （#1575 の `intercept_exact_in_view`）でだけ横取りされ、単押しの矢印や `Shift+↑` の範囲選択は
    // 巻き込まない。`Ctrl` 段は「修飾キー + 英字は恒久予約」（#1379 の原則 2）の対象外で、
    // 空きキー一覧（#1381）の定義域にも入らないため、稀少な単押し / `Shift` 段を消費しない。
    // 既定キーは持たない（F1 のチートシートもツールチップも実効表から導く）。
    Command {
        id: menu::IDM_NAV_PREV_DRIVE,
        name: "prev-drive",
        name_key: "cmd-nav-prev-drive",
        menu_key: None,
        glyph: None,
        aliases: &["drive-prev", "previous-drive"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NAV_NEXT_DRIVE,
        name: "next-drive",
        name_key: "cmd-nav-next-drive",
        menu_key: None,
        glyph: None,
        aliases: &["drive-next"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // 2 ペインのパス同期（#869）。メニューバーには載せない（ペインモード切替の `1` / `2` と同じく
    // キーボード / パレット専用）。単一ペイン時は実行しても警告トーストで済むため、`CommandContext`
    // にペイン数を持たせず `always` にする（迷ったら有効にする方針）。
    Command {
        id: menu::IDM_PANE_SYNC_TO_OTHER,
        name: "sync-to-other",
        name_key: "cmd-pane-sync-to-other",
        menu_key: None,
        glyph: Some(glyph::SYNC_TO_OTHER),
        aliases: &["sync-pane", "sync-other"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PANE_SYNC_FROM_OTHER,
        name: "sync-from-other",
        name_key: "cmd-pane-sync-from-other",
        menu_key: None,
        glyph: Some(glyph::SYNC_FROM_OTHER),
        aliases: &["sync-self", "sync-active"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // 左右ペインの表示内容の交換（#1393）。同期 2 件と同じくメニューバーには載せず、パレットと
    // `[keybindings]` から実行する。**既定キーは持たない**——Issue 本文の `Ctrl+U` 案は
    // #2585 でユーザーコマンドのランチャーが使うことになり、空きから別のキーを充てることも
    // 原則 1（使用頻度で選び、空いているからでは配らない）で採らないと判断した。
    Command {
        id: menu::IDM_PANE_SWAP,
        name: "swap-panes",
        name_key: "cmd-pane-swap",
        menu_key: None,
        glyph: Some(glyph::SWAP),
        aliases: &["swap", "exchange"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // カーソル位置のフォルダーをもう一方のペインで開く（#1496）。同期 3 件と同じくペインの
    // コマンドなのでここへ並べ、メニューバーには載せない（掲載先は一覧 / ツリーの右クリックで、
    // そちらは押した行が対象になる形で組む）。既定キーは持たない——#1379 の原則どおり、
    // 空いているからでは配らない。
    //
    // `enabled` を `needs_target` に留める理由は [`menu::IDM_TAB_OPEN_IN_NEW_TAB`] と同じ。
    // `CommandContext` は対象がフォルダーかを持たず、厳密に絞ると選択のたびに種類を引く
    // ことになる。フォルダーでなければ空振りするだけで害は無い。
    Command {
        id: menu::IDM_PANE_OPEN_IN_OTHER,
        name: "open-in-other-pane",
        name_key: "cmd-pane-open-in-other",
        menu_key: None,
        glyph: Some(glyph::DUAL_PANE),
        aliases: &["other-pane", "open-other"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: needs_target,
        checked: None,
    },
    // 対ペインへのフォーカス一発切替（#1404）。既定キーは `F6`——Windows 共通の「ペイン間
    // 移動」キーであり、ファンクション段（#1379 の拡張余地）から採れるうえ、フォーカス切替は
    // パス同期（`O` = [`menu::IDM_PANE_SYNC_TO_OTHER`]）より頻度が高い操作という判断。
    // 左右絶対指定の 2 件は派生形なので、#1379 の原則 1（使用頻度で選ぶ・空きだから配らない）
    // により既定キーを配らない。
    Command {
        id: menu::IDM_PANE_FOCUS_OTHER,
        name: "focus-other-pane",
        name_key: "cmd-pane-focus-other",
        menu_key: None,
        glyph: None,
        aliases: &["switch-pane", "other-pane-focus"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PANE_FOCUS_LEFT,
        name: "focus-left-pane",
        name_key: "cmd-pane-focus-left",
        menu_key: None,
        glyph: None,
        aliases: &["left-pane"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PANE_FOCUS_RIGHT,
        name: "focus-right-pane",
        name_key: "cmd-pane-focus-right",
        menu_key: None,
        glyph: None,
        aliases: &["right-pane"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_NEW_WINDOW,
        name: "new-window",
        name_key: "cmd-file-new-window",
        menu_key: Some("menu-file-new-window"),
        glyph: Some(glyph::NEW_WINDOW),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_EXIT,
        name: "exit",
        name_key: "cmd-file-exit",
        menu_key: Some("menu-file-exit"),
        glyph: None,
        aliases: &["quit"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // ===== 編集 =====
    Command {
        id: menu::IDM_EDIT_COPY,
        name: "copy",
        name_key: "cmd-edit-copy",
        menu_key: Some("menu-edit-copy"),
        glyph: Some(glyph::COPY),
        aliases: &["cp"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE,
        name: "move",
        name_key: "cmd-edit-move",
        menu_key: Some("menu-edit-move"),
        glyph: Some(glyph::MOVE),
        // 移動は出所の削除を伴うため、読み取り専用の場所からは行えない（#1328）。同じ状況でも
        // コピーは行えるので、そちらは `needs_target` のまま。横断集約一覧（`pinned://`）は
        // カレントの FS が読み取り専用でも対象は移動できる（#1644）。
        aliases: &["mv"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // 階層再現コピー / 移動（#1645。PPx `-keepdir` 相当）。宛先の下に、一覧が載せた所在
    // （`FileItem::relative_dir`）でサブフォルダーを切ってから運ぶ。所在を持つのは再帰列挙の
    // 一覧（検索結果）だけで、通常のフォルダーでは `copy` / `move` と同じ結果になる。
    //
    // **`Scope::List` にしてある。** 所在は一覧の項目が持つもので、ツリーの選択には無い
    // （そこで実行しても素のコピーになる）ため、`[keybindings]` で割り当てた chord は一覧に
    // フォーカスがあるときだけ効かせる。
    //
    // **`scope` はパレットの掲載条件ではない**（#1479 の実機検証で確認）。`palette_candidates`
    // が見るのは `in_palette` と `enabled` だけで、`scope` を読むのは
    // [`keyboard::binding`](crate::presentation::keyboard::binding) のキー束縛表だけ。
    // ツリーにフォーカスがあっても対象があれば候補に出る——`copy` / `move` と同じ扱いで、
    // 選んだ結果が素のコピーになるだけ。ここに「ツリーでは出さない」と書いてあった間、
    // それを確かめるテストは 1 本も無かった。
    //
    // **メニューバーには載せない**（`menu_key: None`）。既定のキー割当も持たない——
    // 空きがあっても配らないのが #1379 以降の方針で、必要なら `[keybindings]` で割り当てる。
    Command {
        id: menu::IDM_EDIT_COPY_KEEP_FOLDERS,
        name: "copy-keep-folders",
        name_key: "cmd-edit-copy-keep-folders",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["copy-keepdir"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE_KEEP_FOLDERS,
        name: "move-keep-folders",
        name_key: "cmd-edit-move-keep-folders",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["move-keepdir"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // 集中複写 / 集中移動（#1479。あふw の Shift+W 小物メニュー相当）。一覧が載せた所在を
    // 名前の頭へ畳み、宛先の直下へ運ぶ。上の階層再現と**同じ選択・同じ収集で配置だけが違う**
    // ので、`scope` も `enabled` も揃えてある——片方だけ候補に出る / 片方だけ chord が効く、
    // という状況があると、利用者は「どちらを選べるか」で配置を推測することになる。
    // `scope` が効くのはキー束縛だけで、パレットの掲載条件ではない（上の注記を参照）。
    //
    // メニューバーには載せず、既定のキー割当も持たない（#1379 の方針）。
    Command {
        id: menu::IDM_EDIT_COPY_FLATTEN,
        name: "copy-flatten",
        name_key: "cmd-edit-copy-flatten",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["copy-flat"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE_FLATTEN,
        name: "move-flatten",
        name_key: "cmd-edit-move-flatten",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["move-flat"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // 別名でコピー / 移動（#1473）。対象は 1 件だけで、2 件以上は入口（`handle_transfer_as`）が
    // 断る。`scope` は `copy` と同じ `Any`（ツリーの 1 ノードも対象になる）。メニューバー無し・
    // 既定キー無し（#1379 以降の方針）。
    Command {
        id: menu::IDM_EDIT_COPY_AS,
        name: "copy-as",
        name_key: "cmd-edit-copy-as",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["copy-rename"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE_AS,
        name: "move-as",
        name_key: "cmd-edit-move-as",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["move-rename"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // 条件付きコピー / 移動（#1451。DOpus のフィルター付き操作相当）。保存したフィルター
    // （`[[saved_filters]]`）をポップアップで選び、フォルダーの配下は一致するファイルだけを
    // 階層を保って、直接選んだファイルは一致するものだけを反対ペインへ運ぶ。`scope` と
    // `enabled` は `copy` / `move` に揃える（ツリーのノードも対象になる）。メニューバー無し・
    // 既定キー無し（#1379 以降の方針）。
    Command {
        id: menu::IDM_EDIT_COPY_FILTERED,
        name: "copy-filtered",
        name_key: "cmd-edit-copy-filtered",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["copy-with-filter"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE_FILTERED,
        name: "move-filtered",
        name_key: "cmd-edit-move-filtered",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["move-with-filter"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // 除外してコピー / 移動（#1406）。その場で打った除外パターン（`;` 区切り、末尾 `/` で
    // フォルダー限定）で、一致しないものだけを反対ペインへ運ぶ。`scope` と `enabled` は
    // `copy` / `move` に揃える（ツリーのノードも対象になる）。メニューバー無し・既定キー無し
    // （#1379 以降の方針）。
    Command {
        id: menu::IDM_EDIT_COPY_EXCLUDING,
        name: "copy-excluding",
        name_key: "cmd-edit-copy-excluding",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["copy-with-exclude"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE_EXCLUDING,
        name: "move-excluding",
        name_key: "cmd-edit-move-excluding",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["move-with-exclude"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // 条件付き削除（#2240。DOpus のフィルター付き削除相当）。保存したフィルター
    // （`[[saved_filters]]`）をポップアップで選び、一致するファイルだけをごみ箱へ送る
    // （フォルダー自体は消さない）。メニューバー無し・既定キー無し（#1379 以降の方針）。
    Command {
        id: menu::IDM_EDIT_DELETE_FILTERED,
        name: "delete-filtered",
        name_key: "cmd-edit-delete-filtered",
        menu_key: None,
        glyph: Some(glyph::DELETE),
        aliases: &["delete-with-filter"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_deletable_target,
        checked: None,
    },
    // フォルダーの中身を引き上げ（#1439）。対象は**一覧の選択だけ**（ツリーのノードは対象に
    // しない）で、宛先はカレントなので `needs_writable_and_list_target`（#1412 と同じ）。
    Command {
        id: menu::IDM_EDIT_LIFT_CONTENTS,
        name: "lift-contents",
        name_key: "cmd-edit-lift-contents",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["lift", "move-content-up", "unnest"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_liftable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_DELETE,
        name: "delete",
        name_key: "cmd-edit-delete",
        menu_key: Some("menu-edit-delete"),
        glyph: Some(glyph::DELETE),
        aliases: &["del", "rm", "remove", "trash"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_deletable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_DELETE_PERMANENT,
        name: "delete-permanent",
        name_key: "cmd-edit-delete-permanent",
        menu_key: Some("menu-edit-delete-permanent"),
        glyph: Some(glyph::DELETE),
        aliases: &["wipe", "shred"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_deletable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_RENAME,
        name: "rename",
        name_key: "cmd-edit-rename",
        menu_key: Some("menu-edit-rename"),
        glyph: Some(glyph::RENAME),
        aliases: &["ren"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_renamable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_BATCH_RENAME,
        name: "batch-rename",
        name_key: "cmd-batch-rename",
        menu_key: Some("menu-batch-rename"),
        glyph: Some(glyph::RENAME),
        // `F2` / `R` は選択数で単一/一括を分岐する `IDM_EDIT_RENAME` に束縛されており、本コマンドは
        // 常に一括ダイアログを開く明示経路。専用の既定キーは持たない。
        aliases: &["bulk-rename", "bulk"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_renamable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_CLIPBOARD_COPY,
        name: "clipboard-copy",
        name_key: "cmd-clipboard-copy",
        menu_key: Some("menu-clipboard-copy"),
        glyph: Some(glyph::COPY),
        // 既定のキーは `Ctrl+C`（#2587）。ツリーでは、ツリーで選んだノードが対象になる。
        aliases: &["clip-copy", "os-copy"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_CLIPBOARD_CUT,
        name: "clipboard-cut",
        name_key: "cmd-clipboard-cut",
        menu_key: Some("menu-clipboard-cut"),
        glyph: Some(glyph::CUT),
        // 既定のキーは `Ctrl+X`（#2587）。対象は `Ctrl+C`（`clipboard-copy`）と同じ。
        aliases: &["clip-cut", "os-cut", "cut"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_movable_source,
        checked: None,
    },
    // ファイル一括作成（#2678）。テンプレートからの新規作成（#884）と同じくローカルの物理
    // フォルダーにしか作れないので、淡色の条件もカレントの種別まで見る（`needs_local_folder`）。
    // 選択は使わない。既定キーは持たない（#1379 方針）。
    Command {
        id: menu::IDM_FILE_BULK_CREATE,
        name: "bulk-create",
        name_key: "cmd-bulk-create",
        menu_key: Some("menu-bulk-create"),
        glyph: Some(glyph::NEW_FILE),
        aliases: &["new-files", "bulk-new", "filenewex"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_folder,
        checked: None,
    },
    // ショートカット（`.lnk`）作成（#882）。生成先はアクティブペインのカレントで、Ctrl+Shift
    // ドロップ（#590）と同じジョブ・同じ命名規則へ合流する。
    Command {
        id: menu::IDM_FILE_CREATE_SHORTCUT,
        name: "create-shortcut",
        name_key: "cmd-create-shortcut",
        menu_key: Some("menu-create-shortcut"),
        glyph: Some(glyph::LINK),
        // 既定のキー割当は持たない（#2587 では配らなかった。#2584 §4 の原則 1：頻度の高いものだけ）。
        aliases: &["shortcut", "link", "lnk"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_dest,
        checked: None,
    },
    // リンク（シンボリックリンク / ハードリンク / ジャンクション）作成（#1342）。宛先は反対
    // ペインを初期値に入力ダイアログで訊くので、有効条件は「対象がある」だけ。出所・宛先が
    // ローカルかは実行側の門番が見て、外れていれば理由をトーストで返す（`local_dest` は
    // アクティブペインの**カレント**の判定で、ここでは宛先でも出所でもない）。
    Command {
        id: menu::IDM_FILE_CREATE_LINK,
        name: "create-link",
        name_key: "cmd-create-link",
        menu_key: Some("menu-create-link"),
        glyph: Some(glyph::LINK),
        // 既定のキー割当は持たない（#2587 では配らなかった。#2584 §4 の原則 1：頻度の高いものだけ）。
        // `link` は `create-shortcut` が先に持っている（#882）ので、ここでは重ねない。
        aliases: &["symlink", "hardlink", "junction", "mklink"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // パス文字列のテキストコピー（#863）。上の 2 件がファイルの実体を載せるのに対し、
    // こちらは `CF_UNICODETEXT` に文字列だけを載せる。
    Command {
        id: menu::IDM_COPY_PATH,
        name: "copy-path",
        name_key: "cmd-copy-path",
        menu_key: Some("menu-copy-path"),
        glyph: Some(glyph::COPY),
        // 既定のキー割当を持たない（#1288）。かつての `V` は #855 で登録ビューアー
        // （`IDM_FILE_VIEW`）へ明け渡した。`[keybindings]` の `copy_path` で割り当て直せ、
        // ツールチップと「…」の表記は実効束縛表から導かれるので割り当てに追随する（#2372）。
        aliases: &["full-path", "path"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_NAME,
        name: "copy-name",
        name_key: "cmd-copy-name",
        menu_key: Some("menu-copy-name"),
        glyph: Some(glyph::COPY),
        // 同上（#1288）。かつての `Shift+V` は `V`（ビューアー）への修飾フォールバックになった。
        aliases: &["file-name"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_PARENT_PATH,
        name: "copy-parent-path",
        name_key: "cmd-copy-parent-path",
        menu_key: Some("menu-copy-parent-path"),
        glyph: Some(glyph::COPY),
        // 既定のキー割当を持たないコマンド（#863）。英字キーは 1 文字あたり単独と `Shift+` の
        // 2 枠しか無く（#863 の当時。`Shift`+英字は #2585 からインクリメンタルサーチの起動）、
        // フルパスと名前のみで `V` / `Shift+V` を使い切るため、こちらはメニュー / パレット専用にする。
        aliases: &["copy-folder-path", "folder-path", "dir-path"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // フルパスのコピーの書式違い（#1413）。対象は `IDM_COPY_PATH` と同じで綴りだけが違う。
    //
    // **有効条件はすべて `needs_target`**（上の 3 件と同じ）。「ローカルの物理パスのときだけ」
    // へ絞りたくなるが、絞る材料が無い——`CommandContext::local_dest` は**アクティブペインの
    // カレント**であって対象ではなく、ツリーにフォーカスがあるときは別の場所を指す。8.3 に
    // 至っては `GetShortPathNameW` が実在確認を伴うため、`WM_INITMENUPOPUP` から選択件数ぶん
    // 叩くと到達不能な共有で UI スレッドが止まる（#881）。このレジストリの方針
    //（「実行できるのにグレーは機能の喪失なので迷ったら有効にする」）どおり有効のままにし、
    // 変換できない対象は基底表現へ倒して結果側で知らせる。
    Command {
        id: menu::IDM_COPY_PATH_QUOTED,
        name: "copy-path-quoted",
        name_key: "cmd-copy-path-quoted",
        menu_key: Some("menu-copy-path-quoted"),
        glyph: Some(glyph::COPY),
        aliases: &["quoted-path", "quote"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_PATH_FORWARD_SLASH,
        name: "copy-path-forward-slash",
        name_key: "cmd-copy-path-forward-slash",
        menu_key: Some("menu-copy-path-forward-slash"),
        glyph: Some(glyph::COPY),
        aliases: &["forward-slash", "slash-path", "unix-path"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_PATH_DOUBLE_BACKSLASH,
        name: "copy-path-double-backslash",
        name_key: "cmd-copy-path-double-backslash",
        menu_key: Some("menu-copy-path-double-backslash"),
        glyph: Some(glyph::COPY),
        aliases: &["double-backslash", "escaped-path"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_PATH_EXTENDED,
        name: "copy-path-extended",
        name_key: "cmd-copy-path-extended",
        menu_key: Some("menu-copy-path-extended"),
        glyph: Some(glyph::COPY),
        aliases: &["long-path", "verbatim-path"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_PATH_SHORT,
        name: "copy-path-short",
        name_key: "cmd-copy-path-short",
        menu_key: Some("menu-copy-path-short"),
        glyph: Some(glyph::COPY),
        aliases: &["short-path", "8dot3"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // フォルダー構造のコピー（#1365）。**選択が無くてもカレント配下全体を対象にできる**ので
    // `needs_target` ではなく `always`（`export-list` と同じ。対象が無いときはトーストで返す）。
    Command {
        id: menu::IDM_COPY_DIR_TREE,
        name: "copy-dir-tree",
        name_key: "cmd-copy-dir-tree",
        menu_key: Some("menu-copy-dir-tree"),
        glyph: Some(glyph::COPY),
        aliases: &["copy-folder-tree", "dir-tree"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_CLIPBOARD_PASTE,
        name: "clipboard-paste",
        name_key: "cmd-clipboard-paste",
        menu_key: Some("menu-clipboard-paste"),
        glyph: Some(glyph::PASTE),
        // 既定のキーは `Ctrl+V`（#2587）。宛先はツリーでも一覧でもアクティブペインのカレント
        // （メニューと同じ）。
        aliases: &["clip-paste", "paste"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_paste,
        checked: None,
    },
    // 選択サブフォルダーへの直接貼り付け（#1501）。カレントへ貼る [`IDM_CLIPBOARD_PASTE`] との
    // 違いは宛先だけで、そこから先は同じ実装を通る。
    Command {
        id: menu::IDM_PASTE_INTO_FOLDER,
        name: "paste-into-folder",
        name_key: "cmd-paste-into-folder",
        menu_key: Some("menu-paste-into-folder"),
        glyph: Some(glyph::PASTE),
        // 既定のキー割当は持たない。素の貼り付けは `Ctrl+V`（#2587）を得たが、#2587 では
        // 配らなかった（#2584 §4 の原則 1：頻度の高いものだけ）。宛先違いの変種へ空きを
        // 充てる場面ではない。
        // `[keybindings]` の `paste-into-folder` で割り当てられる。
        aliases: &["paste-into", "paste-to-folder"],
        in_palette: true,
        // 一覧の選択でしか意味を持たない（ツリーの選択はその場所そのもの）。
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_paste_into_folder,
        checked: None,
    },
    // クリップボード履歴から貼り付け（#1433）。世代の一覧ポップアップを開く。
    Command {
        id: menu::IDM_CLIPBOARD_PASTE_HISTORY,
        name: "clipboard-paste-history",
        name_key: "cmd-clipboard-paste-history",
        menu_key: Some("menu-clipboard-paste-history"),
        glyph: Some(glyph::PASTE),
        // 既定のキー割当は持たない（#1379 の方針。#2587 では配らなかった：#2584 §4 の原則 1）。
        aliases: &["paste-history", "clipboard-history"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_paste_history,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_SELECT_ALL,
        name: "select-all",
        name_key: "cmd-edit-select-all",
        menu_key: Some("menu-edit-select-all"),
        glyph: Some(glyph::SELECT_ALL),
        // 既定のキーは `Ctrl+A`（#2587。#1288 から #2587 まではキーを持たなかった）。`Home` は
        // 全選択トグル（`IDM_SELECT_ALL_TOGGLE`、全選択 ⇄ 全解除）の束縛で、トグルしないこのコマンドとは
        // 別物（`menu.rs` 参照）。`FileOpsHandler` が `WM_COMMAND(IDM_EDIT_SELECT_ALL)` を配線済み
        // （#677）のためパレットにも載せる。有効条件は `needs_items` なので、項目のある文脈でだけ
        // 候補に現れる。
        //
        // scope は `List`（#2587 で `Any` から変えた）。実行先は常にアクティブペインの一覧を全選択
        // するので、ツリーで効かせると見えていない一覧の選択だけが変わる。キー（`Ctrl+A`）と
        // マウスジェスチャはツリーでは引かない。メニュー・コマンドバー・パレットは scope を見ない。
        aliases: &["all"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // パターン一括マーク（#860）。3 つとも `FileOpsHandler` が配線済みなのでパレットにも載せる。
    // 有効条件は `needs_items`（項目のある文脈でのみ意味を持つ）。
    Command {
        id: menu::IDM_MARK_PATTERN,
        name: "mark-pattern",
        name_key: "cmd-mark-pattern",
        menu_key: Some("menu-mark-pattern"),
        glyph: Some(glyph::MARK),
        aliases: &["mark", "glob", "wildcard"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // 名前付きプリセット（#1487）。登録が 0 件でもハンドラーがトーストで知らせるため、
    // 有効条件は他のマーク系と同じ `needs_items` に揃える。
    Command {
        id: menu::IDM_MARK_PATTERN_PRESET,
        name: "mark-pattern-preset",
        name_key: "cmd-mark-pattern-preset",
        menu_key: Some("menu-mark-pattern-preset"),
        glyph: Some(glyph::MARK),
        aliases: &["preset"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_PATTERN_TOGGLE,
        name: "mark-pattern-toggle",
        name_key: "cmd-mark-pattern-toggle",
        menu_key: Some("menu-mark-pattern-toggle"),
        glyph: Some(glyph::MARK),
        // #1525 で既定キー `End` を手放した。
        aliases: &["remark"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_INVERT,
        name: "mark-invert",
        name_key: "cmd-mark-invert",
        menu_key: Some("menu-mark-invert"),
        glyph: Some(glyph::MARK_INVERT),
        aliases: &["invert"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // マーク復元（#1394）。既定キーは持たない（#1379 原則1「空いているからといって配らない」）。
    Command {
        id: menu::IDM_MARK_RESTORE,
        name: "mark-restore",
        name_key: "cmd-mark-restore",
        menu_key: Some("menu-mark-restore"),
        glyph: Some(glyph::MARK_RESTORE),
        aliases: &["restore-selection", "reselect"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // 範囲マーク（#1346）。既定キーは持たない。
    Command {
        id: menu::IDM_MARK_TO_END,
        name: "mark-to-end",
        name_key: "cmd-mark-to-end",
        menu_key: Some("menu-mark-to-end"),
        glyph: None,
        aliases: &["mark-below"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_TO_START,
        name: "mark-to-start",
        name_key: "cmd-mark-to-start",
        menu_key: Some("menu-mark-to-start"),
        glyph: None,
        aliases: &["mark-above"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_RANGE_FROM_LAST,
        name: "mark-range-from-last",
        name_key: "cmd-mark-range-from-last",
        menu_key: Some("menu-mark-range-from-last"),
        glyph: None,
        aliases: &["mark-range"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // 同種マーク（#1459 M2）。既定キーは持たない。
    Command {
        id: menu::IDM_MARK_SAME_EXTENSION,
        name: "mark-same-extension",
        name_key: "cmd-mark-same-extension",
        menu_key: Some("menu-mark-same-extension"),
        glyph: Some(glyph::MARK_SAME_EXTENSION),
        aliases: &["similar", "same-ext"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_SAME_BASENAME,
        name: "mark-same-basename",
        name_key: "cmd-mark-same-basename",
        menu_key: Some("menu-mark-same-basename"),
        glyph: Some(glyph::MARK_SAME_BASENAME),
        aliases: &["similar-base", "same-base"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // 逆ペインへのマーク転写（#1459 M3）。2 ペイン表示でなければハンドラーが toast で知らせる
    // ため、有効条件はフォルダー比較マークと同じ `needs_items` に揃える。
    Command {
        id: menu::IDM_MARK_COPY_TO_OTHER,
        name: "mark-copy-to-other",
        name_key: "cmd-mark-copy-to-other",
        menu_key: Some("menu-mark-copy-to-other"),
        glyph: Some(glyph::MARK_COPY_TO_OTHER),
        aliases: &["sourcetodest", "mark-to-other"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_COPY_FROM_OTHER,
        name: "mark-copy-from-other",
        name_key: "cmd-mark-copy-from-other",
        menu_key: Some("menu-mark-copy-from-other"),
        glyph: Some(glyph::MARK_COPY_FROM_OTHER),
        aliases: &["desttosource", "mark-from-other"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // フォルダー比較マーク（#861）。2 ペイン表示でなければハンドラーが toast で知らせるため、
    // 有効条件は他のマーク系と同じ `needs_items` に揃える。
    Command {
        id: menu::IDM_COMPARE_MARK,
        name: "compare-mark",
        name_key: "cmd-compare-mark",
        menu_key: Some("menu-compare-mark"),
        glyph: Some(glyph::COMPARE_MARK),
        // #1525 で既定キー `W` を手放した（理由は `mark-pattern-toggle` の注記と同じ）。
        aliases: &["diff", "compare-folders"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // フォルダーの同期（#940）。選択ではなくフォルダー全体が対象なので、選択の有無に依らず
    // 常に有効。2 ペイン表示でなければハンドラーが toast で知らせる（比較マークと同じ扱い）。
    Command {
        id: menu::IDM_FOLDER_SYNC,
        name: "sync-folders",
        name_key: "cmd-folder-sync",
        menu_key: Some("menu-folder-sync"),
        glyph: Some(glyph::SYNC_FOLDER),
        aliases: &["mirror"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // 空フォルダーの検索（#941）。現在フォルダー配下が対象なので選択の有無に依らず常に有効。
    // 基底がローカルフォルダーでなければ（クラウド等）ナビゲーションが通常のエラーになる。
    // 同じ制約を持つ検索モード起動（[`menu::IDM_OMNIBAR_SEARCH`]）と扱いを揃える。
    Command {
        id: menu::IDM_TOOLS_FIND_EMPTY_FOLDERS,
        name: "find-empty-folders",
        name_key: "cmd-find-empty-folders",
        menu_key: Some("menu-find-empty-folders"),
        glyph: Some(glyph::FIND_EMPTY_FOLDERS),
        aliases: &["empty", "cleanup"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // 保存したフィルターで検索する（#1451）。ポップアップから選んだ条件でその場から
    // `search://` へ移動する。メニューには載せず（`menu_key: None`）、コマンドパレットと
    // `[keybindings]` から呼ぶ——`find-empty-folders` と同じく既定キーは割り当てない。
    Command {
        id: menu::IDM_SEARCH_SAVED_FILTER,
        name: "search-saved-filter",
        name_key: "cmd-search-saved-filter",
        menu_key: None,
        glyph: Some(glyph::FILTER),
        aliases: &["saved-search", "find-preset"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // ファイル検証（#643）。選択ファイルが対象なので `needs_target`。FS の別（ローカル /
    // アーカイブ内 / クラウド / 接続型）では絞らない——`open_read` はどれも実装しており、
    // 読めない FS はディレクトリしか持たないので実行時に「対象のファイルが無い」で落ちる。
    Command {
        id: menu::IDM_TOOLS_FILE_VERIFY,
        name: "verify-file",
        name_key: "cmd-file-verify",
        menu_key: Some("menu-file-verify"),
        glyph: Some(glyph::VERIFY),
        aliases: &["hash", "checksum", "sha256", "md5", "digest", "signature"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // チェックサムファイルの作成・一括検証（#1391）。既定キーは持たない（#1379 方針）。
    // alias の `checksum` は verify-file が持つので取らない（名前の部分一致でパレットには出る）。
    // FS の別では絞らず、書けない場所・検索結果は実行時にトーストで断る。
    Command {
        id: menu::IDM_TOOLS_CREATE_CHECKSUM,
        name: "create-checksum",
        name_key: "cmd-create-checksum",
        menu_key: Some("menu-create-checksum"),
        glyph: Some(glyph::CHECKSUM),
        aliases: &["sfv", "crc-create"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_TOOLS_VERIFY_CHECKSUM,
        name: "verify-checksum",
        name_key: "cmd-verify-checksum",
        menu_key: Some("menu-verify-checksum"),
        glyph: Some(glyph::VERIFY_CHECKSUM),
        aliases: &["sfv-check", "crc-check"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // テキストの文字コード・改行コードの一括変換（#1369）。既定キーは持たない（#1379 の方針）。
    // 場所の可否（書けない FS・書庫・検索結果など）は FS で絞らず、実行時にトーストで断る。
    Command {
        id: menu::IDM_TOOLS_CONVERT_TEXT,
        name: "convert-text",
        name_key: "cmd-convert-text",
        menu_key: Some("menu-convert-text"),
        glyph: Some(glyph::TEXT_ENCODING),
        aliases: &["chgtxt", "encoding"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // 画像ファイルそのものの回転（#2016）。既定キーは持たない（#1379 の方針）。場所の可否
    // （ローカル以外・書庫・検索結果）と対象外の形式は実行時にトーストで断る。名前に
    // `image` を入れるのは、プレビュー内の表示だけの回転（`preview-rotate-*`、別名
    // `rotate-left` / `rotate-right`）と取り違えないため。
    Command {
        id: menu::IDM_TOOLS_ROTATE_IMAGE_LEFT,
        name: "rotate-image-left",
        name_key: "cmd-rotate-image-left",
        menu_key: Some("menu-rotate-image-left"),
        glyph: Some(glyph::ROTATE_IMAGE_LEFT),
        aliases: &["rotate-file-left"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_TOOLS_ROTATE_IMAGE_RIGHT,
        name: "rotate-image-right",
        name_key: "cmd-rotate-image-right",
        menu_key: Some("menu-rotate-image-right"),
        glyph: Some(glyph::ROTATE_IMAGE_RIGHT),
        aliases: &["rotate-file-right"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // 似た名前のフォルダーへの自動仕分けコピー / 移動（#1368）。既定キーは持たない（#1379 の方針）。
    // 場所の可否（検索結果などの合成ビュー・ツリー側のフォーカス）は実行時にトーストで断る。
    Command {
        id: menu::IDM_TOOLS_SORT_SIMILAR,
        name: "sort-similar",
        name_key: "cmd-sort-similar",
        menu_key: Some("menu-sort-similar"),
        glyph: Some(glyph::SORT_SIMILAR),
        aliases: &["similarcopy", "auto-sort"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // 差分ツールで比較（#1382）。対象は両ペインのカーソル／マークから決まるので、淡色の条件は
    // `needs_target` 止まり（config を読まない＝#1266 のホットパス対策。対象不足・未設定は
    // 実行時にトーストで伝える）。alias に `diff`（compare-mark）・`merge`（join）は使えず、
    // `winmerge` は利用者のユーザーコマンド例に使われるため内蔵が奪わない。
    Command {
        id: menu::IDM_TOOLS_EXTERNAL_DIFF,
        name: "compare-files",
        name_key: "cmd-compare-files",
        menu_key: Some("menu-compare-files"),
        glyph: Some(glyph::COMPARE_FILES),
        aliases: &["external-diff"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // フォルダーサイズ計算（#39）。選択項目が対象なので `needs_target`。FS の別では絞らない
    // （`list_directory` はどの FS も実装している）。
    Command {
        id: menu::IDM_TOOLS_FOLDER_SIZE,
        name: "folder-size",
        name_key: "cmd-folder-size",
        menu_key: Some("menu-folder-size"),
        glyph: Some(glyph::SIZE),
        aliases: &["du", "calc-size"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // ディスク使用量の計算（#1481）。占有サイズはローカルのファイルをハンドルで開かないと
    // 取れない（クラウド／アーカイブ／疑似 FS には対応する実体が無い）ので `needs_local_dest`。
    // カレント（宛先）判定を流用しているのは意図。占有は物理フォルダーの中でだけ測る。検索結果
    // （`search://`）は項目が実ファイルでも対象にしない——寄せ集めの合計に占有を併記する需要より、
    // 判定を単純に保つほうを取った。
    Command {
        id: menu::IDM_TOOLS_FOLDER_SIZE_ON_DISK,
        name: "folder-size-on-disk",
        name_key: "cmd-folder-size-on-disk",
        menu_key: Some("menu-folder-size-on-disk"),
        glyph: Some(glyph::SIZE),
        aliases: &["disk-usage"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_dest,
        checked: None,
    },
    // ファイルタイプサマリー（#1467）。**選択が無くても今の一覧を数える**ので `always`
    // （選択があればそちらを既定の対象にするだけで、選択は必須ではない）。列挙済みの項目を
    // 畳むだけなので FS の別でも絞らない。
    Command {
        id: menu::IDM_TOOLS_FILE_TYPE_SUMMARY,
        name: "file-type-summary",
        name_key: "cmd-file-type-summary",
        menu_key: Some("menu-file-type-summary"),
        glyph: Some(glyph::SUMMARY),
        aliases: &["types", "extensions", "ext", "breakdown"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // ファイル一覧のエクスポート（#1366）。ファイルタイプサマリーと同じく**チェックが無ければ
    // 今の一覧全体**を対象にするので `always`。列挙済みの項目を書き出すので FS の別でも絞らない
    // （再帰で降りられない一覧ではダイアログ側で再帰だけを無効にする）。
    Command {
        id: menu::IDM_TOOLS_EXPORT_LIST,
        name: "export-list",
        name_key: "cmd-export-list",
        menu_key: Some("menu-export-list"),
        glyph: Some(glyph::EXPORT),
        aliases: &["csv", "tsv", "export"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // 重複ファイルの検索（#879）。**選択が無くても現在フォルダー配下を探す**ので `always`
    // （選択フォルダーがあればそれを起点にするだけで、選択は必須ではない）。FS の別では
    // 絞らない——`list_directory` と `open_read` があれば通り、持たない疑似 FS では走査の
    // 起点でエラーになって通常のエラー通知に乗る。
    Command {
        id: menu::IDM_TOOLS_FIND_DUPLICATES,
        name: "find-duplicates",
        name_key: "cmd-find-duplicates",
        menu_key: Some("menu-find-duplicates"),
        glyph: Some(glyph::FIND_DUPLICATES),
        aliases: &["duplicates", "dupes", "dedupe", "identical"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // ターミナルをここで開く（#877）。カレントフォルダーが対象なので選択の有無に依らないが、
    // 作業ディレクトリに渡せる実体を持つローカル（UNC 共有を含む）でのみ有効。
    Command {
        id: menu::IDM_TOOLS_OPEN_TERMINAL,
        name: "open-terminal",
        name_key: "cmd-open-terminal",
        menu_key: Some("menu-open-terminal"),
        glyph: Some(glyph::TERMINAL),
        aliases: &["terminal", "console", "shell", "powershell", "wt", "cmd"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_folder,
        checked: None,
    },
    // 管理者としてターミナルをここで開く（#1360）。有効条件は通常版と同じ——「昇格できるか」は
    // 押してみるまで分からず（UAC はポリシーでも変わる）、ここで先読みしても外れる。
    Command {
        id: menu::IDM_TOOLS_OPEN_TERMINAL_ADMIN,
        name: "open-terminal-admin",
        name_key: "cmd-open-terminal-admin",
        menu_key: Some("menu-open-terminal-admin"),
        glyph: Some(glyph::OPEN_TERMINAL_ADMIN),
        aliases: &["admin-terminal", "elevated", "runas", "sudo"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_folder,
        checked: None,
    },
    // ドライブの安全な取り外し（#1495）。対象はカレントフォルダーのあるドライブ。ローカルの
    // ドライブ文字パスで、背景で「取り外し可能」と判定済みのときだけ有効（判定はキャッシュを読む
    // だけで、UI スレッドで I/O はしない）。
    Command {
        id: menu::IDM_EJECT_DRIVE,
        name: "eject-drive",
        name_key: "cmd-eject-drive",
        menu_key: Some("menu-eject-drive"),
        glyph: Some(glyph::EJECT),
        aliases: &["eject", "safely-remove"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_ejectable_drive,
        checked: None,
    },
    // フォルダーのドライブ文字へのマウント（`subst` 相当, #1414）。対象はカレントフォルダーで、
    // `DefineDosDeviceW` に渡せるのは OS のファイルシステムパスだけなのでローカル限定。
    Command {
        id: menu::IDM_MOUNT_AS_DRIVE,
        name: "mount-as-drive",
        name_key: "cmd-mount-as-drive",
        menu_key: Some("menu-mount-as-drive"),
        glyph: Some(glyph::MOUNT_AS_DRIVE),
        aliases: &["subst", "mount", "map-drive-letter"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_folder,
        checked: None,
    },
    // マウントの解除（#1414）。カレントが subst ドライブ上のときだけ有効。誰が張った subst でも
    // 外せる（記録を持たない）。
    Command {
        id: menu::IDM_UNMOUNT_DRIVE,
        name: "unmount-drive",
        name_key: "cmd-unmount-drive",
        menu_key: Some("menu-unmount-drive"),
        glyph: Some(glyph::UNMOUNT_DRIVE),
        aliases: &["unsubst", "unmount"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_subst_drive,
        checked: None,
    },
    // ネットワークドライブの割り当てと切断（#1378）。OS のネットワーク接続（`net use`）で、
    // #1329 の接続管理（アプリ内の保存接続）とは別物。割り当ては OS 標準のダイアログに任せる。
    // `connections` の別名に `disconnect` があるので、切断の別名に `disconnect` 単体は使わない。
    Command {
        id: menu::IDM_MAP_NETWORK_DRIVE,
        name: "map-network-drive",
        name_key: "cmd-map-network-drive",
        menu_key: Some("menu-map-network-drive"),
        glyph: Some(glyph::MAP_DRIVE),
        aliases: &["net-use", "map-drive"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_DISCONNECT_NETWORK_DRIVE,
        name: "disconnect-network-drive",
        name_key: "cmd-disconnect-network-drive",
        menu_key: Some("menu-disconnect-network-drive"),
        glyph: Some(glyph::DISCONNECT_DRIVE),
        aliases: &["net-use-delete", "disconnect-drive"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_network_drive,
        checked: None,
    },
    // エクスプローラーで開く（#1360）。ターミナルと同じくカレントフォルダーが対象で、
    // `explorer.exe` へ渡せるのは OS のファイルシステムパスだけなのでローカル限定。
    Command {
        id: menu::IDM_TOOLS_OPEN_IN_EXPLORER,
        name: "open-in-explorer",
        name_key: "cmd-open-in-explorer",
        menu_key: Some("menu-open-in-explorer"),
        glyph: Some(glyph::FOLDER),
        aliases: &["explorer", "file-explorer", "reveal", "open-folder"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_folder,
        checked: None,
    },
    // ユーザー定義外部コマンドのランチャー（#867）。ここで開くのはポップアップだけなので
    // 常に有効にし、登録 0 件・対象なしはコントローラー側がトーストで返す。有効条件へ
    // 「登録が 1 件以上か」を入れると `CommandContext` が config 読み取りを抱えることになり、
    // 選択が動くたびに UI スレッドでファイル I/O が走る（#1266 と同じ理由）。
    Command {
        id: menu::IDM_TOOLS_USER_COMMANDS,
        name: "user-commands",
        name_key: "cmd-user-commands",
        menu_key: Some("menu-user-commands"),
        glyph: Some(glyph::USER_COMMANDS),
        aliases: &["launcher", "external", "tools"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // ファイルタグのクイック付与（#1410）。押した時点のタグ一覧でポップアップを組み、数字キーで
    // トグルする。既定キーは持たない（#1379 の原則 1「空いているからといって配らない」）——
    // 常設の入口は右クリックの「タグ」サブメニューとコマンドパレットで、`[keybindings]` からは
    // `tag-items` として好きな chord へ割り当てられる（#1530）。
    //
    // `enabled` は選択の有無だけを見る。タグ機能のオン/オフとごみ箱内かどうかは `TagController`
    // 側でトーストにして返す——`CommandContext` にタグの状態は載っておらず、載せると選択が動く
    // たびに判定が増える（#1266 と同じ理由）。
    Command {
        id: menu::IDM_TAGS_QUICK,
        name: "tag-items",
        name_key: "cmd-tag-items",
        // メニューバーには載せない（入口は右クリックの「タグ」サブメニューとパレット）。
        menu_key: None,
        glyph: Some(glyph::TAG),
        aliases: &["quick-tag"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // 選択項目のタグをすべて外す（#1410）。個々のトグルを繰り返す代わりの一発操作で、
    // こちらも既定キーは持たない。
    Command {
        id: menu::IDM_TAGS_CLEAR,
        name: "clear-tags",
        name_key: "cmd-clear-tags",
        menu_key: Some("menu-tags-clear"),
        glyph: Some(glyph::CLEAR_TAGS),
        aliases: &["untag", "remove-tags"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // 選択項目を新しい一時タグにまとめる（#1769）。作られるのは自動採番の名前を持つ
    // 使い捨ての作業セットで、`tags.toml` へは保存されずプロセス終了で消える。
    // こちらも既定キーは持たない（#1379 の原則 1）。
    Command {
        id: menu::IDM_TAGS_NEW_TEMPORARY,
        name: "new-temporary-tag",
        name_key: "cmd-new-temporary-tag",
        menu_key: Some("menu-tags-new-temporary"),
        glyph: Some(glyph::NEW_TEMPORARY_TAG),
        aliases: &["temp-tag", "work-set"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // ===== ごみ箱（#1326）=====
    Command {
        id: menu::IDM_EDIT_RESTORE,
        name: "restore",
        name_key: "cmd-edit-restore",
        menu_key: Some("menu-edit-restore"),
        glyph: Some(glyph::RESTORE),
        aliases: &["undelete"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_recycle_bin_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_RESTORE_ALL,
        name: "restore-all",
        name_key: "cmd-edit-restore-all",
        menu_key: Some("menu-edit-restore-all"),
        glyph: Some(glyph::RESTORE),
        aliases: &["undelete-all"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_recycle_bin,
        checked: None,
    },
    // ごみ箱を空にするのはごみ箱を開いていなくても意味があるので `always`（Explorer の
    // 「ごみ箱を空にする」がデスクトップからも実行できるのと同じ）。恒久削除だが自前の確認は
    // 出さない——シェルの `SHEmptyRecycleBin` が件数入りの確認ダイアログを出すため、重ねると
    // 同じ問いを 2 回することになる。
    Command {
        id: menu::IDM_EDIT_EMPTY_RECYCLE_BIN,
        name: "empty-recycle-bin",
        name_key: "cmd-edit-empty-recycle-bin",
        menu_key: Some("menu-edit-empty-recycle-bin"),
        glyph: Some(glyph::DELETE),
        aliases: &["empty-trash", "empty-bin"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // ごみ箱を開く導線（#1326）。ツリーのごみ箱ノードだけが入口だと、ツリーを隠している間は
    // 復元へ辿り着けない。
    Command {
        id: menu::IDM_GO_RECYCLE_BIN,
        name: "recycle-bin",
        name_key: "cmd-go-recycle-bin",
        menu_key: Some("menu-go-recycle-bin"),
        glyph: Some(glyph::RECYCLE_BIN),
        // `trash` は削除（`IDM_EDIT_DELETE`）が先に持っている。ごみ箱を「開く」入口が
        // 「送る」操作と同じ語を分け合うことはできないので取りに行かない（#1528 の語空間）。
        aliases: &["bin", "recycle"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // 仮想ごみ箱（#1434）の退避フォルダーを開く導線。再起動で取り消し履歴は消えるが退避は
    // 残るので、手で戻すための入口になる。
    Command {
        id: menu::IDM_GO_VIRTUAL_TRASH,
        name: "open-virtual-trash",
        name_key: "cmd-go-virtual-trash",
        menu_key: Some("menu-go-virtual-trash"),
        glyph: Some(glyph::OPEN_VIRTUAL_TRASH),
        aliases: &["vtrash", "virtual-trash"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_UNDO,
        name: "undo",
        name_key: "cmd-edit-undo",
        menu_key: Some("menu-edit-undo"),
        glyph: Some(glyph::UNDO),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_REDO,
        name: "redo",
        name_key: "cmd-edit-redo",
        menu_key: Some("menu-edit-redo"),
        glyph: Some(glyph::REDO),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_UNDO_HISTORY,
        name: "undo-history",
        name_key: "cmd-edit-undo-history",
        menu_key: Some("menu-edit-undo-history"),
        glyph: Some(glyph::UNDO_HISTORY),
        aliases: &["undo-list"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // ===== ディレクトリ =====
    Command {
        id: menu::IDM_DIR_NEW,
        name: "new-folder",
        name_key: "cmd-dir-new",
        menu_key: Some("menu-dir-new"),
        glyph: Some(glyph::NEW_FOLDER),
        aliases: &["mkdir", "new-dir"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_writable_real_dest,
        checked: None,
    },
    Command {
        id: menu::IDM_DIR_NEW_WITH_SELECTION,
        name: "new-folder-with-selection",
        name_key: "cmd-dir-new-with-selection",
        menu_key: Some("menu-dir-new-with-selection"),
        glyph: Some(glyph::NEW_FOLDER),
        // 既定キーは配らない（#1412）。ダイアログの Shift+Enter が主入口で、修飾 + 英字は
        // インクリメンタルサーチのために恒久予約されている（#1379 の棚卸し）。
        aliases: &["mkdir-move", "new-dir-with-selection"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_writable_and_list_target,
        checked: None,
    },
    Command {
        id: menu::IDM_TOGGLE_REGISTERED_FOLDER,
        name: "register-folder",
        name_key: "cmd-register-folder",
        menu_key: Some("menu-register-folder"),
        glyph: Some(glyph::FAVORITE_FOLDER),
        aliases: &["bookmark", "favorite"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
        name: "registered-folders",
        name_key: "cmd-show-registered-folders",
        menu_key: Some("menu-show-registered-folders"),
        glyph: Some(glyph::FAVORITE_LIST),
        aliases: &["bookmarks", "favorites"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // ===== キーボードのファイル操作（#878）=====
    // キーボード束縛（[`keyboard::binding`](crate::presentation::keyboard::binding)）で Command ID を
    // 付与したファイル操作。`WM_COMMAND` 配線済み（`FileOpsHandler`）なのでパレットにも載せる。
    // メニューバー / ツールバーには出さない（`menu_key` / `glyph` は None）。
    Command {
        id: menu::IDM_FILE_NEW,
        name: "new-file",
        name_key: "cmd-file-new",
        menu_key: None,
        glyph: Some(glyph::NEW_FILE),
        aliases: &["touch"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_writable_real_dest,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_EDIT,
        name: "edit",
        name_key: "cmd-file-edit",
        menu_key: None,
        glyph: Some(glyph::EDIT),
        aliases: &["editor"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // `I`: Windows シェルのプロパティシート（[`IDM_FILE_PROPERTIES`] の属性編集ダイアログとは別）。
    Command {
        id: menu::IDM_FILE_INFO,
        name: "information",
        name_key: "cmd-file-info",
        menu_key: None,
        glyph: Some(glyph::INFORMATION),
        // `properties` 系はここが持つ（#1528）——エクスプローラーの「プロパティ」と同じものを
        // 出すのはこちらだからである。`shell-properties` は #1528 以前のコマンド名で、既存の
        // `[keybindings]` をそのまま動かすために残す（`by_name` がエイリアスまで見る）。
        aliases: &[
            "properties",
            "prop",
            "property",
            "shell-properties",
            "info",
            "details",
        ],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_DUPLICATE,
        name: "duplicate",
        name_key: "cmd-file-duplicate",
        menu_key: None,
        glyph: Some(glyph::DUPLICATE),
        // 複製先は対象と同じフォルダーなので、対象を書ける場所かどうかがそのまま可否になる
        // （#1328）。検索結果などの合成ビューは実体のある宛先を持たないので追加で弾く（#2256）。
        aliases: &["dup", "clone"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_duplicatable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_EXECUTE,
        name: "execute",
        name_key: "cmd-file-execute",
        menu_key: None,
        glyph: Some(glyph::EXECUTE),
        aliases: &["run", "exec", "launch"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_VIEW,
        name: "view",
        name_key: "cmd-file-view",
        menu_key: None,
        glyph: Some(glyph::VIEWER),
        aliases: &["viewer"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        // 「ビューアーが登録済みか」はここで見ない。有効条件は `CommandContext` の組み立てで
        // 評価され、そこはメニューを開くたび・選択が変わるたびに通るホットパスなので、
        // config の読み込みを混ぜてはいけない（#1266）。未登録の判定は実行時にトーストで返す。
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_COMPRESS,
        name: "compress",
        name_key: "cmd-file-compress",
        menu_key: None,
        glyph: Some(glyph::COMPRESS),
        aliases: &["zip", "archive"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_EXTRACT,
        name: "extract",
        name_key: "cmd-file-extract",
        menu_key: None,
        glyph: Some(glyph::EXTRACT),
        aliases: &["unzip", "decompress", "unpack"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_SPLIT,
        name: "split",
        name_key: "cmd-file-split",
        menu_key: Some("menu-file-split"),
        glyph: Some(glyph::SPLIT),
        aliases: &["divide"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_real_dest_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_JOIN,
        name: "join",
        name_key: "cmd-file-join",
        menu_key: Some("menu-file-join"),
        glyph: Some(glyph::JOIN),
        aliases: &["merge", "concat"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_real_dest_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_TIMESTAMP,
        name: "timestamp",
        name_key: "cmd-file-timestamp",
        menu_key: None,
        glyph: Some(glyph::TIMESTAMP),
        // タイムスタンプの変更は対象そのものへの書き込み（#1328）。
        aliases: &["mtime", "date"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_writable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_UNBLOCK,
        name: "unblock",
        name_key: "cmd-file-unblock",
        menu_key: Some("menu-file-unblock"),
        glyph: Some(glyph::UNBLOCK),
        // Zone.Identifier の削除は対象そのものへの書き込み。
        aliases: &["zone", "motw", "remove-zone-id"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_writable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_PIN_FOLDER,
        name: "pin-folder",
        name_key: "cmd-pin-folder",
        menu_key: None,
        glyph: Some(glyph::PIN),
        aliases: &["pin", "unpin"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        // カレントフォルダー自身のピン留めトグル。選択に依らず常時有効。
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TRANSFER_REGISTERED_COPY,
        name: "copy-to-registered",
        name_key: "cmd-transfer-registered-copy",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["transfer-copy"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_TRANSFER_REGISTERED_MOVE,
        name: "move-to-registered",
        name_key: "cmd-transfer-registered-move",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["transfer-move"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_movable_source,
        checked: None,
    },
    // 登録フォルダーの階層メニュー（カスケード宛先メニュー, #1359）。既定キーは付けない
    // （修飾 + 英字は恒久予約）。パレット・`[keybindings]` の名前指定・登録フォルダー
    // ダイアログの［階層から選ぶ…］から届く。
    Command {
        id: menu::IDM_TRANSFER_CASCADE_COPY,
        name: "copy-to-folder-menu",
        name_key: "cmd-transfer-cascade-copy",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &[],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_TRANSFER_CASCADE_MOVE,
        name: "move-to-folder-menu",
        name_key: "cmd-transfer-cascade-move",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &[],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_movable_source,
        checked: None,
    },
    // ===== キーボード専用（ショートカット一覧の表示名, #906）=====
    //
    // 束縛テーブル（[`keyboard::binding`](crate::presentation::keyboard::binding)）には載って
    // いるのに、ここへ未登録だったコマンド群。キーは効くのに**レジストリから表示名を引けない**
    // 状態だったため、ショートカット一覧（#906）が名前を出せない穴になっていた。#876 の
    // 「表示名の単一ソース」をここで満たす。
    //
    // - `in_palette: false`: パレット掲載の可否は UX の判断で、一覧の生成には要らない。
    //   新たに候補へ現れると既存の絞り込み結果が変わるため、本 Issue では現状を変えない。
    // - `enabled: always`: メニューバー・パレットのどちらにも出さないので述語は参照されない。
    //   文脈依存にすると [`apply_menu_enable`] が（`hmenu` に無い id への no-op とはいえ）
    //   毎回走査対象に数えるだけになる。
    // - キー表記: ショートカット一覧もツールチップも束縛テーブルから機械的に導く。ここに
    //   手書きの表記は持たない（「実装と乖離しない」という本 Issue の目的）。
    Command {
        id: menu::IDM_EDIT_RENAME_INLINE,
        name: "rename-inline",
        name_key: "cmd-edit-rename-inline",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_SELECT_TOGGLE,
        name: "select-toggle",
        name_key: "cmd-select-toggle",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::List,
        category: Category::Selection,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_SELECT_ALL_TOGGLE,
        name: "select-all-toggle",
        name_key: "cmd-select-all-toggle",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::List,
        category: Category::Selection,
        enabled: always,
        checked: None,
    },
    // 先頭/末尾へのカーソルジャンプ（#1390）。`Ctrl+Home`/`Ctrl+End` は英字ではないので
    // インクリメンタルサーチの予約帯に触れない。`Scope::Any` にするのは、束縛側の横取りレーン
    // （`intercept_ctrl_in_view`）がスコープを見ないため——`Scope::List` だけに割り当てると
    // ツリーの `Ctrl+End`（現状は素通しで末尾ノードへ）まで横取りされ未束縛のまま飲み込まれる。
    // ハンドラー側でフォーカス（ツリー/一覧）に応じて振り分ける。
    Command {
        id: menu::IDM_CURSOR_FIRST,
        name: "cursor-first",
        name_key: "cmd-cursor-first",
        menu_key: None,
        glyph: None,
        aliases: &["top"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_CURSOR_LAST,
        name: "cursor-last",
        name_key: "cmd-cursor-last",
        menu_key: None,
        glyph: None,
        aliases: &["bottom"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_EXTEND_TO_FIRST,
        name: "extend-to-first",
        name_key: "cmd-extend-to-first",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_EXTEND_TO_LAST,
        name: "extend-to-last",
        name_key: "cmd-extend-to-last",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NAV_GOTO,
        name: "goto",
        name_key: "cmd-nav-goto",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NAV_ROOT,
        name: "go-root",
        name_key: "cmd-nav-root",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        // 既定キーは `Ctrl+L`（#2587）。かつての `4` は #1526 で撤去し、そのときアドレスバー編集への
        // 到達手段がマウスクリックと `Tab` 巡回（#1532）だけになったため、パレットにも載せた。
        id: menu::IDM_OMNIBAR_EDIT,
        name: "focus-address-bar",
        name_key: "cmd-omnibar-edit",
        menu_key: None,
        glyph: None,
        aliases: &["address-bar", "address"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // ペイン分割（#1496）。かつては `menu_key` も持たず `in_palette: false` で、実行経路が
    // `1` / `2` キーと設定ダイアログのチェックボックスだけだった（[UI 仕様](layout.md) §1 が
    // その状態を明記していた）。表示メニューへ載せ、パレットからも打てるようにする。
    // 2 項目は排他のラジオで、チェックは `dual_pane` 1 つから導く。
    Command {
        id: menu::IDM_VIEW_SINGLE_PANE,
        name: "single-pane",
        name_key: "cmd-view-single-pane",
        menu_key: Some("menu-view-single-pane"),
        glyph: Some(glyph::SINGLE_PANE_VIEW),
        aliases: &["one-pane", "unsplit"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_single_pane),
    },
    Command {
        id: menu::IDM_VIEW_DUAL_PANE,
        name: "dual-pane",
        name_key: "cmd-view-dual-pane",
        menu_key: Some("menu-view-dual-pane"),
        glyph: Some(glyph::DUAL_PANE_VIEW),
        // `split` は単独ではファイルの分割（`cmd-file-split`）が持っている。
        aliases: &["two-pane", "split-pane"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_dual_pane),
    },
    Command {
        id: menu::IDM_TAB_NEW,
        name: "new-tab",
        name_key: "cmd-tab-new",
        menu_key: Some("menu-tab-new"),
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_CLOSE,
        name: "close-tab",
        name_key: "cmd-tab-close",
        menu_key: Some("menu-tab-close"),
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_PREV,
        name: "prev-tab",
        name_key: "cmd-tab-prev",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_NEXT,
        name: "next-tab",
        name_key: "cmd-tab-next",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // カーソル位置のフォルダーを新規タブで開く（#1418）。既定キーは配らない——修飾＋英字は
    // 恒久予約（インクリメンタルサーチ）で、残りの空きも「空いているから」では配らない方針
    // （#1379）。パレットとユーザー割当から届く。
    //
    // `enabled` を `needs_target` に留めるのは「迷ったら有効にする」ポリシー（可否判定の
    // コメント参照）。`CommandContext` は対象がフォルダーかを持たないので、ここで厳密に
    // 絞ろうとすると対象の種類を毎選択ごとに引く羽目になる。フォルダーでなければ実行が
    // 空振りするだけで害は無い。
    Command {
        id: menu::IDM_TAB_OPEN_IN_NEW_TAB,
        name: "open-in-new-tab",
        name_key: "cmd-tab-open-in-new-tab",
        menu_key: None,
        glyph: Some(glyph::OPEN_IN_NEW_TAB),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: needs_target,
        checked: None,
    },
    // タブ操作の拡充（#1428）。**どれも既定キーを持たない**——#2587 では配らなかった
    // （#2584 §4 の原則 1：頻度の高いものだけ）。`Ctrl+1`〜`Ctrl+3` は修飾フォールバックで表示モード切替が既に
    // 動いている。空いている `Ctrl+4`〜`Ctrl+9` だけを配ると番号と桁がずれるので、#1379 の
    // 「空いていても配らない」に従ってパレットと `[keybindings]` へ委ねる。
    //
    // `enabled` はすべて `always`。既存のタブ操作 4 つと同じ扱いで、対象が無いとき
    // （1 枚しかない・端にいる）は実行側が no-op になる。タブ枚数を `CommandContext` へ
    // 足して厳密に絞ることもできるが、`Default` の `0` が候補を丸ごと消す罠（`tree_visible`
    // のコメント参照）を作るうえ、レジストリの「迷ったら有効にする」方針にも反する。
    //
    // ただし移動／複製（#1417）の 2 つだけは `is_dual_pane` を使う——単一ペインでは
    // どちらも実行不可なのが自明なため。元ペインの枚数（「移動は 1 枚だけの元ペインを拒否」）
    // は `CommandContext` に持たせない——`Default` の `0` が候補を丸ごと消す罠は同じくここにも
    // 当てはまるため。この条件は `enabled` では絞らず、実行側の `toast-tab-move-last` で説明する。
    Command {
        id: menu::IDM_TAB_DUPLICATE,
        name: "duplicate-tab",
        name_key: "cmd-tab-duplicate",
        menu_key: Some("menu-tab-duplicate"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_MOVE_TO_OTHER_PANE,
        name: "move-tab-to-other-pane",
        name_key: "cmd-tab-move-to-other-pane",
        menu_key: Some("menu-tab-move-to-other-pane"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: is_dual_pane,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_COPY_TO_OTHER_PANE,
        name: "copy-tab-to-other-pane",
        name_key: "cmd-tab-copy-to-other-pane",
        menu_key: Some("menu-tab-copy-to-other-pane"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: is_dual_pane,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_CLOSE_OTHERS,
        name: "close-other-tabs",
        name_key: "cmd-tab-close-others",
        menu_key: Some("menu-tab-close-others"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_CLOSE_LEFT,
        name: "close-left-tabs",
        name_key: "cmd-tab-close-left",
        menu_key: Some("menu-tab-close-left"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_CLOSE_RIGHT,
        name: "close-right-tabs",
        name_key: "cmd-tab-close-right",
        menu_key: Some("menu-tab-close-right"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // 閉じたタブを開き直す（#1343）。#1428 の 15 個と同じく既定キーは無い——ブラウザー慣習の
    // `Ctrl+Shift+T` は逆方向のインクリメンタルサーチの起動に予約されている。パレットと `[keybindings]` から届く。
    // `enabled` は `always`（「迷ったら有効にする」）——履歴が空なら実行側が no-op になる。
    Command {
        id: menu::IDM_TAB_REOPEN_CLOSED,
        name: "reopen-closed-tab",
        name_key: "cmd-tab-reopen-closed",
        menu_key: Some("menu-tab-reopen-closed"),
        glyph: Some(glyph::REOPEN_CLOSED_TAB),
        aliases: &["undo-close-tab"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // タブ一覧（#1392）。Omnibar の `Tabs` モードを開く。既定キーは `Ctrl+↓`（履歴の一覧
    // `Alt+↓` と対。TC の `cm_SrcTabsList` = `Ctrl+Shift+A` は逆方向のインクリメンタルサーチの起動に予約されている）。
    // 矢印は素通し集合なので完全一致レーンでだけ横取りされ、単押しの `↓` は一覧のカーソル
    // 移動のまま。`enabled` は `always`——タブが 1 枚でも閉じた記録があれば行はあるし、
    // 無ければ空の一覧が開いて Esc で戻るだけ。メニューバーには載せない。
    Command {
        id: menu::IDM_TAB_LIST,
        name: "tab-list",
        name_key: "cmd-tab-list",
        menu_key: None,
        glyph: Some(glyph::TAB_LIST),
        aliases: &["tabs", "switch-tab"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_MOVE_LEFT,
        name: "move-tab-left",
        name_key: "cmd-tab-move-left",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_MOVE_RIGHT,
        name: "move-tab-right",
        name_key: "cmd-tab-move-right",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // 番号選択はパレット非掲載（既存のタブ操作 4 つと同じ「キーボード専用」区分）。載せると
    // パレットの候補が番号で 9 行埋まるうえ、パレットを開けるならタブそのものをクリックできる。
    // `[keybindings]` からは名前で引けるので、キーを割り当てる道は塞がっていない。
    Command {
        id: menu::IDM_TAB_SELECT_1,
        name: "select-tab-1",
        name_key: "cmd-tab-select-1",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_2,
        name: "select-tab-2",
        name_key: "cmd-tab-select-2",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_3,
        name: "select-tab-3",
        name_key: "cmd-tab-select-3",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_4,
        name: "select-tab-4",
        name_key: "cmd-tab-select-4",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_5,
        name: "select-tab-5",
        name_key: "cmd-tab-select-5",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_6,
        name: "select-tab-6",
        name_key: "cmd-tab-select-6",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_7,
        name: "select-tab-7",
        name_key: "cmd-tab-select-7",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_8,
        name: "select-tab-8",
        name_key: "cmd-tab-select-8",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_LAST,
        name: "select-last-tab",
        name_key: "cmd-tab-select-last",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // アクティブタブのロックのトグル（#1395）。**既定キーは持たない**——タブ操作の拡充
    // （#1428）と同じ理由で、#2587 でも配らず（#2584 §4 の原則 1）、パレットと `[keybindings]` へ委ねる。
    // `checked` を持たないのは、`IDM_TAB_*` がメニューバーに 1 つも載らず（#1734）、述語の
    // 読み手（`apply_menu_check`）が居ないため。チェック表示はタブの右クリックメニューが
    // **押したタブ**のロックから直接引く（`TabMenuEffect::is_checked`）。
    Command {
        id: menu::IDM_TAB_TOGGLE_LOCK,
        name: "toggle-tab-lock",
        name_key: "cmd-tab-toggle-lock",
        menu_key: Some("menu-tab-toggle-lock"),
        glyph: Some(glyph::LOCK),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // タブセット（#1396）。既定キーは持たない——タブ操作の拡充と同じ理由でパレットと
    // タブの右クリックメニューへ委ねる。`menu_key` はタブの右クリックメニューだけが引く
    // （メニューバーには載らない、#1734 と同じ方針）。
    Command {
        id: menu::IDM_TAB_SET_SAVE,
        name: "tab-set-save",
        name_key: "cmd-tab-set-save",
        menu_key: Some("menu-tab-set-save"),
        glyph: Some(glyph::SAVE),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SET_OPEN,
        name: "tab-set-open",
        name_key: "cmd-tab-set-open",
        menu_key: Some("menu-tab-set-open"),
        glyph: Some(glyph::TAB_SET),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SET_APPEND,
        name: "tab-set-append",
        name_key: "cmd-tab-set-append",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SET_DELETE,
        name: "tab-set-delete",
        name_key: "cmd-tab-set-delete",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // アクティブタブのカスタム名の変更（#1437）。既定キーは持たない——タブ操作の拡充と
    // 同じ理由でパレットとタブの右クリックメニューへ委ねる。実行はモーダル投函経由
    // （`ShowModalDialog(ModalDialogKind::TabRename)`、#1940）。
    Command {
        id: menu::IDM_TAB_RENAME,
        name: "tab-rename",
        name_key: "cmd-tab-rename",
        menu_key: Some("menu-tab-rename"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // ツリーフォーカス版（リストの `I` / `A` / `T` とは別コマンド）。
    Command {
        id: menu::IDM_TREE_INFO,
        name: "folder-information",
        name_key: "cmd-tree-info",
        menu_key: None,
        glyph: None,
        // `folder-info` は #1528 以前のコマンド名（既存の `[keybindings]` を動かすために残す）。
        aliases: &["folder-info"],
        in_palette: false,
        scope: Scope::Tree,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TREE_ATTRIBUTES,
        name: "folder-attributes",
        name_key: "cmd-tree-attributes",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Tree,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TREE_TIMESTAMP,
        name: "folder-timestamp",
        name_key: "cmd-tree-timestamp",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Tree,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // ===== 表示 =====
    Command {
        id: menu::IDM_VIEW_REFRESH,
        name: "refresh",
        name_key: "cmd-view-refresh",
        menu_key: Some("menu-view-refresh"),
        glyph: Some(glyph::REFRESH),
        aliases: &["reload"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_OMNIBAR_SEARCH,
        name: "search",
        name_key: "cmd-search",
        menu_key: None,
        glyph: Some(glyph::SEARCH),
        aliases: &["find", "grep"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // 自動更新の一時停止（#1375）。既定キーは割り当てない——空きがあっても配らない方針
    // （#1381）で、必要な利用者は `[keybindings]` で任意の chord を割り当てられる。
    Command {
        id: menu::IDM_VIEW_AUTO_UPDATE,
        name: "toggle-auto-update",
        name_key: "cmd-view-auto-update",
        menu_key: Some("menu-view-auto-update"),
        glyph: Some(glyph::PAUSE),
        aliases: &["auto-update", "pause-watch"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // ウィンドウ全体の状態なので、選択・表示中の FS に依らず常に切り替えられる。
        enabled: always,
        // チェックが付くのは**止めているとき**。他のトグルと同じく「既定は OFF、状態が立つと
        // チェック」に揃えてある（「自動更新」にチェック＝動作中、という逆向きにすると
        // 既定の文脈で必ずチェックが付き、`view_toggles_are_unchecked_by_default` が守る
        // 不変条件を壊す）。
        checked: Some(is_auto_update_paused),
    },
    // 継続的パス同期（#1432）。既定キーは割り当てない——空きがあっても配らない方針（#1381）で、
    // 必要な利用者は `[keybindings]` で任意の chord を割り当てられる。
    Command {
        id: menu::IDM_VIEW_NAV_SYNC,
        name: "toggle-nav-sync",
        name_key: "cmd-view-nav-sync",
        menu_key: Some("menu-view-nav-sync"),
        glyph: Some(glyph::TOGGLE_NAV_SYNC),
        aliases: &["nav-sync", "sync-lock", "navigation-lock"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // 単一ペインでは実行側が警告トーストで止める。`enabled` を `is_dual_pane` にしない——
        // ホットパスの `command_context` は `dual_pane` を埋めない（`false`）ので、パレットから
        // 候補ごと消える（`tree_visible` のコメントと同じ罠）。
        enabled: always,
        checked: Some(is_nav_sync_on),
    },
    Command {
        id: menu::IDM_VIEW_TREE,
        name: "toggle-tree",
        name_key: "cmd-view-tree",
        menu_key: Some("menu-view-tree"),
        glyph: Some(glyph::TOGGLE_TREE),
        aliases: &["tree", "tree-view", "tree-pane"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_tree_visible),
    },
    // ツリーの余白（背景）右クリックメニューの中身（#1752）。どちらも場所に依らない操作で、
    // ノードを対象に取らない。
    //
    // **パレットにも載せる。** 出どころが余白メニューだけだと、ツリーが行で埋まって余白が
    // 無いときに一生開けない項目になる（#1530 で「カタログ非掲載のコマンドはキーも割り
    // 当てられない」を直したのと同じ理由）。既定のキー割当は持たせない（#1379 の決定
    // ——空きがあっても頻度の高いコマンドだけに配る）。
    Command {
        id: menu::IDM_TREE_REVEAL_CURRENT,
        name: "tree-reveal-current",
        name_key: "cmd-tree-reveal-current",
        menu_key: Some("menu-tree-reveal-current"),
        glyph: Some(glyph::REVEAL),
        // `reveal` は使えない——`open-in-explorer`（エクスプローラーで開く＝reveal in Explorer）が
        // 既に押さえており、語空間は全体で一意（#1355）。
        aliases: &["reveal-current", "tree-sync"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // ツリーが出ていないと効果が見えない（`sync_tree_with_current_path` はビューが
        // 無ければ何もしない）ので、表示中だけ有効にする。
        enabled: is_tree_visible,
        checked: None,
    },
    Command {
        id: menu::IDM_TREE_COLLAPSE_ALL,
        name: "tree-collapse-all",
        name_key: "cmd-tree-collapse-all",
        menu_key: Some("menu-tree-collapse-all"),
        glyph: Some(glyph::COLLAPSE_ALL),
        aliases: &["collapse-all", "collapse"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: is_tree_visible,
        checked: None,
    },
    // 現在地へ至る枝だけ残して畳む（#1468）。`tree-collapse-all` の「全部畳む」と
    // `tree-reveal-current` の「現在地まで開く」の合成で、肥大したツリーを片付けたあとに
    // 手で開き直さずに済ませるためのもの。余白メニューにも並べる。
    Command {
        id: menu::IDM_TREE_COLLAPSE_OTHERS,
        name: "tree-collapse-others",
        name_key: "cmd-tree-collapse-others",
        menu_key: Some("menu-tree-collapse-others"),
        glyph: Some(glyph::COLLAPSE_OTHERS),
        // `collapse` / `collapse-all` は `tree-collapse-all` が押さえている（語空間は全体で
        // 一意・#1355）。
        aliases: &["collapse-others"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: is_tree_visible,
        checked: None,
    },
    // ツリーの絞り込み入力へ入る（#1447）。ツリーにフォーカスがあるときの `/`（特殊段）と同じ
    // 入口で、余白メニューとコマンドパレットからも届くようにする。既定キーは持たない
    // （`/` は束縛表の外の特殊段で、#1379 の方針どおり空きキーも配らない）。
    Command {
        id: menu::IDM_TREE_FILTER,
        name: "tree-filter",
        name_key: "cmd-tree-filter",
        menu_key: Some("menu-tree-filter"),
        glyph: Some(glyph::FILTER),
        aliases: &["filter-tree"],
        in_palette: true,
        scope: Scope::Tree,
        category: Category::View,
        enabled: is_tree_visible,
        checked: None,
    },
    // ツリー選択のロック（#1898）。余白メニューとコマンドパレットから届く。既定キーは持たない
    // （#1379 の方針どおり空きキーも配らない）。
    Command {
        id: menu::IDM_TREE_LOCK,
        name: "toggle-tree-lock",
        name_key: "cmd-tree-lock",
        menu_key: Some("menu-tree-lock"),
        glyph: Some(glyph::LOCK),
        aliases: &["tree-lock", "lock-tree"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: is_tree_visible,
        checked: Some(is_tree_locked),
    },
    Command {
        id: menu::IDM_VIEW_TOOLBAR,
        name: "toggle-toolbar",
        name_key: "cmd-view-toolbar",
        menu_key: Some("menu-view-toolbar"),
        glyph: None,
        // 既定キーは配らない（#1379 の棚卸し方針。空きがあっても配らない）。`[keybindings]` で
        // `toggle-toolbar` と書けば束縛できる。
        aliases: &["toolbar", "command-bar"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // ウィンドウ全体の状態なので、選択・表示中の FS に依らず常に切り替えられる。
        enabled: always,
        checked: Some(is_toolbar_visible),
    },
    Command {
        id: menu::IDM_VIEW_FOLDER_BAR,
        name: "toggle-folder-bar",
        name_key: "cmd-view-folder-bar",
        menu_key: Some("menu-view-folder-bar"),
        glyph: None,
        // 既定キーは配らない。`[keybindings]` で `toggle-folder-bar` と書けば束縛できる。
        aliases: &["folder-bar", "bookmark-bar"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // ウィンドウ全体の状態なので、選択・表示中の FS に依らず常に切り替えられる。
        enabled: always,
        checked: Some(is_folder_bar_visible),
    },
    Command {
        id: menu::IDM_VIEW_STATUS_BAR,
        name: "toggle-status-bar",
        name_key: "cmd-view-status-bar",
        menu_key: Some("menu-view-status-bar"),
        glyph: None,
        // `statusbar` は足さない——`by_name` が区切り文字を無視して引くので `status-bar` と
        // 同じ語になり、`aliases_are_globally_unique` が衝突として落とす。
        aliases: &["status-bar"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_status_bar_visible),
    },
    Command {
        id: menu::IDM_VIEW_GRID,
        name: "toggle-grid",
        name_key: "cmd-view-grid",
        menu_key: Some("menu-view-grid"),
        glyph: Some(glyph::GRID),
        aliases: &["grid", "thumbnails", "gallery"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // 表示モードのトグル（#535）は選択・件数に依らず常に有効（空フォルダーでも切替可能）。
        enabled: always,
        checked: Some(is_grid_view),
    },
    Command {
        id: menu::IDM_VIEW_ICON_SIZE_MEDIUM,
        name: "icon-size-medium",
        name_key: "cmd-view-icon-size-medium",
        menu_key: Some("menu-view-icon-size-medium"),
        glyph: None,
        aliases: &["medium-icons"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // アイコンサイズ段（#883）も表示モードのトグルと同じく選択・件数に依らず常に有効。
        enabled: always,
        // 現在の段にだけチェックを付ける（#1266 の経路へ相乗り）。3 項目は排他。
        checked: Some(is_icon_size_medium),
    },
    Command {
        id: menu::IDM_VIEW_ICON_SIZE_LARGE,
        name: "icon-size-large",
        name_key: "cmd-view-icon-size-large",
        menu_key: Some("menu-view-icon-size-large"),
        glyph: None,
        aliases: &["large-icons"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_icon_size_large),
    },
    Command {
        id: menu::IDM_VIEW_ICON_SIZE_EXTRA_LARGE,
        name: "icon-size-extra-large",
        name_key: "cmd-view-icon-size-extra-large",
        menu_key: Some("menu-view-icon-size-extra-large"),
        glyph: None,
        aliases: &["extra-large-icons", "huge-icons"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_icon_size_extra_large),
    },
    Command {
        id: menu::IDM_VIEW_SORT_NAME,
        name: "sort-by-name",
        name_key: "cmd-view-sort-name",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_name),
    },
    Command {
        id: menu::IDM_VIEW_SORT_SIZE,
        name: "sort-by-size",
        name_key: "cmd-view-sort-size",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_size),
    },
    Command {
        id: menu::IDM_VIEW_SORT_MODIFIED,
        name: "sort-by-modified",
        name_key: "cmd-view-sort-modified",
        menu_key: None,
        glyph: None,
        aliases: &["sort-by-date"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_modified),
    },
    Command {
        id: menu::IDM_VIEW_SORT_CREATED,
        name: "sort-by-created",
        name_key: "cmd-view-sort-created",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_created),
    },
    Command {
        id: menu::IDM_VIEW_SORT_TYPE,
        name: "sort-by-type",
        name_key: "cmd-view-sort-type",
        menu_key: None,
        glyph: None,
        aliases: &["sort-by-extension"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_type),
    },
    Command {
        id: menu::IDM_VIEW_SORT_DATE_TAKEN,
        name: "sort-by-date-taken",
        name_key: "cmd-view-sort-date-taken",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_date_taken),
    },
    Command {
        id: menu::IDM_VIEW_SORT_DIMENSIONS,
        name: "sort-by-dimensions",
        name_key: "cmd-view-sort-dimensions",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_dimensions),
    },
    Command {
        id: menu::IDM_VIEW_SORT_TITLE,
        name: "sort-by-title",
        name_key: "cmd-view-sort-title",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_title),
    },
    Command {
        id: menu::IDM_VIEW_SORT_ARTIST,
        name: "sort-by-artist",
        name_key: "cmd-view-sort-artist",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_artist),
    },
    Command {
        id: menu::IDM_VIEW_SORT_ALBUM,
        name: "sort-by-album",
        name_key: "cmd-view-sort-album",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_album),
    },
    Command {
        id: menu::IDM_VIEW_SORT_PAGES,
        name: "sort-by-pages",
        name_key: "cmd-view-sort-pages",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_pages),
    },
    Command {
        id: menu::IDM_VIEW_SORT_ASCENDING,
        name: "sort-ascending",
        name_key: "cmd-view-sort-ascending",
        menu_key: None,
        glyph: None,
        aliases: &["ascending"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_ascending),
    },
    Command {
        id: menu::IDM_VIEW_SORT_DESCENDING,
        name: "sort-descending",
        name_key: "cmd-view-sort-descending",
        menu_key: None,
        glyph: None,
        aliases: &["descending"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_descending),
    },
    Command {
        id: menu::IDM_VIEW_SORT_NEXT_ROLE,
        name: "sort-next-role",
        name_key: "cmd-view-sort-next-role",
        menu_key: None,
        glyph: None,
        aliases: &["next-sort"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_SORT_PREV_ROLE,
        name: "sort-prev-role",
        name_key: "cmd-view-sort-prev-role",
        menu_key: None,
        glyph: None,
        aliases: &["previous-sort"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_SORT_MENU,
        name: "sort-menu",
        name_key: "cmd-view-sort-menu",
        menu_key: Some("menu-view-sort-menu"),
        glyph: Some(glyph::SORT),
        aliases: &["sort"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_GROUP_MENU,
        name: "group-menu",
        name_key: "cmd-view-group-menu",
        menu_key: Some("menu-view-group-menu"),
        glyph: Some(glyph::GROUP),
        aliases: &["group"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_NAME,
        name: "sort-then-by-name",
        name_key: "cmd-view-sort-then-name",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_name),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_SIZE,
        name: "sort-then-by-size",
        name_key: "cmd-view-sort-then-size",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_size),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_MODIFIED,
        name: "sort-then-by-modified",
        name_key: "cmd-view-sort-then-modified",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_modified),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_CREATED,
        name: "sort-then-by-created",
        name_key: "cmd-view-sort-then-created",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_created),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_TYPE,
        name: "sort-then-by-type",
        name_key: "cmd-view-sort-then-type",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_type),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_DATE_TAKEN,
        name: "sort-then-by-date-taken",
        name_key: "cmd-view-sort-then-date-taken",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_date_taken),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_DIMENSIONS,
        name: "sort-then-by-dimensions",
        name_key: "cmd-view-sort-then-dimensions",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_dimensions),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_TITLE,
        name: "sort-then-by-title",
        name_key: "cmd-view-sort-then-title",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_title),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_ARTIST,
        name: "sort-then-by-artist",
        name_key: "cmd-view-sort-then-artist",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_artist),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_ALBUM,
        name: "sort-then-by-album",
        name_key: "cmd-view-sort-then-album",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_album),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_PAGES,
        name: "sort-then-by-pages",
        name_key: "cmd-view-sort-then-pages",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_pages),
    },
    Command {
        id: menu::IDM_VIEW_SORT_CLEAR_SECONDARY,
        name: "sort-clear-secondary",
        name_key: "cmd-view-sort-clear-secondary",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_GROUP_NONE,
        name: "group-none",
        name_key: "cmd-view-group-none",
        menu_key: None,
        glyph: None,
        aliases: &["ungroup", "no-group"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // グループ表示の基準（#880）も表示モードのトグルと同じく選択・件数に依らず常に有効。
        enabled: always,
        // 現在の基準にだけチェックを付ける（#1266 の経路へ相乗り）。6 項目は排他。
        checked: Some(is_group_none),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_NAME,
        name: "group-by-name",
        name_key: "cmd-view-group-name",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_name),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_TYPE,
        name: "group-by-type",
        name_key: "cmd-view-group-type",
        menu_key: None,
        glyph: None,
        aliases: &["group-by-extension"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_type),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_MODIFIED,
        name: "group-by-modified",
        name_key: "cmd-view-group-modified",
        menu_key: None,
        glyph: None,
        aliases: &["group-by-date"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_modified),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_CREATED,
        name: "group-by-created",
        name_key: "cmd-view-group-created",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_created),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_SIZE,
        name: "group-by-size",
        name_key: "cmd-view-group-size",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_size),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_DATE_TAKEN,
        name: "group-by-date-taken",
        name_key: "cmd-view-group-date-taken",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_date_taken),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_DIMENSIONS,
        name: "group-by-dimensions",
        name_key: "cmd-view-group-dimensions",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_dimensions),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_TITLE,
        name: "group-by-title",
        name_key: "cmd-view-group-title",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_title),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_ARTIST,
        name: "group-by-artist",
        name_key: "cmd-view-group-artist",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_artist),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_ALBUM,
        name: "group-by-album",
        name_key: "cmd-view-group-album",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_album),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_PAGES,
        name: "group-by-pages",
        name_key: "cmd-view-group-pages",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_pages),
    },
    Command {
        id: menu::IDM_VIEW_SHOW_HIDDEN,
        name: "toggle-hidden",
        name_key: "cmd-view-show-hidden",
        menu_key: Some("menu-view-show-hidden"),
        glyph: Some(glyph::SHOW_HIDDEN),
        aliases: &["hidden", "dotfiles", "show-hidden"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // 隠しファイル表示のトグル（#835）も状態に依らず常時有効。
        enabled: always,
        checked: Some(is_show_hidden),
    },
    // サブフォルダー平坦化トグル（#1424）。既定キーは割り当てない（空きがあっても配らない方針
    // #1381。`[keybindings]` で任意の chord を割り当てられる）。有効条件は `always`
    // （`search` / `find-empty-folders` と揃え、検索できない基底でも押せるようにし、実行できない
    // 場合は通常のナビゲーションエラーに任せる）。
    Command {
        id: menu::IDM_VIEW_FLATTEN_SUBFOLDERS,
        name: "toggle-subfolders",
        name_key: "cmd-view-flatten-subfolders",
        menu_key: Some("menu-view-flatten-subfolders"),
        glyph: Some(glyph::TOGGLE_SUBFOLDERS),
        aliases: &["flatten", "subfolders", "unfold", "deep"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_flattened),
    },
    // 常時非表示パターンの一時解除（#1457）。既定キーは割り当てない（空きがあっても配らない
    // 方針 #1381。`[keybindings]` で任意の chord を割り当てられる）。
    Command {
        id: menu::IDM_VIEW_SUSPEND_GLOBAL_HIDE,
        name: "toggle-global-hide",
        name_key: "cmd-view-suspend-global-hide",
        menu_key: Some("menu-view-suspend-global-hide"),
        glyph: Some(glyph::TOGGLE_GLOBAL_HIDE),
        aliases: &["show-everything", "suspend-global-hide"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // パターン未設定でも押せる（チェックが反転するだけで無害）。判定に config を読ませない
        // ——`CommandContext` は選択が動くたびに評価されるホットパス（#1266）。
        enabled: always,
        // チェックが付くのは**解除しているとき**（自動更新の一時停止と同じ「既定は OFF」の向き）。
        checked: Some(is_global_hide_suspended),
    },
    // 即時フィルターのプリセット（#1356）。組み込みの固定候補（今日 / 今週 / 今月 / 1 MB 以上 …）
    // をポップアップから選び、トークンとして絞り込みの入力欄へ足す。既定キーは割り当てない
    // （空きがあっても配らない方針 #1381）。一覧が無い場所では絞る対象が無いので `needs_items`。
    Command {
        id: menu::IDM_FILTER_PRESET,
        name: "filter-preset",
        name_key: "cmd-filter-preset",
        menu_key: Some("menu-filter-preset"),
        glyph: Some(glyph::FILTER),
        aliases: &["quick-filter", "filter-by-preset"],
        in_palette: true,
        scope: Scope::List,
        category: Category::View,
        enabled: needs_items,
        checked: None,
    },
    // 即時フィルターの照合語の保持（#1347）。保持中はフォルダーを移っても同じ照合語が
    // 再構築のたびに再適用される。保持していなくても押せば入力欄が開いて `/` と同じ状態に
    // なる（トグルの ON 側は「今の照合語を保持へ移す」操作なので、常時有効でよい）。
    // 既定キーは割り当てない（空きがあっても配らない方針 #1381）。
    Command {
        id: menu::IDM_FILTER_HOLD,
        name: "toggle-held-filter",
        name_key: "cmd-toggle-held-filter",
        menu_key: Some("menu-toggle-held-filter"),
        glyph: Some(glyph::TOGGLE_HELD_FILTER),
        aliases: &["hold-filter", "pin-filter", "sticky-filter"],
        in_palette: true,
        scope: Scope::List,
        category: Category::View,
        enabled: always,
        checked: Some(is_filter_held),
    },
    // 保持フィルターを操作にも適用するかの設定トグル（#2229）。config
    // `[filter] held_scopes_operations` を反転して保存する（既定オフ、オプトイン）。
    // 既定キーは割り当てない（空きがあっても配らない方針 #1381）。
    Command {
        id: menu::IDM_FILTER_HOLD_SCOPE,
        name: "toggle-held-filter-scope",
        name_key: "cmd-toggle-held-filter-scope",
        menu_key: Some("menu-toggle-held-filter-scope"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::List,
        category: Category::View,
        enabled: always,
        checked: Some(is_held_filter_scoped),
    },
    Command {
        id: menu::IDM_VIEW_PREVIEW,
        name: "toggle-preview",
        name_key: "cmd-view-preview",
        menu_key: Some("menu-view-preview"),
        glyph: Some(glyph::PREVIEW),
        aliases: &["preview", "peek"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_preview_visible),
    },
    // 詳細ペイン（#1507）。プレビューペインと同じ右ドックを詳細タブで開閉する。既定キーは
    // 配らない（空きがあっても配らない方針 #1381）。
    Command {
        id: menu::IDM_VIEW_INFO_PANE,
        name: "toggle-info-pane",
        name_key: "cmd-view-info-pane",
        menu_key: Some("menu-view-info-pane"),
        glyph: Some(glyph::TOGGLE_INFO_PANE),
        aliases: &["info-pane", "details-pane"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_info_pane_visible),
    },
    // フローティングプレビュー（#1443）。サイドペインを別窓へ付け替える。既定キーは配らない
    // （空きがあっても配らない方針 #1381）。
    Command {
        id: menu::IDM_VIEW_PREVIEW_WINDOW,
        name: "toggle-preview-window",
        name_key: "cmd-view-preview-window",
        menu_key: Some("menu-view-preview-window"),
        glyph: Some(glyph::TOGGLE_PREVIEW_WINDOW),
        aliases: &["preview-window", "float-preview"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_preview_floating),
    },
    Command {
        id: menu::IDM_VIEW_PREVIEW_WINDOW_TOPMOST,
        name: "toggle-preview-window-topmost",
        name_key: "cmd-view-preview-window-topmost",
        menu_key: Some("menu-view-preview-window-topmost"),
        glyph: None,
        aliases: &["preview-topmost"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_preview_window_topmost),
    },
    // サイドペインのタブを［詳細｜プレビュー］で入れ替える（#2611）。F3 と `toggle-info-pane` は
    // 映しているタブで押すと閉じるので、閉じずにタブだけを切り替える入口。既定キーは配らない
    // （#1379 原則 1）。閉じているときは開くものが決まらないので無効。
    Command {
        id: menu::IDM_VIEW_SWITCH_SIDE_PANE_TAB,
        name: "switch-side-pane-tab",
        name_key: "cmd-view-switch-side-pane-tab",
        menu_key: None,
        glyph: None,
        aliases: &["switch-pane-tab"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: is_side_pane_open,
        checked: None,
    },
    // プレビューの文字コード指定（#1361）。ここで開くのはポップアップだけなので常に有効にし、
    // 「テキストを表示していない」はコントローラー側がトーストで返す（#867 と同じ扱い。
    // 有効条件へ「いまテキストを表示中か」を入れると `CommandContext` がプレビューの内部状態を
    // 抱え、選択が動くたびの評価に持ち込まれる）。
    Command {
        id: menu::IDM_PREVIEW_ENCODING,
        name: "preview-encoding",
        name_key: "cmd-preview-encoding",
        menu_key: Some("menu-preview-encoding"),
        glyph: None,
        // `charset` は文字コード一般を指す語だが、これを扱うコマンドは他に無いので競合しない。
        aliases: &["charset", "codepage"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // プレビュー本文の続きを読み込む（#2002）。「テキストを表示していない」「もう打ち切られて
    // いない」はコントローラー側がトーストで返す（#1361 と同じ扱い）——有効条件へ入れると
    // `CommandContext` がプレビューの内部状態（復号元と打ち切りフラグ）を抱えることになる。
    Command {
        id: menu::IDM_PREVIEW_LOAD_FULL,
        name: "preview-load-full",
        name_key: "cmd-preview-load-full",
        menu_key: Some("menu-preview-load-full"),
        glyph: None,
        aliases: &["load-full-text", "preview-full"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // 除外パターンで止めたファイルを読み込む（#1471）。「止めていない」はコントローラー側が
    // トーストで返す（#2002 と同じ切り分け）。メニューバーには載せない——常設の入口は
    // プレビューの右クリックとコマンドパレット。既定キーも配らない。
    Command {
        id: menu::IDM_PREVIEW_LOAD_EXCLUDED,
        name: "preview-load-excluded",
        name_key: "cmd-preview-load-excluded",
        menu_key: Some("menu-preview-load-excluded"),
        glyph: None,
        aliases: &["preview-load", "load-preview"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // 画像プレビューの操作（#1488）。有効条件は常に真にしてある——「画像を映していない」
    // 「ペインを閉じている」はコントローラー側がトーストで返す（#1361・#2002 と同じ切り分け）。
    // 有効条件へ入れると `CommandContext` がプレビューの内部状態（いま映している内容の種別）を
    // 抱え、選択が動くたびの評価に持ち込まれる。メニューバーには載せない（`menu.rs` の
    // `MENU_TREE` へは足さない）——常設の入口はプレビューの右クリックとコマンドパレット。
    // 7 本を「表示」へ並べると既存の項目数が 1.3 倍になる。
    Command {
        id: menu::IDM_PREVIEW_ROTATE_LEFT,
        name: "preview-rotate-left",
        name_key: "cmd-preview-rotate-left",
        menu_key: Some("menu-preview-rotate-left"),
        glyph: None,
        aliases: &["rotate-left", "preview-rotate-ccw"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_ROTATE_RIGHT,
        name: "preview-rotate-right",
        name_key: "cmd-preview-rotate-right",
        menu_key: Some("menu-preview-rotate-right"),
        glyph: None,
        aliases: &["rotate-right", "preview-rotate-cw"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_FLIP_HORIZONTAL,
        name: "preview-flip-horizontal",
        name_key: "cmd-preview-flip-horizontal",
        menu_key: Some("menu-preview-flip-horizontal"),
        glyph: None,
        aliases: &["flip-horizontal", "flip-h"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_FLIP_VERTICAL,
        name: "preview-flip-vertical",
        name_key: "cmd-preview-flip-vertical",
        menu_key: Some("menu-preview-flip-vertical"),
        glyph: None,
        aliases: &["flip-vertical", "flip-v"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_ZOOM_ACTUAL,
        name: "preview-actual-size",
        name_key: "cmd-preview-zoom-actual",
        menu_key: Some("menu-preview-zoom-actual"),
        glyph: None,
        aliases: &["actual-size", "zoom-100"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_ZOOM_FIT,
        name: "preview-fit",
        name_key: "cmd-preview-zoom-fit",
        menu_key: Some("menu-preview-zoom-fit"),
        glyph: None,
        aliases: &["fit-to-window", "zoom-fit"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_COPY_IMAGE,
        name: "preview-copy-image",
        name_key: "cmd-preview-copy-image",
        menu_key: Some("menu-preview-copy-image"),
        glyph: None,
        aliases: &["copy-image"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_COPY_TEXT,
        name: "preview-copy-text",
        name_key: "cmd-preview-copy-text",
        menu_key: Some("menu-preview-copy-text"),
        glyph: None,
        // 既定キーを持たないのは `preview-copy-image` と同じ（既定キーは配らない）。
        // `Ctrl+C` は束縛ではなくレーンの固定処理なので、ツールチップの表記にも出ない。
        aliases: &["copy-text", "copy-selection"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // プレビューの送り（#1408）。実体は一覧のカーソル移動で、プレビューはカーソルに追随して
    // 切り替わる。`enabled: always` なのは、プレビューの表示・非表示という内部状態を
    // `CommandContext` へ持ち込まないため（他の `IDM_PREVIEW_*` と同じ切り分け）。
    // 非表示のとき・端に達したときはコントローラー側がトーストで返す。
    // 既定キーを持たないのは、空きキーがあっても既定では配らないという方針のため
    // （常設の入口はコマンドパレットとプレビューの右クリックメニュー）。
    Command {
        id: menu::IDM_PREVIEW_NEXT,
        name: "preview-next",
        name_key: "cmd-preview-next",
        menu_key: Some("menu-preview-next"),
        glyph: None,
        aliases: &["next-file", "preview-advance"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_PREV,
        name: "preview-prev",
        name_key: "cmd-preview-prev",
        menu_key: Some("menu-preview-prev"),
        glyph: None,
        aliases: &["prev-file", "previous-file"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // プレビューのスライドショー（#2015）。実体は `IDM_PREVIEW_NEXT` と同じ送りを主窓のタイマーが
    // 一定間隔で叩くだけで、送りの規則そのものは持たない。`enabled: always` と既定キーを持たないこと
    // は送りの 2 本（`preview-next` / `preview-prev`）と同じ理由（内部状態を `CommandContext` へ
    // 持ち込まない・空きキーがあっても既定では配らない）。
    Command {
        id: menu::IDM_PREVIEW_SLIDESHOW,
        name: "preview-slideshow",
        name_key: "cmd-preview-slideshow",
        menu_key: Some("menu-preview-slideshow"),
        glyph: None,
        aliases: &["slideshow", "preview-slideshow-toggle"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // 書庫のファイル名エンコーディング指定（#1502）。プレビュー側（#1361）と同じく、ここで開く
    // のはポップアップだけなので常に有効にし、「対象の書庫が無い」「その形式はコードページを
    // 使わない」はコントローラー側がトーストで返す。有効条件へ入れると `CommandContext` が
    // 選択項目の provider 解決を抱え、選択が動くたびの評価に持ち込まれる。
    Command {
        id: menu::IDM_ARCHIVE_ENCODING,
        name: "archive-encoding",
        name_key: "cmd-archive-encoding",
        menu_key: Some("menu-archive-encoding"),
        glyph: None,
        // `codepage` は `preview-encoding` が既に持つので重ねない（エイリアスは一意）。
        aliases: &["zip-encoding", "archive-charset"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // 書庫のパスワードを利用者が明示的に預ける（#2177）。エンコーディング（#1502）と同じく、
    // ここで開くのはダイアログだけなので常に有効にし、「対象の書庫が無い」「その形式は鍵を
    // 受け付けない」はコントローラー側がトーストで返す。有効条件へ入れると `CommandContext` が
    // 選択項目の provider 解決を抱え、選択が動くたびの評価に持ち込まれる。
    Command {
        id: menu::IDM_ARCHIVE_PASSWORD,
        name: "archive-password",
        name_key: "cmd-archive-password",
        menu_key: Some("menu-archive-password"),
        glyph: None,
        aliases: &["archive-key", "zip-password"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_APPLY_VIEWPROPS,
        name: "apply-view-props",
        // メニュー専用（`cmd-*` キーを持たない）。`name_key` はここでは参照されない。
        name_key: "menu-view-apply-viewprops",
        menu_key: Some("menu-view-apply-viewprops"),
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // 個別ビュー設定の破棄（#1492）。上の一括適用と違いパレットにも載せる——低頻度で
    // メニューの位置を覚えていない操作ほど、名前で引ける入口が要る（一括適用のほうは
    // サブツリー全体を書き換えるので、探し当てて即実行される場所には置かない）。
    //
    // 有効条件は `always`。「このフォルダーに個別設定があるか」は config 読み取りなので、
    // 選択が動くたびに評価される `CommandContext`（#1266）へは入れられない。無かったことは
    // 実行時にトーストで返す（`preview-encoding` / `archive-encoding` と同じ扱い）。
    Command {
        id: menu::IDM_VIEW_RESET_VIEWPROPS,
        name: "reset-view-props",
        name_key: "cmd-view-reset-props",
        menu_key: Some("menu-view-reset-props"),
        glyph: None,
        aliases: &["reset-view", "default-view"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // ===== 設定 / ヘルプ =====
    Command {
        id: menu::IDM_SETTINGS_OPEN,
        name: "settings",
        name_key: "cmd-settings-open",
        menu_key: Some("menu-settings-open"),
        glyph: Some(glyph::SETTINGS),
        aliases: &["config", "preferences", "options"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // 設定一式の書き出し / 読み込み（#1504）。既定キーは配らない——設定を丸ごと
    // 置き換える操作は、押し間違いで走ってよいものではない（`[keybindings]` で明示的に
    // 割り当てることはできる）。
    Command {
        id: menu::IDM_SETTINGS_EXPORT,
        name: "settings-export",
        name_key: "cmd-settings-export",
        menu_key: Some("menu-settings-export"),
        glyph: None,
        aliases: &["export-settings", "backup-settings"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_SETTINGS_IMPORT,
        name: "settings-import",
        name_key: "cmd-settings-import",
        menu_key: Some("menu-settings-import"),
        glyph: None,
        aliases: &["import-settings", "restore-settings"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_HELP_ABOUT,
        name: "about",
        // メニュー専用（`cmd-*` キーを持たない）。
        name_key: "menu-help-about",
        menu_key: Some("menu-help-about"),
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // キーボードショートカット一覧（#906）。既定キーは `F1`（束縛テーブル側で定義）。
    Command {
        id: menu::IDM_HELP_SHORTCUTS,
        name: "shortcuts",
        name_key: "cmd-shortcuts-help",
        menu_key: Some("menu-help-shortcuts"),
        glyph: Some(glyph::SHORTCUTS),
        aliases: &["keys", "keyboard", "cheatsheet", "help"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // 通知履歴の一覧（#1411）。自動消去されたトーストを後から見返す。既定キーは持たない
    // （メニューとコマンドパレットから起動。`[keybindings]` で任意に割り当てられる）。
    Command {
        id: menu::IDM_TOOLS_NOTIFICATIONS,
        name: "notifications",
        name_key: "cmd-notifications",
        menu_key: Some("menu-notifications"),
        glyph: Some(glyph::NOTIFICATIONS),
        aliases: &["notification-history", "toasts"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // 操作ログ（#1449）。再起動をまたいで残るファイル操作の記録を検索・エクスポートする。
    // 既定キーは持たない（メニューとコマンドパレットから起動。`[keybindings]` で任意に
    // 割り当てられる）。
    Command {
        id: menu::IDM_TOOLS_OPERATION_LOG,
        name: "operation-log",
        name_key: "cmd-operation-log",
        menu_key: Some("menu-operation-log"),
        glyph: Some(glyph::LOG),
        aliases: &["file-log", "operation-history"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // ジョブ一覧（#2019）。Exclusive レーンの順番待ちは UI から見えないので、実行中・待機中を
    // 並べて個別に止められるようにする。既定キーは持たない（メニューとコマンドパレットから
    // 起動。`[keybindings]` で任意に割り当てられる）。
    Command {
        id: menu::IDM_TOOLS_JOB_LIST,
        name: "jobs",
        name_key: "cmd-job-list",
        menu_key: Some("menu-job-list"),
        glyph: Some(glyph::JOBS),
        aliases: &["job-list", "queue", "tasks"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // ウィンドウを主モニター中央へ（#1419）。モニター構成が変わってウィンドウを見失ったときの
    // 手動の復帰手段。既定キーは持たない（`[keybindings]` で割り当てられる）。
    Command {
        id: menu::IDM_WINDOW_CENTER,
        name: "center-window",
        name_key: "cmd-window-center",
        menu_key: None,
        glyph: None,
        aliases: &["center", "recenter"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // ===== ネットワーク / クラウド（先頭エイリアス＝表示名に含まれない情報的な代表語）=====
    Command {
        id: menu::IDM_NET_SMB_CONNECT,
        name: "smb-connect",
        name_key: "cmd-smb-connect",
        menu_key: Some("menu-smb-connect"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_SMB_CONNECTIONS,
        name: "smb-connections",
        name_key: "cmd-smb-connections",
        menu_key: Some("menu-smb-connections"),
        glyph: Some(glyph::NETWORK),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_SFTP_CONNECT,
        name: "sftp-connect",
        name_key: "cmd-sftp-connect",
        menu_key: Some("menu-sftp-connect"),
        glyph: None,
        aliases: &["ssh"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_FTP_CONNECT,
        name: "ftp-connect",
        name_key: "cmd-ftp-connect",
        menu_key: Some("menu-ftp-connect"),
        glyph: None,
        aliases: &["ftps"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_WEBDAV_CONNECT,
        name: "webdav-connect",
        name_key: "cmd-webdav-connect",
        menu_key: Some("menu-webdav-connect"),
        glyph: None,
        aliases: &["davs", "nextcloud", "owncloud", "nas"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_S3_CONNECT,
        name: "s3-connect",
        name_key: "cmd-s3-connect",
        menu_key: Some("menu-s3-connect"),
        glyph: None,
        aliases: &["aws", "amazon", "minio", "wasabi", "r2", "bucket"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_SEAFILE_CONNECT,
        name: "seafile-connect",
        name_key: "cmd-seafile-connect",
        menu_key: Some("menu-seafile-connect"),
        glyph: None,
        aliases: &["seafile", "seahub"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_MEGA_CONNECT,
        name: "mega-connect",
        name_key: "cmd-mega-connect",
        menu_key: Some("menu-mega-connect"),
        glyph: None,
        aliases: &["mega"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        // #1329: SFTP / FTP / WebDAV / S3 の接続管理。`connections` を代表語に取るのは、
        // これまでこの語で出るのが SMB とクラウドの管理だけで、接続型 FS の保存済み接続に
        // 辿り着く手段が無かったため。
        id: menu::IDM_NET_CONNECTIONS,
        name: "connection-manage",
        name_key: "cmd-connection-manage",
        menu_key: Some("menu-connection-manage"),
        glyph: Some(glyph::CONNECTIONS),
        aliases: &["connections", "disconnect"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_M365_LOGIN,
        name: "m365-login",
        name_key: "cmd-m365-login",
        menu_key: Some("menu-microsoft365-login"),
        glyph: None,
        aliases: &["microsoft-login", "office-login"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_M365_LOGOUT,
        name: "m365-logout",
        name_key: "cmd-m365-logout",
        menu_key: Some("menu-microsoft365-logout"),
        glyph: None,
        aliases: &["microsoft-logout", "office-logout"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_ODP_LOGIN,
        name: "onedrive-login",
        name_key: "cmd-onedrive-login",
        menu_key: Some("menu-onedrive-personal-login"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_ODP_LOGOUT,
        name: "onedrive-logout",
        name_key: "cmd-onedrive-logout",
        menu_key: Some("menu-onedrive-personal-logout"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_GD_LOGIN,
        name: "google-drive-login",
        name_key: "cmd-google-drive-login",
        menu_key: Some("menu-google-drive-login"),
        glyph: None,
        aliases: &["gdrive-login"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_GD_LOGOUT,
        name: "google-drive-logout",
        name_key: "cmd-google-drive-logout",
        menu_key: Some("menu-google-drive-logout"),
        glyph: None,
        aliases: &["gdrive-logout"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_DROPBOX_LOGIN,
        name: "dropbox-login",
        name_key: "cmd-dropbox-login",
        menu_key: Some("menu-dropbox-login"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_DROPBOX_LOGOUT,
        name: "dropbox-logout",
        name_key: "cmd-dropbox-logout",
        menu_key: Some("menu-dropbox-logout"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_BOX_LOGIN,
        name: "box-login",
        name_key: "cmd-box-login",
        menu_key: Some("menu-box-login"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_BOX_LOGOUT,
        name: "box-logout",
        name_key: "cmd-box-logout",
        menu_key: Some("menu-box-logout"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_PCLOUD_LOGIN,
        name: "pcloud-login",
        name_key: "cmd-pcloud-login",
        menu_key: Some("menu-pcloud-login"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_PCLOUD_LOGOUT,
        name: "pcloud-logout",
        name_key: "cmd-pcloud-logout",
        menu_key: Some("menu-pcloud-logout"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_CLOUD_MANAGE,
        name: "cloud-manage",
        name_key: "cmd-cloud-manage",
        menu_key: Some("menu-cloud-manage"),
        glyph: Some(glyph::CLOUD),
        aliases: &["cloud-connections", "cloud-accounts"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
];

/// `id` のコマンド定義を引く。
pub fn by_id(id: usize) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id == id)
}

/// `id` のコマンドが `ctx` の文脈で実行可能か。未知の id は素通し（有効）にする
/// （判定漏れでボタンが死ぬより、押して no-op のほうが安全）。
pub fn enabled(id: usize, ctx: &CommandContext) -> bool {
    by_id(id).is_none_or(|c| (c.enabled)(ctx))
}

/// `id` のコマンドの表示名。ショートカットがあればメニュー用にタブ区切りで併記する
/// （Win32 のメニューは `\t` 以降を右揃えのアクセラレータ表記として描く）。ツールバーの
/// 「…」オーバーフローメニュー用。キー表記は実効束縛表から導く（[`shortcut_label`]）。
///
/// キーは実行時に決まるため、リテラルを要求する `fl!` ではなく
/// [`tr`](crate::infrastructure::i18n::tr) で解決する。
pub fn display_name(id: usize) -> String {
    use crate::infrastructure::i18n::tr;

    let Some(c) = by_id(id) else {
        return String::new();
    };
    let name = tr(c.name_key);
    match shortcut_label(id) {
        Some(keys) => format!("{name}\t{keys}"),
        None => name,
    }
}

/// 束縛表（[`binding::Binding`]）に載らないが実際に効くキー（id, chord）。
///
/// `Backspace` は予約キー（`parse::is_reserved`）で束縛表に載らないが、一覧ビューの
/// `ILVN_BACKSPACE` 通知を `listview_notify_handler` が親フォルダーへの移動として処理する
/// ＝実際に効く。表記から落とすと上へ戻るボタンのツールチップからキーが消える。
const KEYS_OUTSIDE_TABLE: &[(usize, Chord)] = &[(
    menu::IDM_NAV_UP,
    Chord {
        key: VK_BACK.0,
        ctrl: false,
        shift: false,
        alt: false,
    },
)];

/// `id` のコマンドのショートカット表記を実効束縛表から導く（#2372）。
///
/// 再割当（`[keybindings]`）・解除・インクリメンタルサーチ起動修飾との衝突は実効表が
/// 既に反映しているので、手書きの表記と違って食い違わない。割当が無ければ `None`。
pub fn shortcut_label(id: usize) -> Option<String> {
    shortcut_label_in(&binding::effective(), id)
}

/// [`shortcut_label`] の本体（実効表を引数に取る純関数）。
///
/// `table` のうち `id` の束縛を表の順に（scope を問わず）表記し、続けて
/// [`KEYS_OUTSIDE_TABLE`] を足す。重複は先勝ちで除き、[`parse::KEY_SEPARATOR`] で連結する。
///
/// scope で絞らず注記も付けないのは、置き換え前の手書き表記と同じ扱い（List 専用の
/// `プロパティ (A)` を注記なしで出していた）に揃えるため。どの文脈で効くかはショートカット
/// 一覧（F1）が注記付きで示す。
///
/// [`parse::KEY_SEPARATOR`]: crate::presentation::keyboard::binding::parse::KEY_SEPARATOR
fn shortcut_label_in(table: &[binding::Binding], id: usize) -> Option<String> {
    use crate::presentation::keyboard::binding::parse;

    let from_table = table
        .iter()
        .filter(|b| b.command == id)
        .map(|b| parse::display_sequence(b.chord, b.then));
    let outside = KEYS_OUTSIDE_TABLE
        .iter()
        .filter(|&&(i, _)| i == id)
        .map(|&(_, chord)| parse::display_chord(chord));
    let mut labels: Vec<String> = Vec::new();
    for label in from_table.chain(outside) {
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    (!labels.is_empty()).then(|| labels.join(parse::KEY_SEPARATOR))
}

/// メニューバーのポップアップ `hmenu` に対して、コマンドの有効/無効を現在の文脈で反映する
/// （#876）。`WM_INITMENUPOPUP` から呼ぶ。
///
/// 触るのは**空の文脈で無効化しうる文脈依存コマンド**（コピー / 移動 / 削除 / 名前の変更 /
/// すべて選択 / 新規フォルダー等）だけに限る。常時有効なコマンドの状態は他コンポーネントの
/// 判断を尊重して触らない。`hmenu` に無い id への `EnableMenuItem` は no-op のため、開いた
/// サブメニューに含まれる項目だけが実際に更新される。
pub fn apply_menu_enable(hmenu: HMENU, ctx: &CommandContext) {
    for c in COMMANDS {
        // 空文脈でも有効なら文脈非依存。状態を触らない。
        if (c.enabled)(&CommandContext::default()) {
            continue;
        }
        let flag = if (c.enabled)(ctx) {
            MF_ENABLED
        } else {
            MF_GRAYED
        };
        unsafe {
            let _ = EnableMenuItem(hmenu, c.id as u32, MENU_ITEM_FLAGS(MF_BYCOMMAND.0 | flag.0));
        }
    }
}

/// メニューバーのポップアップ `hmenu` に対して、トグルコマンドの現在状態をチェックマークとして
/// 反映する（#1266）。[`apply_menu_enable`] と同じく `WM_INITMENUPOPUP` から呼ぶ。
///
/// 触るのは [`Command::checked`] を持つコマンドだけ。状態はペイン / タブ / フォルダー単位で
/// 変わるため、**メニューを開くたびに現在値から付け直す**（実行時に更新する形だと、切替で
/// 取り残されて実物とずれる）。`hmenu` に無い id への `CheckMenuItem` は `-1` を返す no-op
/// なので、開いたサブメニューに含まれる項目だけが実際に更新される。
pub fn apply_menu_check(hmenu: HMENU, ctx: &CommandContext) {
    for c in COMMANDS {
        let Some(checked) = c.checked else {
            continue;
        };
        let flag = if checked(ctx) {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        unsafe {
            CheckMenuItem(hmenu, c.id as u32, MF_BYCOMMAND.0 | flag.0);
        }
    }
}

// ===== コマンドパレット（#42）のファジー照合 =====

/// ファジー照合スコア。大きいほど良い一致。非マッチは `None`。
///
/// 優先度は「前方一致 > 部分一致 > 部分列（ファジー）」。同種内では対象が短い/一致位置が早い
/// ものを高く評価する。空クエリは全件一致（`Some(0)`）。大文字小文字は無視する。
pub fn fuzzy_score(query: &str, target: &str) -> Option<i32> {
    let q = query.to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let t = target.to_lowercase();
    let t_len = t.chars().count() as i32;

    if t.starts_with(&q) {
        // 前方一致: 最優先。対象が短いほど高い。
        return Some(3000 - t_len);
    }
    if let Some(byte_pos) = t.find(&q) {
        // 部分一致: 一致位置が早い/対象が短いほど高い。
        let char_pos = t[..byte_pos].chars().count() as i32;
        return Some(2000 - char_pos - t_len);
    }
    if is_subsequence(&q, &t) {
        // 部分列（ファジー）: 対象が短いほど高い。
        return Some(1000 - t_len);
    }
    None
}

/// コマンド名の完全一致スコア。[`fuzzy_score`] のどの帯（前方一致 3000 / 部分一致 2000 /
/// 部分列 1000）よりも高い。
const SCORE_EXACT_NAME: i32 = 6000;
/// エイリアスの完全一致スコア。コマンド名の完全一致には劣るが、他のどの一致より高い。
///
/// この 2 段が #1325（`duplicate` と打つと「重複ファイルを検索」が先頭に来て「複製」が実行
/// できない）の再発を止める。語空間が一意（`aliases_are_globally_unique`）なので、完全一致した
/// 時点で候補は 1 つに定まる。
const SCORE_EXACT_ALIAS: i32 = 5000;

/// コマンド名・エイリアスの語形。小文字 ASCII / 数字とハイフン区切りだけを許す
/// （`^[a-z0-9]+(-[a-z0-9]+)*$`）。
///
/// 空白入り（かつて `"delete permanently"`）や詰め語（`newfolder`）が混在すると、規約が
/// 「読めばわかる」ものでなくなり、追加のたびに揺れが増える。
///
/// 内蔵コマンドは `command_names_are_well_formed` が、ユーザー定義コマンドのエイリアス
/// （#1344）は [`user_entries::resolve`] が、**同じこの関数**で見る——規約が 2 つあると
/// 「設定ダイアログは通すのに内蔵と同じ土俵に乗らない語」ができる。
pub fn is_well_formed_word(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && !word.ends_with('-')
        && !word.contains("--")
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// 照合用の正規化。小文字化し、語の区切り（`-` / `_`）を落とす。
///
/// コマンド名は `copy-path` のようにハイフン区切りで持つが、ユーザーは `copypath` と詰めて
/// 打つことがある。ここで両者を同じ語に畳んでおくと、どちらでも完全一致として扱える。
/// `_` も落とすのは、`config.toml` の `[keybindings]` が #1355 以前は snake_case で書かれて
/// いたため（`delete_permanent` を `delete-permanent` として引けるようにする）。
///
/// コマンド名の同一視はパレットと設定ファイルで**同じ規則**でなければならない（片方だけ
/// 厳格だと、パレットで通る綴りが設定ファイルでは「不明なコマンド名」になる）。そのため
/// 旧コマンド名を引く
/// [`binding::command_for_name`](crate::presentation::keyboard::binding::command_for_name) も
/// これを使う。
pub fn normalize_word(s: &str) -> String {
    s.to_lowercase().replace(['-', '_'], "")
}

/// コマンド名 / エイリアスからコマンド定義を引く。区切り（`-` / `_`）と大文字小文字は無視する。
///
/// `config.toml` の `[keybindings]`（#41）がユーザーの書いたコマンド名を引き当てるのに使う。
/// キー割当と パレットで別々の名前を持たせないための単一の入口である（#1355）。
///
/// **エイリアスまで見る**（#1528）。パレットの完全一致（[`best_score`]）とユーザー定義コマンドの
/// 採否（[`user_entries`] は内蔵のエイリアスも予約語として押さえ、同じ綴りのユーザーコマンドを
/// 拒む）は元からエイリアスを含む語空間で動いており、`[keybindings]` だけが名前しか見ないと
/// 「内蔵に予約されているのにどこからも引けない語」ができる。
///
/// **名前が常にエイリアスに勝つ**——`aliases_are_globally_unique` が語空間の一意を保証している
/// ので現状は両者が食い違うことはないが、一致の段を分けておかないと将来エイリアスを足した
/// 瞬間に既存の名前が引けなくなりうる。
pub fn by_name(name: &str) -> Option<&'static Command> {
    let q = normalize_word(name);
    if q.is_empty() {
        return None;
    }
    COMMANDS
        .iter()
        .find(|c| normalize_word(c.name) == q)
        .or_else(|| {
            COMMANDS
                .iter()
                .find(|c| c.aliases.iter().any(|a| normalize_word(a) == q))
        })
}

/// 機能名 / コマンド名 / エイリアスのうち最も良いスコアを返す。非マッチは `None`。
///
/// 優先度は「コマンド名の完全一致 > エイリアスの完全一致 > 前方一致 > 部分一致 > 部分列」。
/// 機能名（日本語）には完全一致の段を設けない——IME で打てる利点はあっても、識別子として
/// 一意なのはコマンド名だけだからである。
pub fn best_score(query: &str, display_name: &str, name: &str, aliases: &[&str]) -> Option<i32> {
    let q = normalize_word(query);
    if !q.is_empty() {
        if normalize_word(name) == q {
            return Some(SCORE_EXACT_NAME);
        }
        if aliases.iter().any(|a| normalize_word(a) == q) {
            return Some(SCORE_EXACT_ALIAS);
        }
    }

    let mut best = fuzzy_score(query, display_name);
    let mut consider = |s: Option<i32>| {
        if let Some(s) = s {
            best = Some(best.map_or(s, |b: i32| b.max(s)));
        }
    };
    for t in std::iter::once(name).chain(aliases.iter().copied()) {
        consider(fuzzy_score(query, t));
        // ハイフンを落とした形でも当てる。`copyp` は `copy-path` の前方一致にならないが、
        // `copypath` の前方一致にはなる（素の照合だけだと部分列の弱い一致に落ちる）。
        let nt = normalize_word(t);
        if nt != t {
            consider(fuzzy_score(&q, &nt));
        }
    }
    best
}

/// コマンドパレット（#42）の候補を選んだときに何を実行するか。
///
/// **ユーザー定義コマンドを並び順 index で持たない**のが肝（PR #1534 レビュー P2）。候補は
/// パレットを開いた時点のスナップショットだが、実行は選択後で、その間に config が外部から
/// 編集・同期されうる。index で持つと「同じ位置に別の登録が入れ替わった」ときに、画面で選んだ
/// のとは違う**任意の外部プロセス**が起動する（範囲外だけを弾く既存のガードでは検出できない）。
/// エイリアスは登録の同一性を表すので、実行時に引き直しても指す先がずれない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteTarget {
    /// 内蔵コマンド。`WM_COMMAND(id)` をメインウィンドウへ送る。
    Builtin(usize),
    /// ユーザー定義コマンド（#1344）。このエイリアスで実行時に設定から引き直す。
    UserCommand(String),
}

/// コマンドパレット（#42）のドロップダウン 1 行ぶん。
///
/// 内蔵コマンドとユーザー定義コマンド（#1344）が同じ列に混ざるため、`&'static Command` では
/// 表せない（後者は設定由来で寿命が `'static` でない）。UI が必要とするのは
/// **実行対象と出す文言**だけなので、それだけを所有する形にする。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteEntry {
    /// 選んだときの実行対象。
    pub target: PaletteTarget,
    /// ドロップダウンに出す 1 行（機能名＋コマンド名）。
    pub label: String,
}

/// コマンドパレット（#42）の候補を、スコアの高い順に返す。
///
/// 掲載対象は次の 2 つで、同じ土俵で並べ替える:
///
/// - 内蔵コマンド: パレット掲載（`in_palette`）かつ**現在の文脈で実行可能**なもの（#876）
/// - ユーザー定義コマンド（#1344）: 名指しできる登録（[`user_entries::resolve`] の採用ぶん）
///
/// ユーザー定義側に文脈の絞り込みを掛けないのは、実行できるかがマクロの値の有無で決まり
/// （`$O` だけの登録は逆ペインさえローカルなら動く）、[`CommandContext`] では表せないため。
/// 判定は起動時に `UserCommandController` が行い、駄目ならトーストで理由を示す——「押せるのに
/// 何も起きない」より「グレーで押せない」ほうが害が大きい、という [`needs_target`] と同じ方針。
///
/// 同点は宣言順（安定ソート）を保ち、内蔵が先に並ぶ。語空間が一意なので完全一致した時点で
/// 候補は 1 つに定まり、順位争いは起きない。
///
/// 絞り込みと並べ替えをここへ置くのは、テストが UI と同じ経路を叩けるようにするため（#1355）。
/// 呼び出し側で組み立て直すと、テストが通っても実機のパレットは直らない。
pub fn palette_candidates(
    query: &str,
    ctx: &CommandContext,
    user: &[user_entries::UserEntry],
) -> Vec<PaletteEntry> {
    let mut scored: Vec<(i32, PaletteEntry)> = COMMANDS
        .iter()
        .filter(|c| c.in_palette && (c.enabled)(ctx))
        .filter_map(|c| {
            let display = crate::infrastructure::i18n::tr(c.name_key);
            let score = best_score(query, &display, c.name, c.aliases)?;
            Some((
                score,
                PaletteEntry {
                    target: PaletteTarget::Builtin(c.id),
                    label: palette_label(&display, c.name),
                },
            ))
        })
        .collect();

    scored.extend(user.iter().filter_map(|e| {
        let score = best_score(query, &e.display, &e.alias, &[])?;
        Some((
            score,
            PaletteEntry {
                target: PaletteTarget::UserCommand(e.alias.clone()),
                label: palette_label(&e.display, &e.alias),
            },
        ))
    }));

    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, entry)| entry).collect()
}

/// パレットのドロップダウンに出す 1 行。機能名に**常に**コマンド名を併記する（#1355）。
///
/// 併記が「一意なときだけ」だった頃（`representative`）は、`login` / `logout` のように重複する
/// 語を持つコマンドが英語名を一切名乗らず、IME なしで何と打てばよいか画面から分からなかった。
/// ユーザー定義コマンド（#1344）も同じ形で、表示名にエイリアスを併記する。
fn palette_label(display: &str, name: &str) -> String {
    format!("{display}  —  {name}")
}

/// `q` の文字が `t` に順序を保って（連続でなくても）すべて現れるか。
fn is_subsequence(q: &str, t: &str) -> bool {
    let mut tc = t.chars();
    for qc in q.chars() {
        if !tc.any(|c| c == qc) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 全条件が揃った状態。個々のテストは必要な条件だけを崩す。トグル状態（#1266）も
    /// すべて ON にしておき、チェック述語のテストは必要なものだけを落とす。
    fn full() -> CommandContext {
        CommandContext {
            has_target: true,
            has_items: true,
            // 一覧にフォーカスがある状態（#1412）。ツリー側の分岐は専用テストで崩す。
            list_focused: true,
            // 一覧でフォルダーを 1 つだけ選んでいる状態（#1501）。
            single_folder_target: true,
            writable: true,
            target_writable: true,
            // 横断集約一覧（#1644）は「揃った状態」ではない——普通のフォルダーを開いている
            // 前提で、移動は `target_writable` だけで有効になる。分岐は専用テストで崩す。
            rows_resolve_own_fs: false,
            // Shell 一覧（#2414）も同じく「揃った状態」ではない。分岐は専用テストで崩す。
            shell_listing: false,
            // 同期フォルダーのルート（#2449）も「揃った状態」ではない。専用テストで崩す。
            synced_root_target: false,
            // ツリーの改名できない疑似ノード（#2461）も「揃った状態」ではない。専用テストで崩す。
            unrenamable_tree_target: false,
            has_parent: true,
            clipboard_has_files: true,
            clipboard_has_content: true,
            clipboard_history_nonempty: true,
            has_real_dest: true,
            local_dest: true,
            // 取り外し可能なドライブ上（#1495）。
            drive_ejectable: true,
            // subst ドライブ上（#1414）。
            drive_is_subst: true,
            // ネットワークドライブ上（#1378）。
            drive_is_network: true,
            // ごみ箱を開いている状態（#1326）。復元系はここが偽だと無効になる。
            in_recycle_bin: true,
            // 検索結果ロケーション（#2261）は `has_real_dest: true` の「揃った状態」とは
            // 両立しない——普通のフォルダーを開いている前提で、複製は `has_real_dest` だけで
            // 有効になる。分岐は専用テストで崩す（`cross_fs_listing` と同じ扱い）。
            in_search_view: false,
            can_go_back: true,
            can_go_forward: true,
            tree_visible: true,
            toolbar_visible: true,
            folder_bar_visible: true,
            status_bar_visible: true,
            // ペイン分割（#1496）も排他の 2 択で「全て ON」に相当する状態が無い。2 ペイン側を
            // 置き、単一ペイン側のチェック述語は専用テストで崩す。
            dual_pane: true,
            grid_view: true,
            // アイコンサイズ段（#883）は bool ではなく排他の値なので「全て ON」に相当する状態が
            // 無い。既定（中）を置き、段のチェック述語は専用テストで個別に確かめる。
            icon_size: Default::default(),
            // グループ表示の基準（#880）も同じく排他の値。既定（グループ化なし）を置く。
            group_role: None,
            // ソート（#1480）も排他の値。ビュー未初期化を置き、述語は専用テストで確かめる。
            sort: None,
            show_hidden: true,
            flattened: true,
            preview_visible: true,
            info_pane_visible: true,
            preview_floating: true,
            preview_window_topmost: true,
            side_pane_open: true,
            auto_update_paused: true,
            nav_sync_on: true,
            tree_locked: true,
            global_hide_suspended: true,
            filter_held: true,
            held_filter_scoped: true,
        }
    }

    /// 空文脈で無効化しうる（＝文脈依存の）コマンドを列挙する。
    fn context_gated() -> Vec<&'static Command> {
        COMMANDS
            .iter()
            .filter(|c| !(c.enabled)(&CommandContext::default()))
            .collect()
    }

    /// 同じ id を 2 度掲載していないこと。
    ///
    /// **`IDM_*` 定数どうしの値の衝突はここでは検出できない**（レジストリ未掲載の
    /// [`menu::IDM_EDIT_CUT`] のような定数が対象外になるため）。定数側の重複は
    /// `menu` モジュールの `menu_ids_are_unique` が [`menu::ALL_MENU_IDS`] 全体を見て落とす。
    #[test]
    fn ids_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for c in COMMANDS {
            assert!(
                seen.insert(c.id),
                "コマンド id {} が COMMANDS に重複掲載されている",
                c.id
            );
        }
    }

    /// レジストリの id がすべて `menu.rs` 由来であること（#1015）。
    ///
    /// `Command { id: 198, .. }` のように定数を介さず生の数値を書くと、`menu` 側の重複検査を
    /// すり抜けたまま既存 id と衝突しうる。ここで両者を突き合わせて塞ぐ。
    #[test]
    fn registry_ids_are_defined_in_menu() {
        for c in COMMANDS {
            assert!(
                menu::ALL_MENU_IDS.iter().any(|&(_, id)| id == c.id),
                "レジストリの id={} に対応する IDM_* 定数が menu.rs に無い",
                c.id
            );
        }
    }

    #[test]
    fn menu_and_palette_entries_have_required_keys() {
        for c in COMMANDS {
            if let Some(mk) = c.menu_key {
                assert!(mk.starts_with("menu-"), "{} の menu_key は menu-*", c.id);
            }
            if c.in_palette {
                assert!(
                    c.name_key.starts_with("cmd-"),
                    "パレット掲載 {} の name_key は cmd-*",
                    c.id
                );
            }
        }
    }

    // ===== 実効束縛表からのショートカット表記（#2372）=====

    /// 実効表を config から作る（グローバルの実効表を触らない）。`flat` は平らな
    /// `[keybindings]`、`tree` は `[keybindings.tree]`、`isearch_forward` は
    /// `[incremental_search] forward`。
    fn effective_table_for(
        flat: &[(&str, &str)],
        tree: &[(&str, &str)],
        isearch_forward: Option<&str>,
    ) -> Vec<binding::Binding> {
        use crate::domain::config::{AppConfig, IncrementalSearchConfig, KeybindingEntry};
        let mut map: std::collections::BTreeMap<String, KeybindingEntry> = flat
            .iter()
            .map(|(k, v)| (k.to_string(), KeybindingEntry::Command(v.to_string())))
            .collect();
        if !tree.is_empty() {
            map.insert(
                "tree".to_string(),
                KeybindingEntry::Section(
                    tree.iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                ),
            );
        }
        binding::merge::build_effective(&AppConfig {
            incremental_search: isearch_forward.map(|f| IncrementalSearchConfig {
                forward: Some(f.to_string()),
                backward: None,
                match_mode: None,
            }),
            keybindings: (!map.is_empty()).then_some(map),
            ..Default::default()
        })
        .table
    }

    /// 既定の束縛から導いた表記が、置き換え前の手書き表記（ja の値）をすべて含む。
    /// 導出への切り替えで既定の見た目が変わる（キーが欠ける・別物になる）退行を守る。
    #[test]
    fn shortcut_label_keeps_previous_default_labels() {
        let previous: &[(usize, &str)] = &[
            (menu::IDM_EDIT_COPY, "C"),
            (menu::IDM_EDIT_MOVE, "M"),
            (menu::IDM_EDIT_DELETE, "D"),
            (menu::IDM_EDIT_DELETE_PERMANENT, "Ctrl+D"),
            (menu::IDM_EDIT_RENAME, "R"),
            (menu::IDM_DIR_NEW, "K"),
            (menu::IDM_FILE_PROPERTIES, "A"),
            (menu::IDM_MARK_PATTERN, "G"),
            (menu::IDM_MARK_INVERT, "Shift+Home"),
            (menu::IDM_NAV_UP, "Backspace"),
            (menu::IDM_NAV_BACK, "Alt+←"),
            (menu::IDM_NAV_FORWARD, "Alt+→"),
            (menu::IDM_NAV_HISTORY_LIST, "Alt+↓"),
            (menu::IDM_PANE_SYNC_TO_OTHER, "O"),
            (menu::IDM_PANE_SYNC_FROM_OTHER, "Ctrl+O"),
            (menu::IDM_PANE_FOCUS_OTHER, "F6"),
            (menu::IDM_HELP_SHORTCUTS, "F1"),
            (menu::IDM_TOOLS_USER_COMMANDS, "Ctrl+U"),
        ];
        for &(id, expected) in previous {
            let label = shortcut_label_in(binding::BINDINGS, id)
                .unwrap_or_else(|| panic!("id {id} の表記が導けない（期待 {expected}）"));
            assert!(
                label
                    .split(binding::parse::KEY_SEPARATOR)
                    .any(|k| k == expected),
                "id {id}: 旧表記 {expected:?} が {label:?} に含まれない"
            );
        }
    }

    /// 再割当が表記へ追随する。旧キーを外して別キーを割り当てると新しいキーだけが出る
    /// （手書き表記では旧キーが残り続けた）。
    #[test]
    fn shortcut_label_follows_reassigned_key() {
        let table = effective_table_for(&[("K", ""), ("F9", "new-folder")], &[], None);
        assert_eq!(
            shortcut_label_in(&table, menu::IDM_DIR_NEW),
            Some("F9".to_string())
        );
    }

    /// 割当が無いコマンドは `None`（ツールチップ・「…」にキー欄を出さない）。解除した既定キーと、
    /// もともと既定キーを持たないコマンドの両方。
    #[test]
    fn shortcut_label_is_none_when_unassigned() {
        let table = effective_table_for(&[("K", "")], &[], None);
        assert_eq!(shortcut_label_in(&table, menu::IDM_DIR_NEW), None);
        assert_eq!(
            shortcut_label_in(binding::BINDINGS, menu::IDM_VIEW_GRID),
            None
        );
    }

    /// インクリメンタルサーチの起動修飾に食われたキーは表記から落ちる（#1380 の継承）。
    /// 起動修飾を `Ctrl` と明示すると `Ctrl+D` は押してもサーチが始まるだけなので、完全削除は
    /// 表記から `Ctrl+D` が落ちて `Shift+Delete`（英字でないので食われない）と、退避前の
    /// `Shift+D`（`LEGACY_SHIFT_FALLBACKS` が戻す。#2585）が残る。
    #[test]
    fn shortcut_label_drops_keys_taken_by_isearch() {
        let table = effective_table_for(&[], &[], Some("Ctrl"));
        assert_eq!(
            shortcut_label_in(&table, menu::IDM_EDIT_DELETE_PERMANENT),
            Some("Shift+Delete / Shift+D".to_string())
        );
        assert_eq!(
            shortcut_label_in(&table, menu::IDM_EDIT_DELETE),
            Some("D / Delete".to_string())
        );
    }

    /// 二段ストロークは 2 打の表記で出る。`then` を落とすと `X` だけが出て、実際には
    /// 効かない単打に見える。
    #[test]
    fn shortcut_label_shows_sequence_as_two_strokes() {
        let table = effective_table_for(&[("X K", "new-folder")], &[], None);
        assert_eq!(
            shortcut_label_in(&table, menu::IDM_DIR_NEW),
            Some("K / X K".to_string())
        );
    }

    /// 平らな束縛とスコープ付き束縛が同じキーを指しても表記は 1 回だけ出る
    /// （重複除去が無いと `F9 / F9` になる）。
    #[test]
    fn shortcut_label_dedupes_scoped_bindings() {
        let table = effective_table_for(&[("F9", "new-folder")], &[("F9", "new-folder")], None);
        assert_eq!(
            shortcut_label_in(&table, menu::IDM_DIR_NEW),
            Some("K / F9".to_string())
        );
    }

    /// `KEYS_OUTSIDE_TABLE` の chord は既定の束縛表に載っていない（許可リストが古くならない）。
    /// 束縛表へ載るようになったら項目は不要——残すと、利用者が束縛表側で外したキーを
    /// 表記だけが名乗り続ける。
    #[test]
    fn keys_outside_table_never_shadow_the_binding_table() {
        for &(id, chord) in KEYS_OUTSIDE_TABLE {
            assert!(
                !binding::BINDINGS
                    .iter()
                    .any(|b| b.command == id && b.chord == chord),
                "id {id} の {chord:?} は BINDINGS に載った。KEYS_OUTSIDE_TABLE から項目を削除すること"
            );
        }
    }

    #[test]
    fn target_commands_need_a_target() {
        let ctx = CommandContext {
            has_target: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_COPY,
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_RENAME,
            menu::IDM_FILE_PROPERTIES,
        ] {
            assert!(!enabled(id, &ctx), "id={id} should be disabled");
        }
    }

    /// 対象そのものを書き換えるコマンドは、その対象を書ける場所でだけ有効（#1328）。
    ///
    /// アーカイブ（読み取り専用 FS）をコンテンツペインで開いているときの状態を作る——
    /// `command_context` はこのフォーカスで `target_writable` に `writable` を流す。
    ///
    /// **`in_recycle_bin` も落とす**（#1600）。削除系はごみ箱でも有効になったので、`full()` の
    /// 「ごみ箱を開いている」を残したままだとアーカイブの状態を表さない。
    #[test]
    fn read_only_target_blocks_write_commands() {
        let ctx = CommandContext {
            writable: false,
            target_writable: false,
            in_recycle_bin: false,
            ..full()
        };
        // カレントへ直接書くもの（#873 の貼り付け・新規フォルダー / ファイル）。
        assert!(!enabled(menu::IDM_DIR_NEW, &ctx));
        assert!(!enabled(menu::IDM_FILE_NEW, &ctx));
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &ctx));
        // 対象そのものを消す／書き換えるもの。
        for id in [
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
            menu::IDM_EDIT_RENAME,
            menu::IDM_BATCH_RENAME,
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_FILE_TIMESTAMP,
            menu::IDM_FILE_UNBLOCK,
            // 移動は出所の削除を伴うので不可。
            menu::IDM_EDIT_MOVE,
        ] {
            assert!(!enabled(id, &ctx), "id={id} should be disabled");
        }
        // 読み取り専用の場所から**取り出す**操作と、書き込みを伴わない操作は塞がない。
        for id in [
            menu::IDM_EDIT_COPY,
            menu::IDM_CLIPBOARD_COPY,
            menu::IDM_FILE_PROPERTIES,
            menu::IDM_FILE_EXTRACT,
        ] {
            assert!(enabled(id, &ctx), "id={id} should stay enabled");
        }
    }

    /// 対象の FS が確定しないフォーカス（ツリー）では、読み取り専用のペインを開いていても
    /// 対象を書き換えるコマンドを塞がない（#1328）。
    ///
    /// `command_context` はこのとき `target_writable` を真のまま通す。ツリーの対象は
    /// アクティブペインとは別の場所を指しうるため——ここを `writable` で絞ると、アーカイブを
    /// 開いたままツリーのローカルフォルダーを消す、という正当な操作まで潰れる。実際に書く FS
    /// での判定は実行側（`writable_or_warn`）が受け持つ。
    #[test]
    fn read_only_pane_keeps_write_commands_when_target_is_elsewhere() {
        let ctx = CommandContext {
            writable: false,
            target_writable: true,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_RENAME,
            menu::IDM_BATCH_RENAME,
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_EDIT_MOVE,
        ] {
            assert!(enabled(id, &ctx), "id={id} should stay enabled");
        }
        // カレントへ書くものは `writable` を見るので、こちらは塞がったまま。
        assert!(!enabled(menu::IDM_DIR_NEW, &ctx));
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &ctx));
    }

    /// 横断集約一覧（`pinned://` / `tag://{id}`）では、カレントの FS が読み取り専用でも
    /// **移動と削除**が有効になる（#1644 / #1757）。
    ///
    /// 横断集約一覧の項目は別の場所の実体を指すので、対象の FS はカレント（読み取り専用の
    /// セクション疑似 FS）ではない——ツリーにフォーカスがあるときと同じ食い違いで、同じ扱いに
    /// する。ここが閉じていると FS 横断の移動が**メニューからは永久に押せない**（D&D では
    /// 効く、という食い違いになる）。削除は #1757 で per-item FS の器が入ったので同じ扱い。
    ///
    /// **緩めた範囲がそこに留まること**も併せて固定する。リネーム・一括リネーム・複製・
    /// タイムスタンプは実行側に per-item に解く経路が無いので、開けると「押せるのに警告で
    /// 返る」だけになる。
    #[test]
    fn move_and_delete_open_up_inside_a_cross_fs_listing() {
        let pinned = CommandContext {
            writable: false,
            target_writable: false,
            rows_resolve_own_fs: true,
            in_recycle_bin: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
        ] {
            assert!(enabled(id, &pinned), "横断集約一覧で id={id} が淡色のまま");
        }
        for id in [
            menu::IDM_EDIT_RENAME,
            menu::IDM_BATCH_RENAME,
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_FILE_TIMESTAMP,
            menu::IDM_FILE_UNBLOCK,
        ] {
            assert!(
                !enabled(id, &pinned),
                "横断集約一覧で id={id} まで開いている"
            );
        }
        // 対象が無ければどれも無効（横断集約一覧を開いているだけでは押せない）。
        for id in [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
        ] {
            assert!(
                !enabled(
                    id,
                    &CommandContext {
                        has_target: false,
                        ..pinned
                    }
                ),
                "対象が無いのに id={id} が押せる"
            );
        }
        // カレントへ書くもの（新規フォルダー・貼り付け）は横断集約一覧では依然できない。
        assert!(!enabled(menu::IDM_DIR_NEW, &pinned));
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &pinned));
    }

    /// 同期フォルダー一覧（`sync://`, #2440）は行ごとに FS を引く（コピーは通る）が、移動・削除は
    /// 同期ルートそのものを動かす・消すので門番が断る。メニューでは**開かない**——
    /// `rows_resolve_own_fs` が偽のまま、読み取り専用のカレントでは移動・削除が淡色になる
    /// （押せるのに断られる、を作らない）。コピーは対象があれば押せる。
    ///
    /// このテストが縛るのは**述語の性質**（`rows_resolve_own_fs` 偽・カレント書き込み不可なら移動・
    /// 削除が淡色、コピーは押せる）だけで、`sync://` からの材料の導出は通らない。導出は
    /// `status_ui_controller` 側の同名テストが実カレントで縛る。
    ///
    /// **落ちる条件**: `needs_movable_target` / `needs_deletable_target` が `rows_resolve_own_fs`
    /// 以外の材料（例: `has_target` だけ）で開くように変わる。
    #[test]
    fn move_and_delete_stay_closed_inside_the_synced_listing() {
        let synced = CommandContext {
            writable: false,
            target_writable: false,
            rows_resolve_own_fs: false,
            in_recycle_bin: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
        ] {
            assert!(
                !enabled(id, &synced),
                "同期フォルダー一覧で id={id} が開いている"
            );
        }
        assert!(enabled(menu::IDM_EDIT_COPY, &synced), "コピーは押せる");
    }

    /// 同期フォルダーのルート（#2449）が選択なら、書き込み可でも移動・削除・切り取りは淡色。
    /// コピーは押せる。偽に戻せば全部開く。
    ///
    /// **落ちる条件**: 12 個の述語のどれかが `synced_root_target` を無視する／コピー系まで巻き込む。
    #[test]
    fn synced_root_target_grays_out_move_delete_and_cut_even_when_target_writable() {
        let ids = [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_MOVE_KEEP_FOLDERS,
            menu::IDM_EDIT_MOVE_FLATTEN,
            menu::IDM_EDIT_MOVE_AS,
            menu::IDM_EDIT_MOVE_FILTERED,
            menu::IDM_EDIT_MOVE_EXCLUDING,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
            menu::IDM_EDIT_DELETE_FILTERED,
            menu::IDM_CLIPBOARD_CUT,
            menu::IDM_TRANSFER_REGISTERED_MOVE,
            menu::IDM_TRANSFER_CASCADE_MOVE,
        ];
        let ctx = |synced_root_target| CommandContext {
            has_target: true,
            target_writable: true,
            rows_resolve_own_fs: true,
            synced_root_target,
            ..Default::default()
        };
        let synced = ctx(true);
        for id in ids {
            assert!(!enabled(id, &synced), "同期ルートで id={id} が開いている");
        }
        for id in [
            menu::IDM_EDIT_COPY,
            menu::IDM_CLIPBOARD_COPY,
            menu::IDM_TRANSFER_REGISTERED_COPY,
        ] {
            assert!(enabled(id, &synced), "コピー id={id} は押せる");
        }
        let normal = ctx(false);
        for id in ids {
            assert!(enabled(id, &normal), "通常の対象で id={id} が閉じている");
        }
    }

    /// ツリーの改名できない疑似ノード（#2461）では、`target_writable` が真でも名前の変更と一括
    /// リネームが淡色。同じ対象のコピー・削除は巻き込まない。偽に戻せば開く。
    ///
    /// **落ちる条件**: `needs_renamable_target` が `unrenamable_tree_target` を無視する／改名以外の
    /// コマンドまで巻き込む。
    #[test]
    fn unrenamable_tree_target_grays_out_rename_and_batch_rename() {
        let ids = [menu::IDM_EDIT_RENAME, menu::IDM_BATCH_RENAME];
        let ctx = |unrenamable_tree_target| CommandContext {
            has_target: true,
            target_writable: true,
            unrenamable_tree_target,
            ..Default::default()
        };
        let pseudo = ctx(true);
        for id in ids {
            assert!(!enabled(id, &pseudo), "疑似ノードで id={id} が開いている");
        }
        for id in [menu::IDM_EDIT_COPY, menu::IDM_EDIT_DELETE] {
            assert!(enabled(id, &pseudo), "改名以外の id={id} は巻き込まない");
        }
        let normal = ctx(false);
        for id in ids {
            assert!(enabled(id, &normal), "通常の対象で id={id} が閉じている");
        }
    }

    /// Shell 一覧（#2414）では、カレントの FS（`ShellFileSystem`）が書き込めなくても改名・一括
    /// リネーム・引き上げが押せる。実行側が行の実パスをローカル FS へ解くため。開くのはそこまでで、
    /// 複製・タイムスタンプ等（Shell 一覧の per-item 経路が無い）と、カレントへ書くもの（新規
    /// フォルダー・貼り付け）は淡色のまま。横断集約一覧（`shell_listing` が偽）では改名は開かない
    /// ——`move_and_delete_open_up_inside_a_cross_fs_listing` が縛る。
    #[test]
    fn rename_and_lift_open_up_inside_a_shell_listing() {
        let shell = CommandContext {
            writable: false,
            target_writable: false,
            has_real_dest: true,
            rows_resolve_own_fs: true,
            shell_listing: true,
            in_recycle_bin: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_RENAME,
            menu::IDM_BATCH_RENAME,
            menu::IDM_EDIT_LIFT_CONTENTS,
        ] {
            assert!(enabled(id, &shell), "Shell 一覧で id={id} が淡色のまま");
            assert!(
                !enabled(
                    id,
                    &CommandContext {
                        has_target: false,
                        ..shell
                    }
                ),
                "対象が無いのに id={id} が押せる"
            );
        }
        // 引き上げは一覧の選択だけが対象（ツリーのノードは対象にしない, #1439）。
        assert!(!enabled(
            menu::IDM_EDIT_LIFT_CONTENTS,
            &CommandContext {
                list_focused: false,
                ..shell
            }
        ));
        for id in [
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_FILE_TIMESTAMP,
            menu::IDM_DIR_NEW,
            menu::IDM_CLIPBOARD_PASTE,
        ] {
            assert!(!enabled(id, &shell), "Shell 一覧で id={id} まで開いている");
        }
    }

    /// 対象が無ければ、書き込み可能な場所でも対象を書き換えるコマンドは無効（#1328）。
    /// `target_writable` を足したことで `has_target` の判定が抜けていないことを固定する。
    #[test]
    fn write_commands_still_need_a_target() {
        let ctx = CommandContext {
            has_target: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_RENAME,
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_EDIT_MOVE,
        ] {
            assert!(!enabled(id, &ctx), "id={id} should be disabled");
        }
    }

    #[test]
    fn new_folder_ignores_selection() {
        let ctx = CommandContext {
            has_target: false,
            has_items: false,
            ..full()
        };
        assert!(enabled(menu::IDM_DIR_NEW, &ctx));
    }

    /// 「選択項目を新しいフォルダーへ移動」（#1412）は、**一覧に選択があり書き込み可能な
    /// 場所**でだけ有効。素の新規フォルダー作成（選択を見ない）と条件が分かれる。
    ///
    /// ツリーにフォーカスがあるときを外すのは、そのときダイアログにチェックボックスが出ない
    /// ため——ここを開けると「押せるのに素の作成と同じ結末」になる。実行側の
    /// `can_offer_move_into_new_dir` と同じ規則。
    #[test]
    fn moving_the_selection_into_a_new_folder_needs_a_list_selection() {
        assert!(enabled(menu::IDM_DIR_NEW_WITH_SELECTION, &full()));

        for (why, ctx) in [
            (
                "選択が無い",
                CommandContext {
                    has_target: false,
                    ..full()
                },
            ),
            (
                "ツリーにフォーカスがある",
                CommandContext {
                    list_focused: false,
                    ..full()
                },
            ),
            (
                "作成先が読み取り専用",
                CommandContext {
                    writable: false,
                    ..full()
                },
            ),
        ] {
            assert!(
                !enabled(menu::IDM_DIR_NEW_WITH_SELECTION, &ctx),
                "{why} のとき無効であるべき"
            );
            // 素の新規フォルダー作成は選択とフォーカスに左右されない（読み取り専用だけが効く）。
            assert_eq!(
                enabled(menu::IDM_DIR_NEW, &ctx),
                ctx.writable,
                "{why}: 素の新規フォルダー作成の条件が巻き添えになっている"
            );
        }
    }

    #[test]
    fn paste_history_needs_history_and_writable_real_dest() {
        let ok = CommandContext {
            clipboard_history_nonempty: true,
            writable: true,
            has_real_dest: true,
            ..full()
        };
        assert!(enabled(menu::IDM_CLIPBOARD_PASTE_HISTORY, &ok));
        let empty = CommandContext {
            clipboard_history_nonempty: false,
            ..ok
        };
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE_HISTORY, &empty));
        let read_only = CommandContext {
            writable: false,
            ..ok
        };
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE_HISTORY, &read_only));
        let search = CommandContext {
            has_real_dest: false,
            ..ok
        };
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE_HISTORY, &search));
    }

    #[test]
    fn paste_needs_files_on_the_clipboard() {
        // クリップボードにファイルもテキスト/画像も無ければ貼り付けは無効（#873 / #1367）。
        // 他のコマンドは影響を受けない。
        let ctx = CommandContext {
            clipboard_has_files: false,
            clipboard_has_content: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &ctx));
        assert!(enabled(menu::IDM_CLIPBOARD_COPY, &ctx));
        assert!(enabled(menu::IDM_DIR_NEW, &ctx));
        // 揃っていれば有効。
        assert!(enabled(menu::IDM_CLIPBOARD_PASTE, &full()));
    }

    /// テキスト/画像だけのクリップボード（スマートペースト, #1367）は、カレントがローカルの
    /// 物理フォルダーのときだけ貼り付けを有効にする。ファイルがあればローカルでなくても従来どおり。
    #[test]
    fn paste_enabled_for_clipboard_content_only_on_local_dest() {
        let content_only = CommandContext {
            clipboard_has_files: false,
            clipboard_has_content: true,
            ..full()
        };
        assert!(enabled(menu::IDM_CLIPBOARD_PASTE, &content_only));
        assert!(
            !enabled(
                menu::IDM_CLIPBOARD_PASTE,
                &CommandContext {
                    local_dest: false,
                    ..content_only
                }
            ),
            "クラウド／アーカイブではテキスト/画像からファイルを作れない"
        );
        assert!(
            !enabled(
                menu::IDM_CLIPBOARD_PASTE,
                &CommandContext {
                    has_real_dest: false,
                    ..content_only
                }
            ),
            "検索結果などの合成ビューは宛先にならない"
        );
        // ファイルがあれば、ローカルでなくても従来どおり貼り付けられる（#873）。
        assert!(enabled(
            menu::IDM_CLIPBOARD_PASTE,
            &CommandContext {
                clipboard_has_content: false,
                local_dest: false,
                ..full()
            }
        ));
    }

    /// 選択フォルダーへの貼り付け（#1501）も、テキスト/画像だけで有効になる（#1367）。ただし
    /// カレントがローカルの物理フォルダーのときだけ——クラウド／書庫では押すと必ず断られる。
    #[test]
    fn paste_into_folder_enabled_for_clipboard_content() {
        let ctx = CommandContext {
            clipboard_has_files: false,
            clipboard_has_content: true,
            ..full()
        };
        assert!(enabled(menu::IDM_PASTE_INTO_FOLDER, &ctx));
        assert!(
            !enabled(
                menu::IDM_PASTE_INTO_FOLDER,
                &CommandContext {
                    local_dest: false,
                    ..ctx
                }
            ),
            "ローカルでないカレントのフォルダーへはテキスト/画像から作れない"
        );
        // ファイルなら従来どおり、ローカルでなくても有効（#1501）。
        assert!(enabled(
            menu::IDM_PASTE_INTO_FOLDER,
            &CommandContext {
                clipboard_has_content: false,
                local_dest: false,
                ..full()
            }
        ));
    }

    /// 選択フォルダーへの貼り付け（#1501）は、**一覧でちょうど 1 件のフォルダー**を選んでいる
    /// ときだけ有効。
    ///
    /// ツリーにフォーカスがあるときを外すのは、そのときの利用者の対象がツリーのノードで、
    /// 一覧の選択で実行すると別の場所へ貼るため（#1412 と同じ理由）。
    #[test]
    fn pasting_into_the_selected_folder_needs_exactly_one_folder_in_the_list() {
        assert!(enabled(menu::IDM_PASTE_INTO_FOLDER, &full()));

        for (why, ctx) in [
            (
                "クリップボードにファイルもテキスト/画像も無い",
                CommandContext {
                    clipboard_has_files: false,
                    clipboard_has_content: false,
                    ..full()
                },
            ),
            (
                "ツリーにフォーカスがある",
                CommandContext {
                    list_focused: false,
                    ..full()
                },
            ),
            (
                "対象が 1 件のフォルダーではない（複数選択・ファイル・`..`）",
                CommandContext {
                    single_folder_target: false,
                    ..full()
                },
            ),
        ] {
            assert!(
                !enabled(menu::IDM_PASTE_INTO_FOLDER, &ctx),
                "{why} のとき無効であるべき"
            );
        }
    }

    /// カレントの材料（`writable` / `has_real_dest`）は選択フォルダーへの貼り付けを縛らない
    /// （#1501）。
    ///
    /// 宛先は選択フォルダーであってカレントではない。実際にずれるのは検索結果で、カレントは
    /// 実体を持たない（`has_real_dest == false`）のに、行が指すフォルダーは基底 FS の実体
    /// なので**貼り付けられる**。ここが素の貼り付けと同じ条件に戻ると、検索結果から
    /// フォルダーへ貼る経路が押せなくなる。
    #[test]
    fn pasting_into_the_selected_folder_does_not_look_at_the_current_location() {
        for (why, ctx) in [
            (
                "カレントが実体を持たない（検索結果）",
                CommandContext {
                    has_real_dest: false,
                    ..full()
                },
            ),
            (
                "カレントが読み取り専用（アーカイブ・疑似 FS）",
                CommandContext {
                    writable: false,
                    ..full()
                },
            ),
        ] {
            assert!(
                enabled(menu::IDM_PASTE_INTO_FOLDER, &ctx),
                "{why}: 宛先は選択フォルダーなので、カレントの材料で外してはいけない"
            );
            // 対照: カレントへ貼る素の貼り付けは、どちらの条件でも無効のまま。
            assert!(
                !enabled(menu::IDM_CLIPBOARD_PASTE, &ctx),
                "{why}: 素の貼り付けの条件が巻き添えになっている"
            );
        }
    }

    /// ショートカット作成（#882）はローカルの物理フォルダーを開いているときだけ有効。
    ///
    /// `.lnk` はローカルパスを指すシェルの仕組みで、クラウド／アーカイブ／疑似 FS では
    /// 原理的に作れない。`writable` では弾けない（クラウドは書き込み可）ため、専用の
    /// `local_dest` を見る。
    #[test]
    fn create_shortcut_needs_a_local_destination() {
        assert!(enabled(menu::IDM_FILE_CREATE_SHORTCUT, &full()));

        let cloud = CommandContext {
            local_dest: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_FILE_CREATE_SHORTCUT, &cloud));
        // ローカル限定を要求するのはショートカット作成だけ。他は影響を受けない。
        assert!(enabled(menu::IDM_DIR_NEW, &cloud));
        assert!(enabled(menu::IDM_CLIPBOARD_COPY, &cloud));

        // 対象が無ければローカルでも無効（コピー / 削除と同じ）。
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_FILE_CREATE_SHORTCUT, &no_target));
    }

    /// ディスク使用量の計算（#1481）は、対象があり、かつカレントがローカルのときだけ有効。
    /// 占有サイズはローカルのファイルをハンドルで開かないと取れない。通常のフォルダーサイズ計算
    /// （`needs_target` のみ）は FS の別で絞らないので、対照として並べて確かめる。
    #[test]
    fn folder_size_on_disk_needs_a_target_and_a_local_destination() {
        assert!(enabled(menu::IDM_TOOLS_FOLDER_SIZE_ON_DISK, &full()));

        let cloud = CommandContext {
            local_dest: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_TOOLS_FOLDER_SIZE_ON_DISK, &cloud));
        assert!(enabled(menu::IDM_TOOLS_FOLDER_SIZE, &cloud));

        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_TOOLS_FOLDER_SIZE_ON_DISK, &no_target));
    }

    /// リンク作成（#1342）は**対象があれば有効**で、カレントがローカルかは見ない。
    ///
    /// 宛先は反対ペインを初期値に入力で訊くので、`local_dest`（アクティブペインのカレント）は
    /// 宛先でも出所でもない。ショートカット作成と同じ `needs_local_dest` にすると、クラウドを
    /// 開いた側のペインからローカルへリンクを作る正当な操作がグレーになる。出所・宛先の
    /// ローカル判定は実行側の門番が持つ。
    #[test]
    fn create_link_needs_a_target_only() {
        assert!(enabled(menu::IDM_FILE_CREATE_LINK, &full()));
        let cloud_current = CommandContext {
            local_dest: false,
            ..full()
        };
        assert!(enabled(menu::IDM_FILE_CREATE_LINK, &cloud_current));
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_FILE_CREATE_LINK, &no_target));
    }

    /// ターミナルをここで開く（#877）はローカルの物理フォルダーを開いているときだけ有効。
    ///
    /// ショートカット作成と違い**選択の有無は問わない**（対象はカレントフォルダー）。
    /// ここが `needs_local_dest` と共通化されていると、何も選択していない状態や `..` に
    /// カーソルがあるだけの状態でグレーアウトしてしまう。
    #[test]
    fn open_terminal_needs_a_local_folder_but_no_selection() {
        assert!(enabled(menu::IDM_TOOLS_OPEN_TERMINAL, &full()));

        // 選択が無くても開ける（カレントフォルダーが対象のため）。
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(enabled(menu::IDM_TOOLS_OPEN_TERMINAL, &no_target));

        // クラウド／アーカイブ／疑似 FS では無効。
        let cloud = CommandContext {
            local_dest: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_TOOLS_OPEN_TERMINAL, &cloud));
    }

    /// ドライブの安全な取り外し（#1495）は、カレントが取り外し可能なドライブ上でないと無効。
    #[test]
    fn eject_drive_requires_an_ejectable_drive() {
        let cmd = COMMANDS
            .iter()
            .find(|c| c.id == menu::IDM_EJECT_DRIVE)
            .expect("eject-drive is registered");
        assert!((cmd.enabled)(&full()));
        assert!(!(cmd.enabled)(&CommandContext {
            drive_ejectable: false,
            ..full()
        }));
    }

    /// マウント解除（#1414）は、カレントが subst ドライブ上でないと無効。
    #[test]
    fn unmount_drive_requires_a_subst_drive() {
        assert!(enabled(menu::IDM_UNMOUNT_DRIVE, &full()));
        assert!(!enabled(
            menu::IDM_UNMOUNT_DRIVE,
            &CommandContext {
                drive_is_subst: false,
                ..full()
            }
        ));
    }

    /// ネットワークドライブの切断（#1378）は、カレントがネットワークドライブ上でないと無効。
    /// 割り当ては場所を選ばず常に有効（OS のダイアログが文字と共有を選ぶ）。
    #[test]
    fn disconnect_network_drive_requires_a_network_drive() {
        assert!(enabled(menu::IDM_DISCONNECT_NETWORK_DRIVE, &full()));
        assert!(!enabled(
            menu::IDM_DISCONNECT_NETWORK_DRIVE,
            &CommandContext {
                drive_is_network: false,
                ..full()
            }
        ));
        assert!(enabled(
            menu::IDM_MAP_NETWORK_DRIVE,
            &CommandContext {
                drive_is_network: false,
                ..full()
            }
        ));
    }

    /// マウント（#1414）は、カレントがローカルの実体フォルダーのときだけ有効で、選択は問わない。
    #[test]
    fn mount_as_drive_requires_a_local_folder() {
        assert!(enabled(menu::IDM_MOUNT_AS_DRIVE, &full()));
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(enabled(menu::IDM_MOUNT_AS_DRIVE, &no_target));
        let cloud = CommandContext {
            local_dest: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_MOUNT_AS_DRIVE, &cloud));
    }

    /// 「カレントフォルダーを外部で開く」3 コマンド（#877 / #1360）は**同じ**有効条件で動く。
    ///
    /// コントローラー側は 3 つとも同じ `open_current_folder_with` を通り、押したときの
    /// ローカル判定を 1 か所で共有している。ここが割れると「メニューには出るのに押すと
    /// 警告トースト」というコマンドが混ざる——しかも割れた側だけが黙って壊れるので、
    /// 個別に条件を書くのではなく**3 つが一致すること**を固定する。
    ///
    /// 管理者版の条件を「昇格できるか」で絞らないのも意図的。UAC の可否はポリシーでも
    /// 変わり、押してみるまで分からないので、先読みしてグレーアウトすると外れる。
    #[test]
    fn every_open_current_folder_command_shares_the_same_condition() {
        const OPEN_CURRENT_FOLDER: &[usize] = &[
            menu::IDM_TOOLS_OPEN_TERMINAL,
            menu::IDM_TOOLS_OPEN_TERMINAL_ADMIN,
            menu::IDM_TOOLS_OPEN_IN_EXPLORER,
        ];

        // 選択の有無は問わない（対象はカレントフォルダー）。ローカルでなければ全部無効。
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        let cloud = CommandContext {
            local_dest: false,
            ..full()
        };

        for &id in OPEN_CURRENT_FOLDER {
            assert!(enabled(id, &full()), "{id} がローカルで無効になっている");
            assert!(enabled(id, &no_target), "{id} が選択の有無を見ている");
            assert!(!enabled(id, &cloud), "{id} が非ローカルで有効のまま");
        }
    }

    #[test]
    fn writing_into_the_current_folder_needs_a_real_destination() {
        // 検索結果ロケーション（#482）は base FS 由来で writable == true になるが、書き込み先の
        // 実体を持たない。実行時は必ず拒否されるので、メニュー側でも無効にする
        // （#873 レビュー P2 / #2256）。ここは検索結果ではない（`in_search_view: false`）
        // ——タグの横断集約（`tag://{id}`）のように、実体もこちらも無い場所を表す。
        let ctx = CommandContext {
            has_real_dest: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &ctx));
        // 分割・結合も出力先はアクティブペインのカレントなので同じ条件で無効にする（#868）。
        assert!(!enabled(menu::IDM_FILE_SPLIT, &ctx));
        assert!(!enabled(menu::IDM_FILE_JOIN, &ctx));
        // 新規フォルダー / 新規ファイル / 選択項目をまとめて新規フォルダーへは
        // カレント（またはそれと同じ場所）が宛先なので同じ条件で無効にする（#2256）。
        assert!(!enabled(menu::IDM_DIR_NEW, &ctx));
        assert!(!enabled(menu::IDM_DIR_NEW_WITH_SELECTION, &ctx));
        assert!(!enabled(menu::IDM_FILE_NEW, &ctx));
        // 複製もタグ集約では宛先が組めないので無効（#2261）。
        assert!(!enabled(menu::IDM_FILE_DUPLICATE, &ctx));
        // 実体のある宛先を要求しないコピー・圧縮は影響を受けない。
        assert!(enabled(menu::IDM_CLIPBOARD_COPY, &ctx));
        assert!(enabled(menu::IDM_FILE_COMPRESS, &ctx));

        // **検索結果**（`in_search_view: true`）は複製先が各項目の元の親フォルダーに決まる
        // ため、`has_real_dest` が偽でも複製だけは有効にする（#2261）。作成系は宛先が
        // カレントそのもの（どこも指さない合成ロケーション）なので、検索結果でも無効のまま。
        let search_ctx = CommandContext {
            has_real_dest: false,
            in_search_view: true,
            ..full()
        };
        assert!(enabled(menu::IDM_FILE_DUPLICATE, &search_ctx));
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &search_ctx));
        assert!(!enabled(menu::IDM_DIR_NEW, &search_ctx));
        assert!(!enabled(menu::IDM_DIR_NEW_WITH_SELECTION, &search_ctx));
        assert!(!enabled(menu::IDM_FILE_NEW, &search_ctx));
    }

    /// 分割・結合は対象が無ければ無効（実体のある宛先だけでは足りない）。
    #[test]
    fn split_and_join_need_a_target_as_well_as_a_real_destination() {
        assert!(enabled(menu::IDM_FILE_SPLIT, &full()));
        assert!(enabled(menu::IDM_FILE_JOIN, &full()));
        let ctx = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_FILE_SPLIT, &ctx));
        assert!(!enabled(menu::IDM_FILE_JOIN, &ctx));
    }

    #[test]
    fn up_needs_a_parent() {
        assert!(enabled(menu::IDM_NAV_UP, &full()));
        let ctx = CommandContext {
            has_parent: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_NAV_UP, &ctx));
    }

    /// 履歴の戻る / 進む（#900）は、その方向に履歴があるときだけ有効。片方だけ崩して
    /// 「戻ると進むを取り違えていない」ことも固定する。
    #[test]
    fn history_commands_need_history_in_that_direction() {
        assert!(enabled(menu::IDM_NAV_BACK, &full()));
        assert!(enabled(menu::IDM_NAV_FORWARD, &full()));

        let no_back = CommandContext {
            can_go_back: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_NAV_BACK, &no_back));
        assert!(enabled(menu::IDM_NAV_FORWARD, &no_back));

        let no_forward = CommandContext {
            can_go_forward: false,
            ..full()
        };
        assert!(enabled(menu::IDM_NAV_BACK, &no_forward));
        assert!(!enabled(menu::IDM_NAV_FORWARD, &no_forward));
    }

    /// 履歴の一覧（#1389）は、戻る / 進むのどちらかがあれば有効。両方無いときだけ無効。
    #[test]
    fn history_list_needs_history_in_either_direction() {
        assert!(enabled(menu::IDM_NAV_HISTORY_LIST, &full()));

        let no_back = CommandContext {
            can_go_back: false,
            ..full()
        };
        assert!(enabled(menu::IDM_NAV_HISTORY_LIST, &no_back));

        let no_forward = CommandContext {
            can_go_forward: false,
            ..full()
        };
        assert!(enabled(menu::IDM_NAV_HISTORY_LIST, &no_forward));

        let neither = CommandContext {
            can_go_back: false,
            can_go_forward: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_NAV_HISTORY_LIST, &neither));
    }

    /// 「上へ」（親移動）と履歴の戻るは別コマンドで、有効条件も独立していること（#900）。
    /// 以前は `IDM_NAV_UP` が `back` エイリアスを持っていたため、パレットで `back` を打つと
    /// 親移動が出ていた。
    #[test]
    fn up_and_history_back_are_distinct() {
        let ctx = CommandContext {
            has_parent: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_NAV_UP, &ctx));
        assert!(
            enabled(menu::IDM_NAV_BACK, &ctx),
            "親が無くても履歴は辿れる"
        );

        let up = by_id(menu::IDM_NAV_UP).expect("上へ は登録済み");
        assert!(
            !up.aliases.contains(&"back"),
            "`back` は履歴の戻る専用のエイリアス"
        );
    }

    // ===== トグル項目のチェック反映（#1266）=====

    /// チェック反映の対象と、「その状態だけ」を立てるための `CommandContext` の書き換え。
    ///
    /// 述語（`Command::checked`）とテストが同じ入力から出発するように、状態の持ち込み方を
    /// この 1 表に集約する。項目ごとに別々の ctx を手で組むと、述語を取り違えていても
    /// （例: プレビューの項目にグリッドの述語）両方 true の ctx で緑になってしまう。
    /// 「その状態だけ」を立てる書き換え。
    type ToggleSetter = fn(&mut CommandContext);

    const CHECK_TOGGLES: &[(usize, ToggleSetter)] = &[
        (menu::IDM_VIEW_TREE, |c| c.tree_visible = true),
        (menu::IDM_VIEW_TOOLBAR, |c| c.toolbar_visible = true),
        (menu::IDM_VIEW_FOLDER_BAR, |c| c.folder_bar_visible = true),
        (menu::IDM_VIEW_STATUS_BAR, |c| c.status_bar_visible = true),
        (menu::IDM_VIEW_GRID, |c| c.grid_view = true),
        (menu::IDM_VIEW_SHOW_HIDDEN, |c| c.show_hidden = true),
        (menu::IDM_VIEW_FLATTEN_SUBFOLDERS, |c| c.flattened = true),
        (menu::IDM_VIEW_PREVIEW, |c| c.preview_visible = true),
        (menu::IDM_VIEW_INFO_PANE, |c| c.info_pane_visible = true),
        (menu::IDM_VIEW_PREVIEW_WINDOW, |c| c.preview_floating = true),
        (menu::IDM_VIEW_PREVIEW_WINDOW_TOPMOST, |c| {
            c.preview_window_topmost = true
        }),
        (menu::IDM_VIEW_AUTO_UPDATE, |c| c.auto_update_paused = true),
        (menu::IDM_VIEW_NAV_SYNC, |c| c.nav_sync_on = true),
        (menu::IDM_TREE_LOCK, |c| c.tree_locked = true),
        (menu::IDM_VIEW_SUSPEND_GLOBAL_HIDE, |c| {
            c.global_hide_suspended = true
        }),
        (menu::IDM_FILTER_HOLD, |c| c.filter_held = true),
        (menu::IDM_FILTER_HOLD_SCOPE, |c| c.held_filter_scoped = true),
    ];

    /// 表示メニューの 4 トグルが `checked` 述語を持ち、**自分の状態だけ**を見ていること（#1266）。
    ///
    /// 1 項目だけ ON の ctx を作って全項目の述語を評価し、ON にした項目だけが true になることを
    /// 確かめる。これで述語の取り違え（他項目の状態を見ている）が落ちる。
    #[test]
    fn view_toggles_check_only_their_own_state() {
        for (id, set) in CHECK_TOGGLES {
            let mut ctx = CommandContext::default();
            set(&mut ctx);
            for (other, _) in CHECK_TOGGLES {
                let c = by_id(*other).expect("トグル項目はレジストリに登録済み");
                let checked = c
                    .checked
                    .unwrap_or_else(|| panic!("id {other} は checked 述語を持つこと"));
                assert_eq!(
                    checked(&ctx),
                    other == id,
                    "id {other} の checked は自分の状態だけを見ること（ON にしたのは id {id}）"
                );
            }
        }
    }

    /// 全 OFF の文脈ではどのトグルもチェックされないこと（#1266）。`Default` に引きずられて
    /// 常時 true になる述語（`|_| true` の書き間違い等）を落とす。
    #[test]
    fn view_toggles_are_unchecked_by_default() {
        let ctx = CommandContext::default();
        for (id, _) in CHECK_TOGGLES {
            let c = by_id(*id).expect("トグル項目はレジストリに登録済み");
            let checked = c.checked.expect("checked 述語を持つこと");
            assert!(!checked(&ctx), "既定（全 OFF）で id {id} はチェックしない");
        }
    }

    /// アイコンサイズ段（#883）のチェック対象。トグル（独立した ON/OFF）ではなく**ラジオ**で、
    /// どの文脈でも 3 つのうち必ず 1 つだけがチェックされる。状態の持ち方が
    /// [`CHECK_TOGGLES`] と違う（bool ではなく 1 つの値）ので表を分ける。
    const CHECK_RADIOS: &[(
        usize,
        crate::presentation::itemviews::item_list_view::IconSize,
    )] = &[
        (
            menu::IDM_VIEW_ICON_SIZE_MEDIUM,
            crate::presentation::itemviews::item_list_view::IconSize::Medium,
        ),
        (
            menu::IDM_VIEW_ICON_SIZE_LARGE,
            crate::presentation::itemviews::item_list_view::IconSize::Large,
        ),
        (
            menu::IDM_VIEW_ICON_SIZE_EXTRA_LARGE,
            crate::presentation::itemviews::item_list_view::IconSize::ExtraLarge,
        ),
    ];

    /// アイコンサイズ段（#883）は、どの段でも**ちょうど 1 つだけ**チェックされること。
    ///
    /// 述語を取り違えて 2 つ点いたり（「大」を選んだのに中と大の両方にチェック）、どれも点かない
    /// （現在の段が分からない）状態を落とす。`CHECK_TOGGLES` 側のテストとは別に要る——
    /// あちらは「全 OFF で誰もチェックされない」が前提だが、ラジオは常に 1 つ点いているのが正しい。
    #[test]
    fn icon_size_radios_check_exactly_the_current_step() {
        for (_, size) in CHECK_RADIOS {
            let ctx = CommandContext {
                icon_size: *size,
                ..CommandContext::default()
            };
            let checked_ids: Vec<usize> = CHECK_RADIOS
                .iter()
                .filter(|(id, _)| {
                    let c = by_id(*id).expect("アイコンサイズ項目はレジストリに登録済み");
                    let checked = c
                        .checked
                        .unwrap_or_else(|| panic!("id {id} は checked 述語を持つこと"));
                    checked(&ctx)
                })
                .map(|(id, _)| *id)
                .collect();
            let expected: Vec<usize> = CHECK_RADIOS
                .iter()
                .filter(|(_, s)| s == size)
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(checked_ids, expected, "{size:?} のときのチェック対象");
        }
    }

    /// ペイン分割（#1496）のチェック対象。アイコンサイズ段と同じくラジオで、どの文脈でも
    /// 2 つのうち必ず 1 つだけがチェックされる。
    ///
    /// **[`CHECK_TOGGLES`] には置けない。** あちらは「全 OFF の既定ではどれもチェックしない」
    /// を前提に組んであるが、単一ペイン側は `dual_pane == false`——つまり既定でチェックが
    /// 付くのが正しい。1 つの bool から排他の 2 項目を導くので表を分ける。
    const CHECK_PANE_RADIOS: &[(usize, bool)] = &[
        (menu::IDM_VIEW_SINGLE_PANE, false),
        (menu::IDM_VIEW_DUAL_PANE, true),
    ];

    /// ペイン分割（#1496）は、どちらの状態でも**ちょうど 1 つだけ**チェックされること。
    ///
    /// 2 つ点けば今どちらなのか読めず、どれも点かなければメニューが現在の分割状態を語らない。
    /// 単一ペイン側の述語を `dual_pane` の否定で書き忘れる（両方 `ctx.dual_pane` を見る）と、
    /// 単一ペインのときに**どちらにもチェックが付かない**——ここで落ちる。
    #[test]
    fn pane_radios_check_exactly_the_current_mode() {
        for (_, dual) in CHECK_PANE_RADIOS {
            let ctx = CommandContext {
                dual_pane: *dual,
                ..CommandContext::default()
            };
            let checked_ids: Vec<usize> = CHECK_PANE_RADIOS
                .iter()
                .filter(|(id, _)| {
                    let c = by_id(*id).expect("ペイン分割項目はレジストリに登録済み");
                    let checked = c
                        .checked
                        .unwrap_or_else(|| panic!("id {id} は checked 述語を持つこと"));
                    checked(&ctx)
                })
                .map(|(id, _)| *id)
                .collect();
            let expected: Vec<usize> = CHECK_PANE_RADIOS
                .iter()
                .filter(|(_, d)| d == dual)
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(
                checked_ids, expected,
                "dual_pane={dual} のときのチェック対象"
            );
        }
    }

    /// グループ表示の基準（#880 / #1500）のチェック対象。アイコンサイズ段と同じくラジオで、
    /// どの文脈でも 12 個のうち必ず 1 つだけがチェックされる（「グループ化しない」も 1 つの状態）。
    const CHECK_GROUP_RADIOS: &[(usize, Option<crate::application::item_model::SortRole>)] = &[
        (menu::IDM_VIEW_GROUP_NONE, None),
        (
            menu::IDM_VIEW_GROUP_NAME,
            Some(crate::application::item_model::SortRole::Name),
        ),
        (
            menu::IDM_VIEW_GROUP_TYPE,
            Some(crate::application::item_model::SortRole::Type),
        ),
        (
            menu::IDM_VIEW_GROUP_MODIFIED,
            Some(crate::application::item_model::SortRole::ModifiedTime),
        ),
        (
            menu::IDM_VIEW_GROUP_CREATED,
            Some(crate::application::item_model::SortRole::CreatedTime),
        ),
        (
            menu::IDM_VIEW_GROUP_SIZE,
            Some(crate::application::item_model::SortRole::Size),
        ),
        (
            menu::IDM_VIEW_GROUP_DATE_TAKEN,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::DateTaken,
            )),
        ),
        (
            menu::IDM_VIEW_GROUP_DIMENSIONS,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Dimensions,
            )),
        ),
        (
            menu::IDM_VIEW_GROUP_TITLE,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Title,
            )),
        ),
        (
            menu::IDM_VIEW_GROUP_ARTIST,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Artist,
            )),
        ),
        (
            menu::IDM_VIEW_GROUP_ALBUM,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Album,
            )),
        ),
        (
            menu::IDM_VIEW_GROUP_PAGES,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::PageCount,
            )),
        ),
    ];

    /// 全 [`SortRole`](crate::application::item_model::SortRole)（メタデータ 6 件を含む）が、
    /// ラジオ表 [`CHECK_GROUP_RADIOS`] にあり、そのコマンドがレジストリに登録されていること
    /// （#1500 / #2570）。ポップアップ（`group_menu`）への掲載は、網羅 `match` を持つ
    /// `group_menu::tests::every_sort_role_has_an_entry_in_the_group_popup` が見張る。
    #[test]
    fn every_sort_role_has_a_group_menu_command() {
        use crate::application::item_model::SortRole;
        for role in [
            SortRole::Name,
            SortRole::Type,
            SortRole::ModifiedTime,
            SortRole::CreatedTime,
            SortRole::Size,
        ]
        .into_iter()
        .chain(
            crate::domain::item_metadata::MetadataField::ALL
                .into_iter()
                .map(SortRole::Metadata),
        ) {
            let listed = CHECK_GROUP_RADIOS
                .iter()
                .find(|(_, r)| *r == Some(role))
                .unwrap_or_else(|| panic!("{role:?} がグループ化のラジオ表に無い"))
                .0;
            let command = by_id(listed)
                .unwrap_or_else(|| panic!("{role:?} のグループ化コマンドがレジストリに無い"));
            assert!(
                command.menu_key.is_none(),
                "{role:?}: 基準はメニューバーでなくポップアップに載せる"
            );
        }
    }

    /// 副キーのコマンド（#1462）の対応表。網羅 `match` なので、新しいロールを足すとここが
    /// コンパイルエラーになる（then-by コマンドの掲載漏れを防ぐ）。
    fn then_command_for(role: crate::application::item_model::SortRole) -> usize {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        match role {
            SortRole::Name => menu::IDM_VIEW_SORT_THEN_NAME,
            SortRole::Size => menu::IDM_VIEW_SORT_THEN_SIZE,
            SortRole::ModifiedTime => menu::IDM_VIEW_SORT_THEN_MODIFIED,
            SortRole::CreatedTime => menu::IDM_VIEW_SORT_THEN_CREATED,
            SortRole::Type => menu::IDM_VIEW_SORT_THEN_TYPE,
            SortRole::Metadata(MetadataField::DateTaken) => menu::IDM_VIEW_SORT_THEN_DATE_TAKEN,
            SortRole::Metadata(MetadataField::Dimensions) => menu::IDM_VIEW_SORT_THEN_DIMENSIONS,
            SortRole::Metadata(MetadataField::Title) => menu::IDM_VIEW_SORT_THEN_TITLE,
            SortRole::Metadata(MetadataField::Artist) => menu::IDM_VIEW_SORT_THEN_ARTIST,
            SortRole::Metadata(MetadataField::Album) => menu::IDM_VIEW_SORT_THEN_ALBUM,
            SortRole::Metadata(MetadataField::PageCount) => menu::IDM_VIEW_SORT_THEN_PAGES,
        }
    }

    /// 主キーのコマンド（#1480 / #2571）の対応表。網羅 `match` なので、新しいロールを足すと
    /// ここがコンパイルエラーになる。
    fn sort_command_for(role: crate::application::item_model::SortRole) -> usize {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        match role {
            SortRole::Name => menu::IDM_VIEW_SORT_NAME,
            SortRole::Size => menu::IDM_VIEW_SORT_SIZE,
            SortRole::ModifiedTime => menu::IDM_VIEW_SORT_MODIFIED,
            SortRole::CreatedTime => menu::IDM_VIEW_SORT_CREATED,
            SortRole::Type => menu::IDM_VIEW_SORT_TYPE,
            SortRole::Metadata(MetadataField::DateTaken) => menu::IDM_VIEW_SORT_DATE_TAKEN,
            SortRole::Metadata(MetadataField::Dimensions) => menu::IDM_VIEW_SORT_DIMENSIONS,
            SortRole::Metadata(MetadataField::Title) => menu::IDM_VIEW_SORT_TITLE,
            SortRole::Metadata(MetadataField::Artist) => menu::IDM_VIEW_SORT_ARTIST,
            SortRole::Metadata(MetadataField::Album) => menu::IDM_VIEW_SORT_ALBUM,
            SortRole::Metadata(MetadataField::PageCount) => menu::IDM_VIEW_SORT_PAGES,
        }
    }

    /// 全 `SortRole` に「次に◯◯で並べ替え」コマンドがあり、副キーにその基準を含むときだけ
    /// チェックされる（主キーと同じ基準では偽）。
    #[test]
    fn every_sort_role_has_a_then_by_command() {
        use crate::application::item_model::{SortRole, SortSpec};
        use crate::domain::item_metadata::MetadataField;
        let all: Vec<SortRole> = [
            SortRole::Name,
            SortRole::Size,
            SortRole::ModifiedTime,
            SortRole::CreatedTime,
            SortRole::Type,
        ]
        .into_iter()
        .chain(MetadataField::ALL.map(SortRole::Metadata))
        .collect();
        for &role in &all {
            let id = then_command_for(role);
            let command = by_id(id).unwrap_or_else(|| panic!("{role:?} の then-by が無い"));
            let checked = command.checked.expect("then-by は checked を持つ");
            let ctx = |sort| CommandContext {
                sort: Some(sort),
                ..Default::default()
            };
            assert!(
                !checked(&ctx(SortSpec::single(role, false))),
                "主キーだけでは偽"
            );
            assert!(!checked(&CommandContext::default()), "ビュー未初期化では偽");
            let other = all.iter().copied().find(|r| *r != role).unwrap();
            let with_secondary = SortSpec::single(other, true).toggled_secondary(role);
            assert!(checked(&ctx(with_secondary)), "副キーに含まれれば真");
            // 同じ基準が主キーのとき（副キーに無い）は偽。
            let primary_is_role = SortSpec::single(role, false).toggled_secondary(other);
            assert!(!checked(&ctx(primary_is_role)), "{role:?} が主キーなら偽");
        }
        assert!(
            by_id(menu::IDM_VIEW_SORT_CLEAR_SECONDARY).is_some_and(|c| c.checked.is_none()),
            "解除コマンドは checked を持たない"
        );
    }

    /// グループ表示の基準（#880）は、どの基準でも**ちょうど 1 つだけ**チェックされること。
    ///
    /// 「グループ化しない」を含めて 12 項目が排他。ここが 2 つ点くと現在の基準が読めなくなり、
    /// どれも点かないと「今グループ化されているのか」がメニューから判らない。
    #[test]
    fn group_role_radios_check_exactly_the_current_role() {
        for (_, role) in CHECK_GROUP_RADIOS {
            let ctx = CommandContext {
                group_role: *role,
                ..CommandContext::default()
            };
            let checked_ids: Vec<usize> = CHECK_GROUP_RADIOS
                .iter()
                .filter(|(id, _)| {
                    let c = by_id(*id).expect("グループ項目はレジストリに登録済み");
                    let checked = c
                        .checked
                        .unwrap_or_else(|| panic!("id {id} は checked 述語を持つこと"));
                    checked(&ctx)
                })
                .map(|(id, _)| *id)
                .collect();
            let expected: Vec<usize> = CHECK_GROUP_RADIOS
                .iter()
                .filter(|(_, r)| r == role)
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(checked_ids, expected, "{role:?} のときのチェック対象");
        }
    }

    const SORT_ROLE_RADIOS: &[(usize, crate::application::item_model::SortRole)] = &[
        (
            menu::IDM_VIEW_SORT_NAME,
            crate::application::item_model::SortRole::Name,
        ),
        (
            menu::IDM_VIEW_SORT_SIZE,
            crate::application::item_model::SortRole::Size,
        ),
        (
            menu::IDM_VIEW_SORT_MODIFIED,
            crate::application::item_model::SortRole::ModifiedTime,
        ),
        (
            menu::IDM_VIEW_SORT_CREATED,
            crate::application::item_model::SortRole::CreatedTime,
        ),
        (
            menu::IDM_VIEW_SORT_TYPE,
            crate::application::item_model::SortRole::Type,
        ),
        (
            menu::IDM_VIEW_SORT_DATE_TAKEN,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::DateTaken,
            ),
        ),
        (
            menu::IDM_VIEW_SORT_DIMENSIONS,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Dimensions,
            ),
        ),
        (
            menu::IDM_VIEW_SORT_TITLE,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Title,
            ),
        ),
        (
            menu::IDM_VIEW_SORT_ARTIST,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Artist,
            ),
        ),
        (
            menu::IDM_VIEW_SORT_ALBUM,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Album,
            ),
        ),
        (
            menu::IDM_VIEW_SORT_PAGES,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::PageCount,
            ),
        ),
    ];

    /// 表の各行の id が、網羅 `match` の `sort_command_for` と一致し、11 基準が重複なく載ること。
    #[test]
    fn sort_role_radios_match_the_exhaustive_mapping() {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        for (id, role) in SORT_ROLE_RADIOS {
            assert_eq!(*id, sort_command_for(*role), "{role:?}");
        }
        assert_eq!(SORT_ROLE_RADIOS.len(), 5 + MetadataField::ALL.len());
        for field in MetadataField::ALL {
            let role = SortRole::Metadata(field);
            assert!(
                SORT_ROLE_RADIOS.iter().any(|(_, r)| *r == role),
                "{role:?} がラジオ表に無い"
            );
        }
    }

    fn sort_checked(id: usize, ctx: &CommandContext) -> bool {
        let c = by_id(id).expect("並べ替え項目はレジストリに登録済み");
        let checked = c
            .checked
            .unwrap_or_else(|| panic!("id {id} は checked 述語を持つこと"));
        checked(ctx)
    }

    /// 並べ替えの基準（#1480）は、どの基準・昇降でも**ちょうど 1 つだけ**チェックされること。
    /// 2 つ点くと現在の基準が読めず、どれも点かないと今の並びがメニューから判らない。
    #[test]
    fn sort_role_radios_check_exactly_the_current_role() {
        for (_, role) in SORT_ROLE_RADIOS {
            for descending in [false, true] {
                let ctx = CommandContext {
                    sort: Some(crate::application::item_model::SortSpec::single(
                        *role, descending,
                    )),
                    ..CommandContext::default()
                };
                let checked_ids: Vec<usize> = SORT_ROLE_RADIOS
                    .iter()
                    .filter(|(id, _)| sort_checked(*id, &ctx))
                    .map(|(id, _)| *id)
                    .collect();
                let expected: Vec<usize> = SORT_ROLE_RADIOS
                    .iter()
                    .filter(|(_, r)| r == role)
                    .map(|(id, _)| *id)
                    .collect();
                assert_eq!(checked_ids, expected, "{role:?} / 降順={descending}");
            }
        }
    }

    /// 昇順と降順（#1480）は、基準に依らず**ちょうど片方だけ**チェックされること。
    #[test]
    fn sort_direction_radios_check_exactly_one() {
        for (_, role) in SORT_ROLE_RADIOS {
            for descending in [false, true] {
                let ctx = CommandContext {
                    sort: Some(crate::application::item_model::SortSpec::single(
                        *role, descending,
                    )),
                    ..CommandContext::default()
                };
                let asc = sort_checked(menu::IDM_VIEW_SORT_ASCENDING, &ctx);
                let desc = sort_checked(menu::IDM_VIEW_SORT_DESCENDING, &ctx);
                assert_eq!(asc, !descending, "昇順 / {role:?} 降順={descending}");
                assert_eq!(desc, descending, "降順 / {role:?} 降順={descending}");
            }
        }
    }

    /// ビュー未初期化（`sort: None`）では 7 つのラジオのどれにもチェックが付かないこと。
    #[test]
    fn sort_radios_are_unchecked_without_a_view() {
        let ctx = CommandContext {
            sort: None,
            ..CommandContext::default()
        };
        let ids = SORT_ROLE_RADIOS.iter().map(|(id, _)| *id).chain([
            menu::IDM_VIEW_SORT_ASCENDING,
            menu::IDM_VIEW_SORT_DESCENDING,
        ]);
        for id in ids {
            assert!(!sort_checked(id, &ctx), "id {id} はチェック無しのはず");
        }
    }

    /// 既定（グループ化なし）では「グループ化しない」にチェックが付くこと（#880）。
    /// ここが空になると、メニューを開いた初期状態がどのラジオも点かない見た目になる。
    #[test]
    fn group_role_defaults_to_the_no_grouping_radio() {
        let ctx = CommandContext::default();
        let none = by_id(menu::IDM_VIEW_GROUP_NONE).expect("登録済み");
        assert!((none.checked.expect("checked 述語"))(&ctx));
    }

    /// アイコンサイズのチェックは表示モードのトグルとは独立していること（#883）。
    /// 詳細表示中でも段は保持されるので、「グリッドでないから段のチェックも消える」は誤り。
    #[test]
    fn icon_size_check_does_not_depend_on_the_view_mode() {
        for grid_view in [false, true] {
            let ctx = CommandContext {
                icon_size: crate::presentation::itemviews::item_list_view::IconSize::Large,
                grid_view,
                ..CommandContext::default()
            };
            let large = by_id(menu::IDM_VIEW_ICON_SIZE_LARGE).expect("登録済み");
            assert!(
                (large.checked.expect("checked 述語"))(&ctx),
                "grid_view={grid_view} でも現在の段にチェックが付くこと"
            );
        }
    }

    /// `checked` を持つのは表示メニューのトグル・アイコンサイズの段・グループ表示の基準・
    /// ペイン分割の 2 択だけであること（#1266 / #883 / #880 / #1496）。他のコマンドへ誤って
    /// 付けると、押しても状態が変わらない項目にチェックが出続ける。
    #[test]
    fn only_view_toggles_have_check_predicates() {
        let mut actual: Vec<usize> = COMMANDS
            .iter()
            .filter(|c| c.checked.is_some())
            .map(|c| c.id)
            .collect();
        actual.sort_unstable();
        let mut expected: Vec<usize> = CHECK_TOGGLES
            .iter()
            .map(|(id, _)| *id)
            .chain(CHECK_RADIOS.iter().map(|(id, _)| *id))
            .chain(CHECK_GROUP_RADIOS.iter().map(|(id, _)| *id))
            .chain(CHECK_PANE_RADIOS.iter().map(|(id, _)| *id))
            // 並べ替えの基準 5 つと昇降 2 つ（#1480）。
            .chain(SORT_ROLE_RADIOS.iter().map(|(id, _)| *id))
            .chain([
                menu::IDM_VIEW_SORT_ASCENDING,
                menu::IDM_VIEW_SORT_DESCENDING,
                // 副キー（#1462）の 5 つ。
                menu::IDM_VIEW_SORT_THEN_NAME,
                menu::IDM_VIEW_SORT_THEN_SIZE,
                menu::IDM_VIEW_SORT_THEN_MODIFIED,
                menu::IDM_VIEW_SORT_THEN_CREATED,
                menu::IDM_VIEW_SORT_THEN_TYPE,
                // メタデータ（#2571）の副キー 6 つ。主キー 6 つは SORT_ROLE_RADIOS 経由。
                menu::IDM_VIEW_SORT_THEN_DATE_TAKEN,
                menu::IDM_VIEW_SORT_THEN_DIMENSIONS,
                menu::IDM_VIEW_SORT_THEN_TITLE,
                menu::IDM_VIEW_SORT_THEN_ARTIST,
                menu::IDM_VIEW_SORT_THEN_ALBUM,
                menu::IDM_VIEW_SORT_THEN_PAGES,
            ])
            .collect();
        expected.sort_unstable();
        assert_eq!(actual, expected, "checked を持つコマンドは 5 表の合計だけ");
    }

    /// 実物の `HMENU` へ当てて、`apply_menu_check` がチェックを付け外しできること（#1266）。
    ///
    /// 述語の単体テストだけでは、`CheckMenuItem` の id 指定（`MF_BYCOMMAND`）や フラグの
    /// 組み立てを間違えて**全項目が no-op**になっていても緑になる。ここは `GetMenuState` で
    /// メニュー側の実際の状態を読み返す。
    #[test]
    fn apply_menu_check_toggles_real_menu_items() {
        use windows::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, DestroyMenu, GetMenuState, MF_STRING,
        };

        unsafe {
            let hmenu = CreatePopupMenu().expect("ポップアップメニューを作れること");
            for (id, _) in CHECK_TOGGLES {
                AppendMenuW(hmenu, MF_STRING, *id, windows::core::w!("item"))
                    .expect("項目を追加できること");
            }

            let is_checked = |id: usize| -> bool {
                let s = GetMenuState(hmenu, id as u32, MF_BYCOMMAND);
                assert_ne!(s, u32::MAX, "id {id} がメニューに存在すること");
                s & MF_CHECKED.0 != 0
            };

            // 全 OFF → どれもチェックされない。
            apply_menu_check(hmenu, &CommandContext::default());
            for (id, _) in CHECK_TOGGLES {
                assert!(!is_checked(*id), "全 OFF の文脈で id {id} は未チェック");
            }

            // 1 つずつ ON にして、その項目だけがチェックされる（＝前回のチェックも外れる）。
            for (id, set) in CHECK_TOGGLES {
                let mut ctx = CommandContext::default();
                set(&mut ctx);
                apply_menu_check(hmenu, &ctx);
                for (other, _) in CHECK_TOGGLES {
                    assert_eq!(
                        is_checked(*other),
                        other == id,
                        "id {id} だけを ON にした文脈で、id {other} のチェック状態が合わない"
                    );
                }
            }

            let _ = DestroyMenu(hmenu);
        }
    }

    #[test]
    fn select_all_needs_items() {
        let ctx = CommandContext {
            has_items: false,
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_EDIT_SELECT_ALL, &ctx));
        assert!(enabled(menu::IDM_EDIT_SELECT_ALL, &full()));
    }

    #[test]
    fn wired_select_all_is_in_the_palette() {
        // 「すべて選択」は `FileOpsHandler` で配線済み（#677）のためパレットに掲載する。
        // 項目のある文脈でだけ候補に出る（`needs_items`）ことも固定する。
        let c = by_id(menu::IDM_EDIT_SELECT_ALL).expect("select-all は登録済み");
        assert!(c.in_palette, "配線済みの「すべて選択」はパレットに載る");
        assert!(
            c.aliases.iter().any(|a| a.is_ascii() && !a.is_empty()),
            "パレット絞り込み用の英字エイリアスを持つ"
        );
        assert!(enabled(menu::IDM_EDIT_SELECT_ALL, &full()));
        assert!(!enabled(
            menu::IDM_EDIT_SELECT_ALL,
            &CommandContext::default()
        ));
    }

    #[test]
    fn view_toggles_are_always_enabled() {
        // 表示モード（#535）・隠しファイル表示（#835）のトグルは空フォルダーでも切替可能。
        assert!(enabled(menu::IDM_VIEW_GRID, &CommandContext::default()));
        assert!(enabled(
            menu::IDM_VIEW_SHOW_HIDDEN,
            &CommandContext::default()
        ));
    }

    #[test]
    fn empty_context_disables_every_context_dependent_command() {
        let ctx = CommandContext::default();
        let gated = context_gated();
        assert!(!gated.is_empty(), "文脈依存コマンドが 1 つは存在する");
        for c in gated {
            assert!(!enabled(c.id, &ctx), "{} は空文脈で無効になる", c.id);
        }
    }

    #[test]
    fn unknown_id_stays_enabled() {
        assert!(enabled(usize::MAX, &CommandContext::default()));
    }

    // ===== ファジー照合 =====

    #[test]
    fn empty_query_matches_all() {
        assert_eq!(fuzzy_score("", "コピー"), Some(0));
    }

    #[test]
    fn no_match_returns_none() {
        assert_eq!(fuzzy_score("xyz", "コピー"), None);
    }

    #[test]
    fn prefix_beats_substring_beats_subsequence() {
        let prefix = fuzzy_score("set", "settings").unwrap();
        let substring = fuzzy_score("tin", "settings").unwrap();
        let subseq = fuzzy_score("stg", "settings").unwrap();
        assert!(
            prefix > substring,
            "prefix({prefix}) > substring({substring})"
        );
        assert!(
            substring > subseq,
            "substring({substring}) > subsequence({subseq})"
        );
    }

    #[test]
    fn shorter_target_scores_higher_on_prefix() {
        let short = fuzzy_score("co", "copy").unwrap();
        let long = fuzzy_score("co", "copy files here").unwrap();
        assert!(short > long);
    }

    #[test]
    fn case_insensitive() {
        assert!(fuzzy_score("COPY", "copy").is_some());
        assert!(fuzzy_score("copy", "COPY").is_some());
    }

    #[test]
    fn best_score_matches_via_alias() {
        assert!(best_score("cp", "コピー", "copy", &["cp"]).is_some());
        assert!(best_score("config", "設定", "settings", &["config"]).is_some());
        assert_eq!(best_score("zzz", "コピー", "copy", &["cp"]), None);
    }

    #[test]
    fn best_score_takes_the_maximum() {
        // 完全一致に届かないクエリは、機能名 / コマンド名 / エイリアスの最大値になる。
        let via_name = best_score("set", "設定", "settings", &[]).unwrap();
        assert_eq!(via_name, fuzzy_score("set", "settings").unwrap());
    }

    // ===== コマンド名 / エイリアスの 3 層構造（#1355）=====

    /// 語形の規約はユーザー定義コマンド（#1344）と共有する（[`is_well_formed_word`]）。
    use super::is_well_formed_word as is_well_formed;

    #[test]
    fn command_names_are_well_formed() {
        for c in COMMANDS {
            assert!(
                is_well_formed(c.name),
                "コマンド名 '{}' が語形規約に反する（{}）",
                c.name,
                c.name_key
            );
            for a in c.aliases {
                assert!(
                    is_well_formed(a),
                    "エイリアス '{a}' が語形規約に反する（{}）",
                    c.name_key
                );
            }
        }
    }

    /// コマンド名とエイリアスを合わせた語空間が**全体で一意**であること（#1355 / #1325）。
    ///
    /// 比較はハイフンを落とした形で行う。照合（[`best_score`]）が `copy-path` と `copypath` を
    /// 同じ語として扱う以上、一意性もその形で保証しないと「別名のつもりが実は同じ語」を
    /// 見逃す。パレット非掲載のコマンドも含めて見るのは、名前空間を欠けなく確保するため
    /// （ユーザー定義コマンドの割当先になる、#1344）。
    #[test]
    fn aliases_are_globally_unique() {
        let mut owner: std::collections::HashMap<String, (&str, &str)> =
            std::collections::HashMap::new();
        for c in COMMANDS {
            for word in std::iter::once(c.name).chain(c.aliases.iter().copied()) {
                let key = normalize_word(word);
                if let Some((prev_word, prev_key)) = owner.insert(key, (word, c.name_key)) {
                    panic!(
                        "語 '{word}'（{}）が '{prev_word}'（{prev_key}）と衝突している",
                        c.name_key
                    );
                }
            }
        }
    }

    /// エイリアスでも [`by_name`] で引ける（#1528）。
    ///
    /// `[keybindings]` の引き当てはここを通る。内蔵のエイリアスはユーザー定義コマンド側では
    /// 予約語として押さえられている（`user_entries` の `builtin_words`）ので、ここが名前しか
    /// 見ないと「誰も使えない語」になってしまう。
    #[test]
    fn by_name_resolves_aliases() {
        for c in COMMANDS {
            for a in c.aliases {
                assert_eq!(
                    by_name(a).map(|hit| hit.id),
                    Some(c.id),
                    "エイリアス '{a}'（{}）が引けない",
                    c.name_key
                );
            }
        }
    }

    /// 「閉じたタブを開き直す」（#1343）は名前でもエイリアスでも同じコマンドへ届く。
    ///
    /// [`by_name_resolves_aliases`] が全コマンドの全エイリアスをまとめて確かめている一方、
    /// このコマンドは #1428 の 15 個と同じく既定キーを持たないので、パレット名とエイリアス
    /// `undo-close-tab`（ブラウザー慣習）の両方が実際に引けることをここで名指しに固定する。
    #[test]
    fn reopen_closed_tab_is_reachable_by_name_and_alias() {
        let by_display_name = by_name("reopen-closed-tab").map(|c| c.id);
        let by_alias = by_name("undo-close-tab").map(|c| c.id);
        assert_eq!(by_display_name, Some(menu::IDM_TAB_REOPEN_CLOSED));
        assert_eq!(by_alias, Some(menu::IDM_TAB_REOPEN_CLOSED));
    }

    /// 既定の束縛表（`BINDINGS`）にこのコマンドの束縛が無い。
    fn has_no_default_binding(id: usize) -> bool {
        binding::BINDINGS.iter().all(|b| b.command != id)
    }

    /// 「タブをロック」（`toggle-tab-lock`、#1395）は**既定キーを持たず**、パレットに出る。
    /// `checked` は持たない（`IDM_TAB_*` はメニューバーに載らない。チェックはタブの右クリック
    /// メニューが押したタブから引く）。
    #[test]
    fn toggle_tab_lock_command_is_registered() {
        let command = by_name("toggle-tab-lock").expect("'toggle-tab-lock' が登録されていない");
        assert_eq!(command.id, menu::IDM_TAB_TOGGLE_LOCK);
        assert!(has_no_default_binding(command.id), "既定キーを持たないはず");
        assert!(
            command.checked.is_none(),
            "メニューバーに載らないので述語は持たない"
        );
        assert!(command.in_palette, "コマンドパレットに出るはず");
        assert!(
            command.menu_key.is_some(),
            "右クリックメニューのラベルを持つはず"
        );
    }

    /// 「タブ名を変更」（`tab-rename`、#1437）は `toggle-tab-lock` と同じ形——既定キーを持たず
    /// パレットに出て、右クリックメニューのラベルも持つ。
    #[test]
    fn tab_rename_command_is_registered() {
        let command = by_name("tab-rename").expect("'tab-rename' が登録されていない");
        assert_eq!(command.id, menu::IDM_TAB_RENAME);
        assert!(has_no_default_binding(command.id), "既定キーを持たないはず");
        assert!(command.in_palette, "コマンドパレットに出るはず");
        assert!(
            command.menu_key.is_some(),
            "右クリックメニューのラベルを持つはず"
        );
    }

    /// タブセットの 4 コマンド（#1396）は既定キーを持たずパレットに出る。「保存」「開く」は
    /// タブの右クリックメニューにも並ぶので `menu_key` を持つが、「追記」「削除」はメニュー
    /// バー・右クリックメニューのどちらにも載らない（コマンドパレット経由専用）ので持たない。
    #[test]
    fn tab_set_commands_are_registered() {
        for (name, id, has_menu_key) in [
            ("tab-set-save", menu::IDM_TAB_SET_SAVE, true),
            ("tab-set-open", menu::IDM_TAB_SET_OPEN, true),
            ("tab-set-append", menu::IDM_TAB_SET_APPEND, false),
            ("tab-set-delete", menu::IDM_TAB_SET_DELETE, false),
        ] {
            let command = by_name(name).unwrap_or_else(|| panic!("'{name}' が登録されていない"));
            assert_eq!(command.id, id);
            assert!(
                has_no_default_binding(command.id),
                "'{name}' は既定キーを持たないはず"
            );
            assert!(command.in_palette, "'{name}' はコマンドパレットに出るはず");
            assert!(
                command.checked.is_none(),
                "'{name}' はメニューバーに載らない"
            );
            assert_eq!(
                command.menu_key.is_some(),
                has_menu_key,
                "'{name}' の menu_key の有無が期待と違う"
            );
        }
    }

    /// コマンド名はエイリアスに勝つ（#1528）。
    ///
    /// 語空間は一意（[`aliases_are_globally_unique`]）なので現状は両者が食い違わないが、
    /// [`by_name`] が一致の段を分けていないと、名前と同じ綴りのエイリアスを 1 つ足した瞬間に
    /// 既存の名前が別コマンドへ吸われる。全コマンドが自分自身を引き当てることで固定する。
    #[test]
    fn by_name_prefers_names_over_aliases() {
        for c in COMMANDS {
            assert_eq!(
                by_name(c.name).map(|hit| hit.id),
                Some(c.id),
                "コマンド名 '{}' が自分自身を引き当てない",
                c.name
            );
        }
    }

    /// `A` / `I` のコマンド名が実際の動作と一致する（#1528）。
    ///
    /// `A` は NextFiler 独自の**属性変更ダイアログ**、`I` は**シェルのプロパティシート**である。
    /// 以前は前者が `properties`、後者が `shell-properties` で、名前から連想する動作が逆だった。
    /// `properties` 系の綴りは `I` 側のエイリアスであり、**`A` を指さない**ことまで見る。
    #[test]
    fn attribute_and_information_names_match_their_behavior() {
        assert_eq!(
            by_name("attributes").map(|c| c.id),
            Some(menu::IDM_FILE_PROPERTIES)
        );
        assert_eq!(
            by_name("information").map(|c| c.id),
            Some(menu::IDM_FILE_INFO)
        );
        for word in ["properties", "prop", "property", "shell-properties"] {
            assert_eq!(
                by_name(word).map(|c| c.id),
                Some(menu::IDM_FILE_INFO),
                "'{word}' がシェルのプロパティを指していない"
            );
        }
        // ツリー版も同じ綴り方に揃える。旧名はエイリアスとして引ける。
        assert_eq!(
            by_name("folder-information").map(|c| c.id),
            Some(menu::IDM_TREE_INFO)
        );
        assert_eq!(
            by_name("folder-info").map(|c| c.id),
            Some(menu::IDM_TREE_INFO)
        );
    }

    #[test]
    fn exact_name_beats_exact_alias_beats_prefix() {
        let exact_name = best_score("copy", "コピー", "copy", &[]).unwrap();
        let exact_alias = best_score("cp", "コピー", "copy", &["cp"]).unwrap();
        let prefix = best_score("cop", "コピー", "copy", &[]).unwrap();
        assert!(exact_name > exact_alias, "{exact_name} > {exact_alias}");
        assert!(exact_alias > prefix, "{exact_alias} > {prefix}");
    }

    /// ハイフンを詰めて打っても完全一致として扱う。
    #[test]
    fn exact_match_ignores_hyphens() {
        let hyphenated = best_score("copy-path", "フルパスのコピー", "copy-path", &[]);
        let squashed = best_score("copypath", "フルパスのコピー", "copy-path", &[]);
        assert_eq!(hyphenated, squashed);
        assert_eq!(squashed, Some(SCORE_EXACT_NAME));
    }

    #[test]
    fn every_palette_command_has_an_ascii_name() {
        // すべてのパレットコマンドが英字クエリ（コマンド名）で到達できる。
        for c in COMMANDS.iter().filter(|c| c.in_palette) {
            assert!(
                c.name.is_ascii() && !c.name.is_empty(),
                "{} は英字のコマンド名を持たない",
                c.name_key
            );
        }
    }

    // ===== パレットの並び（#1355）=====
    //
    // 並べ替えは [`palette_candidates`] が持つ。UI 側（`omnibar_controller`）はこれを呼ぶだけ
    // なので、ここで確かめた順序がそのまま実機のドロップダウンの順序になる。

    /// ユーザー定義コマンド（#1344）を持たない、内蔵だけのパレット。
    fn palette(query: &str, ctx: &CommandContext) -> Vec<PaletteEntry> {
        palette_candidates(query, ctx, &[])
    }

    /// 候補が指す内蔵コマンドの id（ユーザー定義コマンドなら `None`）。
    fn builtin_id(entry: &PaletteEntry) -> Option<usize> {
        match entry.target {
            PaletteTarget::Builtin(id) => Some(id),
            PaletteTarget::UserCommand(_) => None,
        }
    }

    /// #1325 の回帰。`duplicate` / `dup` は「複製」を、`duplicates` は「重複ファイルを検索」を
    /// 先頭に出す。エイリアス衝突があった頃は前者が「重複ファイルを検索」に奪われていた。
    #[test]
    fn duplicate_queries_resolve_to_the_intended_command() {
        let ctx = full();
        for q in ["duplicate", "dup"] {
            let top = palette(q, &ctx);
            assert_eq!(
                top.first().and_then(builtin_id),
                Some(menu::IDM_FILE_DUPLICATE),
                "'{q}' の先頭が「複製」でない"
            );
        }
        let top = palette("duplicates", &ctx);
        assert_eq!(
            top.first().and_then(builtin_id),
            Some(menu::IDM_TOOLS_FIND_DUPLICATES),
            "'duplicates' の先頭が「重複ファイルを検索」でない"
        );
    }

    /// コマンド名を打てば、そのコマンドが必ず先頭に来る（語空間が一意であることの帰結）。
    #[test]
    fn typing_a_command_name_puts_that_command_first() {
        let ctx = full();
        for c in COMMANDS.iter().filter(|c| c.in_palette) {
            let candidates = palette(c.name, &ctx);
            assert_eq!(
                candidates.first().and_then(builtin_id),
                Some(c.id),
                "'{}' の先頭が {} でない",
                c.name,
                c.name_key
            );
        }
    }

    /// 実行できないコマンドは候補に出ない（#876 の絞り込みが `palette_candidates` に載っている）。
    #[test]
    fn palette_candidates_exclude_disabled_commands() {
        let empty = CommandContext::default();
        assert!(
            !palette("copy", &empty)
                .iter()
                .any(|c| builtin_id(c) == Some(menu::IDM_EDIT_COPY)),
            "対象が無い文脈でコピーが候補に出ている"
        );
        assert!(
            palette("copy", &full())
                .iter()
                .any(|c| builtin_id(c) == Some(menu::IDM_EDIT_COPY))
        );
    }

    /// **`scope` はパレットの掲載条件ではない**（#1479 の実機検証で判明）。
    ///
    /// `Scope::List` の配置系コマンドは、ツリーにフォーカスがある文脈（`list_focused: false`）
    /// でも対象があれば候補に出る——`palette_candidates` が見るのは `in_palette` と `enabled`
    /// だけで、`scope` を読むのはキー束縛表（`keyboard::binding`）だからである。
    ///
    /// コメントと仕様書には長らく「ツリーにフォーカスがある間はパレットに出さない」と書いて
    /// あったが、**それを確かめるテストは 1 本も無かった**。実測に合わせて記述を直したので、
    /// ここで実際の掲載条件を固定する。
    ///
    /// 対照として、`list_focused` を実際に見るコマンド（#1412）が同じ文脈で消えることを
    /// 併せて見る——**掲載条件そのものが壊れて全部出ているだけ**では「`scope` は効かない」の
    /// 証拠にならない。
    #[test]
    fn placement_commands_are_listed_even_when_the_tree_has_focus() {
        let tree = CommandContext {
            list_focused: false,
            ..full()
        };
        for (query, id) in [
            ("copy-keep-folders", menu::IDM_EDIT_COPY_KEEP_FOLDERS),
            ("move-keep-folders", menu::IDM_EDIT_MOVE_KEEP_FOLDERS),
            ("copy-flatten", menu::IDM_EDIT_COPY_FLATTEN),
            ("move-flatten", menu::IDM_EDIT_MOVE_FLATTEN),
            ("copy-as", menu::IDM_EDIT_COPY_AS),
            ("move-as", menu::IDM_EDIT_MOVE_AS),
        ] {
            assert!(
                palette(query, &tree)
                    .iter()
                    .any(|c| builtin_id(c) == Some(id)),
                "{query} はツリーにフォーカスがあっても候補に出る（scope は掲載条件ではない）"
            );
        }
        assert!(
            !palette("new-folder-with-selection", &tree)
                .iter()
                .any(|c| builtin_id(c) == Some(menu::IDM_DIR_NEW_WITH_SELECTION)),
            "対照: `list_focused` を見るコマンドはこの文脈で消える（掲載条件は生きている）"
        );
        assert!(
            !palette("lift-contents", &tree)
                .iter()
                .any(|c| builtin_id(c) == Some(menu::IDM_EDIT_LIFT_CONTENTS)),
            "引き上げ（#1439）も `list_focused` を見るのでこの文脈で消える"
        );
    }

    /// 「フォルダーの中身を引き上げ」（#1439）は、**一覧に選択があり書き込み可能な場所**
    /// でだけ有効。宛先はカレント固定なので、選択項目を新しいフォルダーへ移動（#1412）と
    /// 同じ規則（`needs_writable_and_list_target`）。
    #[test]
    fn lift_contents_needs_a_list_selection() {
        assert!(enabled(menu::IDM_EDIT_LIFT_CONTENTS, &full()));

        for (why, ctx) in [
            (
                "選択が無い",
                CommandContext {
                    has_target: false,
                    ..full()
                },
            ),
            (
                "ツリーにフォーカスがある",
                CommandContext {
                    list_focused: false,
                    ..full()
                },
            ),
            (
                "カレントが読み取り専用",
                CommandContext {
                    writable: false,
                    ..full()
                },
            ),
        ] {
            assert!(
                !enabled(menu::IDM_EDIT_LIFT_CONTENTS, &ctx),
                "{why} のとき無効であるべき"
            );
        }
    }

    /// #1326 の回帰。ごみ箱を開いていない文脈では復元がパレットに載らない。
    ///
    /// 以前は `enabled: always` だったため通常フォルダーでも候補に出て、実行すると
    /// （対象があれば）「ごみ箱内に復元対象が見つかりませんでした」のモーダル、対象が無ければ
    /// 無反応、という到達不能なコマンドになっていた。**`full()` 側も併せて見る**——有効条件を
    /// 単に厳しくしただけで、ごみ箱の中でも出なくなっていては直したことにならない。
    #[test]
    fn restore_commands_appear_only_inside_the_recycle_bin() {
        let outside = CommandContext {
            in_recycle_bin: false,
            ..full()
        };
        for (query, id) in [
            ("restore", menu::IDM_EDIT_RESTORE),
            ("restore-all", menu::IDM_EDIT_RESTORE_ALL),
        ] {
            assert!(
                !palette(query, &outside)
                    .iter()
                    .any(|c| builtin_id(c) == Some(id)),
                "ごみ箱の外で '{}' が候補に出ている",
                query
            );
            assert!(
                palette(query, &full())
                    .iter()
                    .any(|c| builtin_id(c) == Some(id)),
                "ごみ箱の中で '{}' が候補に出ていない",
                query
            );
        }
    }

    /// すべて復元は選択に依らない（対象はごみ箱の中身そのもの）。復元は選択が要る。
    #[test]
    fn restore_all_ignores_the_selection_but_restore_does_not() {
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_EDIT_RESTORE, &no_target));
        assert!(enabled(menu::IDM_EDIT_RESTORE_ALL, &no_target));
    }

    /// ごみ箱の中では、対象を書ける場所でなくても**削除系だけ**が有効になる（#1600）。
    ///
    /// ごみ箱を開いているときの実際の文脈を作る——`ShellFileSystem` は `as_writable()` を
    /// 持たないので、`command_context` は `writable` / `target_writable` に偽を流す。この状態で
    /// 削除・完全削除が押せないと「ごみ箱を空にする」＝全件しか手段が無くなる（本 Issue）。
    ///
    /// **リネーム側も併せて見る**。ごみ箱項目に `rename` verb は無いので、ここまで開くと
    /// 「押せるのに実らない」を作る。有効条件を緩めた範囲が削除に留まっていることを固定する。
    #[test]
    fn delete_commands_are_enabled_inside_the_recycle_bin() {
        let bin = CommandContext {
            writable: false,
            target_writable: false,
            in_recycle_bin: true,
            ..full()
        };
        for id in [menu::IDM_EDIT_DELETE, menu::IDM_EDIT_DELETE_PERMANENT] {
            assert!(enabled(id, &bin), "ごみ箱で id={id} が淡色のまま");
        }
        for id in [
            menu::IDM_EDIT_RENAME,
            menu::IDM_BATCH_RENAME,
            menu::IDM_EDIT_MOVE,
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_FILE_TIMESTAMP,
            menu::IDM_FILE_UNBLOCK,
        ] {
            assert!(!enabled(id, &bin), "ごみ箱で id={id} まで開いている");
        }
        // 対象が無ければ削除系も無効（ごみ箱を開いているだけでは押せない）。
        assert!(!enabled(
            menu::IDM_EDIT_DELETE,
            &CommandContext {
                has_target: false,
                ..bin
            }
        ));
    }

    /// ごみ箱を空にするのは、ごみ箱を開いていなくても実行できる（対象がカレントではなく
    /// ごみ箱そのものであるため。Explorer と同じ）。
    #[test]
    fn empty_recycle_bin_is_reachable_from_anywhere() {
        assert!(enabled(
            menu::IDM_EDIT_EMPTY_RECYCLE_BIN,
            &CommandContext::default()
        ));
        assert!(
            palette("empty-recycle-bin", &CommandContext::default())
                .iter()
                .any(|c| builtin_id(c) == Some(menu::IDM_EDIT_EMPTY_RECYCLE_BIN))
        );
    }

    /// 仮想ごみ箱を開くコマンドは、どこからでも実行でき、パレットにも別名でも出る（#1434）。
    #[test]
    fn open_virtual_trash_is_reachable_from_anywhere() {
        assert!(enabled(
            menu::IDM_GO_VIRTUAL_TRASH,
            &CommandContext::default()
        ));
        for query in ["open-virtual-trash", "vtrash", "virtual-trash"] {
            assert!(
                palette(query, &CommandContext::default())
                    .iter()
                    .any(|c| builtin_id(c) == Some(menu::IDM_GO_VIRTUAL_TRASH)),
                "{query} でパレットに出ない"
            );
        }
    }

    /// 空クエリでは実行可能なパレットコマンドが全件出る（起動直後の一覧）。
    #[test]
    fn empty_query_lists_every_enabled_palette_command() {
        let ctx = full();
        let expected = COMMANDS
            .iter()
            .filter(|c| c.in_palette && (c.enabled)(&ctx))
            .count();
        assert_eq!(palette("", &ctx).len(), expected);
    }

    /// ドロップダウンの行は機能名にコマンド名を併記する。
    #[test]
    fn palette_label_always_appends_the_command_name() {
        let row = palette("onedrive-login", &full())
            .into_iter()
            .find(|e| builtin_id(e) == Some(menu::IDM_NET_ODP_LOGIN))
            .expect("onedrive-login が候補に無い");
        assert!(row.label.ends_with("  —  onedrive-login"), "{}", row.label);
    }

    // ===== ユーザー定義コマンドの掲載（#1344）=====

    /// 名指しできるユーザー定義コマンド 1 件。
    fn user(alias: &str, display: &str, index: usize) -> user_entries::UserEntry {
        user_entries::UserEntry {
            index,
            alias: alias.to_string(),
            display: display.to_string(),
        }
    }

    /// 候補が指すユーザー定義コマンドのエイリアス（内蔵なら `None`）。
    fn user_alias(entry: &PaletteEntry) -> Option<&str> {
        match &entry.target {
            PaletteTarget::UserCommand(alias) => Some(alias),
            PaletteTarget::Builtin(_) => None,
        }
    }

    /// エイリアスの完全一致は、内蔵コマンドと同じ最上位の段で先頭に来る。
    ///
    /// 内蔵より下の段に落とすと、`winmerge` と打っても部分一致した内蔵コマンドが先に並び、
    /// 「第一級で並ぶ」という #1344 の要求が満たせない。
    #[test]
    fn a_user_command_alias_matches_at_the_top_tier() {
        let entries = [user("winmerge", "差分を取る", 0)];
        let top = palette_candidates("winmerge", &full(), &entries);

        assert_eq!(top.first().and_then(user_alias), Some("winmerge"));
        assert!(top[0].label.ends_with("  —  winmerge"), "{}", top[0].label);
    }

    /// **候補は並び順 index ではなくエイリアスを運ぶ**（PR #1534 レビュー P2）。
    ///
    /// index を運ぶと、候補を出してから選ぶまでのあいだに config が外部編集されて同じ位置に
    /// 別の登録が入った場合、画面で選んだのとは違う外部プロセスが起動する。エイリアスは
    /// 登録の同一性を表すので、実行時に引き直しても指す先がずれない。
    #[test]
    fn a_user_command_candidate_carries_its_alias_not_its_position() {
        // 並び順だけが違う 2 つのスナップショット。同じエイリアスなら同じ実行対象になる。
        let first = palette_candidates("winmerge", &full(), &[user("winmerge", "差分", 0)]);
        let moved = palette_candidates("winmerge", &full(), &[user("winmerge", "差分", 7)]);
        assert_eq!(first[0].target, moved[0].target);
        assert_eq!(
            first[0].target,
            PaletteTarget::UserCommand("winmerge".to_string())
        );
    }

    /// 表示名（日本語）でも引ける。IME で打てる利点は内蔵の機能名と同じ。
    #[test]
    fn a_user_command_is_reachable_by_its_display_name() {
        let entries = [user("winmerge", "差分を取る", 0)];
        assert!(
            palette_candidates("差分", &full(), &entries)
                .iter()
                .any(|e| user_alias(e) == Some("winmerge"))
        );
    }

    /// 内蔵コマンドを絞り込みで消す文脈でも、ユーザー定義コマンドは候補に残る。
    ///
    /// 実行できるかは引数マクロの値が揃っているかで決まり、[`CommandContext`] では表せない。
    /// ここで落とすと「1 ペイン表示にしただけで `$D` しか使わない登録まで消える」。
    #[test]
    fn user_commands_ignore_the_command_context() {
        let entries = [user("winmerge", "差分を取る", 0)];
        let empty = CommandContext::default();
        assert!(
            palette_candidates("winmerge", &empty, &entries)
                .iter()
                .any(|e| user_alias(e) == Some("winmerge"))
        );
    }

    /// 空クエリでは内蔵と合わせて全件並ぶ（内蔵が先、ユーザー定義が後）。
    #[test]
    fn an_empty_query_lists_user_commands_after_the_builtins() {
        let ctx = full();
        let entries = [user("winmerge", "差分を取る", 0), user("term", "端末", 1)];
        let all = palette_candidates("", &ctx, &entries);

        assert_eq!(all.len(), palette("", &ctx).len() + entries.len());
        assert_eq!(
            all.iter()
                .rev()
                .take(2)
                .filter_map(user_alias)
                .collect::<Vec<_>>(),
            vec!["term", "winmerge"]
        );
    }

    /// アドレスバーへのフォーカスはパレットから起動できる（#1526）。
    ///
    /// 既定キー `4` を手放した代わりの入口なので、`in_palette` を戻すとキーボードからの
    /// 到達手段が `Tab` 巡回（#1532）だけになる。束縛を外したことは binding.rs の
    /// `focus_address_bar_has_no_default_binding` が見る。
    #[test]
    fn focus_address_bar_is_in_the_palette() {
        let c = by_name("focus-address-bar").expect("focus-address-bar が引けない");
        assert!(c.in_palette, "パレット掲載が外れている");
        // 実際に候補へ出るところまで見る（`in_palette` を立てても `enabled` が絞れば出ない）。
        // 引き当てではなく**パレットの並び**が対象なので、`by_name` では代用できない。
        for query in ["focus-address-bar", "address"] {
            assert_eq!(
                palette(query, &full()).first().and_then(builtin_id),
                Some(c.id),
                "'{query}' でアドレスバーが先頭候補にならない"
            );
        }
    }

    /// 命名規約と全コマンド名がドキュメントに載っていること（#1355 の作業内容 6）。
    ///
    /// 表を人力で同期する限りドリフトは必ず起きる。カタログを直接読んで突き合わせる
    /// （`cheat_sheet` の `every_message_key_is_translated_in_both_locales` と同じ手口）。
    #[test]
    fn command_names_are_documented() {
        const DOC: &str = include_str!("../../docs/dev/specs/operations/commands.md");
        for c in COMMANDS {
            assert!(
                DOC.contains(&format!("`{}`", c.name)),
                "コマンド名 '{}' が commands.md に載っていない（{}）",
                c.name,
                c.name_key
            );
        }
    }

    /// コマンドバーに置く意味が薄いため glyph を持たせないコマンド（#2606）。
    ///
    /// `in_palette = false`（`WM_COMMAND` 未配線＝バーから押しても動かない）のコマンドは
    /// ここに書かなくても対象外として扱う。
    const NOT_FOR_COMMAND_BAR: &[&str] = &[
        // カーソル・フォーカス・キー操作の文脈に依存する。
        "prev-drive",
        "next-drive",
        "focus-other-pane",
        "focus-left-pane",
        "focus-right-pane",
        "mark-to-end",
        "mark-to-start",
        "mark-range-from-last",
        "cursor-first",
        "cursor-last",
        "extend-to-first",
        "extend-to-last",
        "focus-address-bar",
        "move-tab-left",
        "move-tab-right",
        "switch-side-pane-tab",
        // バー自身の表示切替・設定の入出力など、稀な操作。
        "exit",
        "tab-set-append",
        "tab-set-delete",
        "toggle-toolbar",
        "toggle-folder-bar",
        "toggle-status-bar",
        "toggle-held-filter-scope",
        "reset-view-props",
        "settings-export",
        "settings-import",
        "center-window",
        // タブ・プレビュー・書庫の右クリックメニュー専用。
        "duplicate-tab",
        "move-tab-to-other-pane",
        "copy-tab-to-other-pane",
        "close-other-tabs",
        "close-left-tabs",
        "close-right-tabs",
        "tab-rename",
        "toggle-preview-window-topmost",
        "preview-encoding",
        "preview-load-full",
        "preview-load-excluded",
        "preview-rotate-left",
        "preview-rotate-right",
        "preview-flip-horizontal",
        "preview-flip-vertical",
        "preview-actual-size",
        "preview-fit",
        "preview-copy-image",
        "preview-copy-text",
        "preview-next",
        "preview-prev",
        "preview-slideshow",
        "archive-encoding",
        "archive-password",
        // 族の個別項目。入口のメニューコマンド（sort-menu / group-menu / toggle-grid）で足りる。
        "icon-size-medium",
        "icon-size-large",
        "icon-size-extra-large",
        "sort-by-name",
        "sort-by-size",
        "sort-by-modified",
        "sort-by-created",
        "sort-by-type",
        "sort-by-date-taken",
        "sort-by-dimensions",
        "sort-by-title",
        "sort-by-artist",
        "sort-by-album",
        "sort-by-pages",
        "sort-ascending",
        "sort-descending",
        "sort-next-role",
        "sort-prev-role",
        "sort-then-by-name",
        "sort-then-by-size",
        "sort-then-by-modified",
        "sort-then-by-created",
        "sort-then-by-type",
        "sort-then-by-date-taken",
        "sort-then-by-dimensions",
        "sort-then-by-title",
        "sort-then-by-artist",
        "sort-then-by-album",
        "sort-then-by-pages",
        "sort-clear-secondary",
        "group-none",
        "group-by-name",
        "group-by-type",
        "group-by-modified",
        "group-by-created",
        "group-by-size",
        "group-by-date-taken",
        "group-by-dimensions",
        "group-by-title",
        "group-by-artist",
        "group-by-album",
        "group-by-pages",
        // アカウント操作と接続先別の新規接続（接続の管理から辿れる）。
        "smb-connect",
        "sftp-connect",
        "ftp-connect",
        "webdav-connect",
        "s3-connect",
        "seafile-connect",
        "mega-connect",
        "m365-login",
        "m365-logout",
        "onedrive-login",
        "onedrive-logout",
        "google-drive-login",
        "google-drive-logout",
        "dropbox-login",
        "dropbox-logout",
        "box-login",
        "box-logout",
        "pcloud-login",
        "pcloud-logout",
    ];

    /// 配線済みのコマンドは「glyph 有り」「対象外」のちょうど一方に入ること（#2606）。
    ///
    /// コマンドを足したのに glyph も対象外の分類も付けていないと落ちる（バーに置くと黙って仮の
    /// 絵になる）。Fluent グリフで表せないなら独自アイコン（#2607、`glyph_icon::CUSTOM_ICONS`）を
    /// 足す。対象外のコマンドに glyph を付けた場合、名前を変えてリストが空振りした場合も落ちる。
    #[test]
    fn command_bar_glyph_inventory_is_complete() {
        for name in NOT_FOR_COMMAND_BAR {
            assert!(
                COMMANDS.iter().any(|c| c.name == *name),
                "分類リストの {name} がレジストリに無い"
            );
        }
        for c in COMMANDS {
            let excluded = NOT_FOR_COMMAND_BAR.contains(&c.name) || !c.in_palette;
            assert_ne!(
                c.glyph.is_some(),
                excluded,
                "{} は glyph 有り / 対象外のちょうど一方に入る (glyph={:?}, excluded={excluded})",
                c.name,
                c.glyph
            );
        }
    }

    /// 独自アイコン（#2607）はそれぞれちょうど 1 つのコマンドが使い、表の全部がどこかで使われる
    /// こと。
    ///
    /// 独自アイコンは Fluent グリフで表せない（または既存の絵と重なる）コマンドのために 1 つずつ
    /// 描いたもので、2 つのコマンドが共有すると絵で見分けられなくなる。使われない絵は消し忘れ。
    #[test]
    fn custom_icons_are_each_used_once() {
        use crate::presentation::glyph_icon::CUSTOM_ICONS;
        for (cp, _) in CUSTOM_ICONS {
            let users: Vec<_> = COMMANDS
                .iter()
                .filter(|c| c.glyph == Some(*cp))
                .map(|c| c.name)
                .collect();
            assert_eq!(
                users.len(),
                1,
                "独自アイコン U+{cp:04X} の使い手: {users:?}"
            );
        }
    }

    /// レジストリの glyph が独自アイコンの予約帯（#2607）に入るなら、それは表に在る独自アイコン
    /// であること。
    ///
    /// 帯の中で表に無い番号はフォントにも無いので、どの経路でも空白になる。
    #[test]
    fn registry_glyphs_in_custom_range_are_custom_icons() {
        use crate::presentation::glyph_icon::{CUSTOM_RANGE, is_custom};
        for c in COMMANDS {
            let Some(g) = c.glyph else { continue };
            if CUSTOM_RANGE.contains(&g) {
                assert!(
                    is_custom(g),
                    "{} の glyph U+{g:04X} が独自アイコンの表に無い",
                    c.name
                );
            }
        }
    }

    /// 「…」（オーバーフロー）のグリフを glyph として持つコマンドが無いこと（#2606）。
    ///
    /// `MORE` は glyph の無いボタンのフォールバックと「…」ボタン自身の絵。コマンドに仮置きすると
    /// 「…」ボタンと見分けが付かない（select-all / attributes がそうなっていた）。
    #[test]
    fn no_command_uses_the_overflow_glyph() {
        for c in COMMANDS {
            assert_ne!(
                c.glyph,
                Some(glyph::MORE),
                "{} が「…」のグリフを持っている",
                c.name
            );
        }
    }

    /// レジストリの glyph が、搭載されているアイコンフォントの両方に在ること（#2606）。
    ///
    /// Windows 10 では Segoe MDL2 Assets へフォールバックするため、Fluent にしか無いグリフは
    /// そこで空白になる。搭載されていないフォントは測れないので飛ばす（どちらも無ければ空振り）。
    /// 独自アイコン（#2607）はフォントを通さずに描くので対象外。
    #[test]
    fn registry_glyphs_exist_in_both_icon_fonts() {
        use crate::presentation::glyph_icon::{FLUENT_FACE, MDL2_FACE, face_has_glyph, is_custom};
        for face in [FLUENT_FACE, MDL2_FACE] {
            for c in COMMANDS {
                let Some(g) = c.glyph.filter(|&g| !is_custom(g)) else {
                    continue;
                };
                if let Some(present) = face_has_glyph(face, g) {
                    assert!(present, "{} の glyph U+{g:04X} が {face} に無い", c.name);
                }
            }
        }
    }
}
