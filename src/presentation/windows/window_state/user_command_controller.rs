//! ユーザー定義外部コマンド（ランチャー）の起動（#867、`Shift+X`）。
//!
//! 設定 `[[user_commands]]` に登録した外部ツールをポップアップに並べ、選ばれたものを
//! 選択状態から作った引数で起動する。伝統的ファイラー（だいなファイラーの「外部コマンド」・
//! あふw の `B`）のランチャーに相当し、`X`（関連付け実行）・`E`（編集）・`V`（登録ビューアー、
//! #855）とは独立した枠。
//!
//! # 個々の登録をメニューバーへ並べない理由
//!
//! メニューバーは起動時に 1 度だけ組み立てる（[`menu::create_menu`]）。登録をそこへ直接
//! 並べると、設定ダイアログで足したコマンドが次回起動まで出てこない。ポップアップは押した
//! ときに毎回組むので、この陳腐化が構造的に起きない。
//!
//! # 対象の取り方
//!
//! - `$F` / `$N`（カーソル項目）は [`NavigationController::get_focused_item`] から取り、
//!   `..`（[`FileType::ParentDir`]）は落とす。`..` の `FileItem` は **path が親フォルダー
//!   自身**なので、通すと外部ツールが親フォルダーを対象に動く（#1103 / #1113 と同型）。
//! - `$MF`（チェック項目）は [`Pane::get_selected_file_items`] 由来なので `..` の除外は
//!   中央のフィルター（#1274）に従う。未チェックならカーソル行 1 件へフォールバックする。
//! - 外部プロセスへ渡せるのは OS のファイルシステムパスだけなので、項目は
//!   `local_physical_source_ok`（#1278 と同じ観点）、フォルダーは `local_physical_dest_ok`
//!   （#877 と同じ観点）で絞る。**両者を取り違えると検索結果（`search://`）で食い違う**。
//!
//! ツリーの右クリック（#1735）だけは対象が一覧ではなく**押したノード**になる。どちらから
//! 起動したかは [`MacroTarget`] が運び、値の作り方は `macro_values` の 1 か所で分かれる。
//!
//! # 起動の回数（#1345）
//!
//! 既定は 1 回で、上の値をそのまま 1 つのコマンドラインへ差し込む（`$MF` は 1 プロセスへ
//! 全件を渡す）。`per_item` を書いた登録だけが**チェック項目 1 件ごとに 1 回ずつ**起こす形へ
//! 割れる。割るかどうかを決めるのは `run_action` の 1 か所で、材料は 2 つ——`per_item` の
//! 設定と、**テンプレートが項目を指すマクロを使っているか**（`CommandMacro::is_per_item`）。
//! 後者を見ないと、`$D` しか使わない登録が同じ引数のプロセスを N 個並べる。
//!
//! 何回起こすかは [`LaunchPlan`] が値の並びとして持ち、件数の関門（`confirm_threshold`）も
//! 同じ計画に載る。起動側は計画を順に消化するだけで、判断を持たない。
//!
//! [`menu::create_menu`]: crate::presentation::components::menu::create_menu
//! [`FileType::ParentDir`]: crate::domain::FileType::ParentDir
//! [`Pane::get_selected_file_items`]: crate::presentation::components::pane::Pane::get_selected_file_items

use super::popup_host::{self, PopupRequest};
use super::{NavigationController, WindowState};
use crate::application::item_condition::ItemCondition;
use crate::application::item_model::MetadataKey;
use crate::domain::config::UserCommandConfig;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::user_command::CommandMacro;
use crate::infrastructure::user_command_launch::{MacroValues, UserCommandError};
use crate::presentation::components::menu;
use std::cell::OnceCell;
use windows::Win32::Foundation::HWND;

/// ランチャー（`Shift+X`）を押したときに実際に何が起きるか。
///
/// プロセス起動もメニュー表示も伴わない判定部分をここへ切り出し、表として検証できるように
/// する（#855 の `ViewerAction` と同型）。
#[derive(Debug, PartialEq, Eq)]
enum LauncherAction {
    /// この並びでポップアップを出す（[`MenuEntries`] が id と表示名の両方を持つ）。
    Show(MenuEntries),
    /// 開けない理由をトーストで知らせる。
    Warn(UserCommandBlocked),
}

/// メニューへ並べる候補を絞り込む対象（`patterns`, #1358 / `when`, #1736）。
///
/// **呼び出し側が必ず明示する**（既定値を置かない）。省略できると、次に足す呼び出し側が
/// 「対象を持たない」を選んだつもりで実は `ActivePane` 相当に倒れる、という取り違えが
/// [`MacroTarget`] と同じ理由で起きる。
pub struct MenuTarget<'a> {
    /// `patterns` が照合する表示名。対象が決まらない場所（一覧の余白）では `None`。
    name: Option<String>,
    /// `when` が照合する対象そのもの。
    condition: ConditionTarget<'a>,
}

/// [`MenuTarget`] のうち `when` の照合方法を分ける部分。
enum ConditionTarget<'a> {
    /// 対象が決まらない場所（一覧の余白）。`when` を書いた登録は出さない。
    None,
    /// 一覧の項目（[`Pane::get_selected_file_items_with_metadata`] 相当）。**呼ぶたびに取り直すと
    /// 重い**ので、実際に `when` を持つ候補があるときだけ 1 回呼ぶ遅延クロージャで持つ。各項目には
    /// 一覧モデルが持つ走査済みのメタデータ（#2578）が添う。
    ///
    /// [`Pane::get_selected_file_items_with_metadata`]: crate::presentation::components::pane::Pane::get_selected_file_items_with_metadata
    Selection(&'a dyn Fn() -> Vec<(FileItem, MetadataKey)>),
    /// ツリーのノード・タブが指す「場所」。名前と種類（フォルダー）以外の実体を持たない。
    Place { name: Option<String> },
}

impl<'a> MenuTarget<'a> {
    /// 対象が決まらない場所（一覧の余白）。
    pub fn none() -> Self {
        Self {
            name: None,
            condition: ConditionTarget::None,
        }
    }

    /// 一覧の項目が対象（`Shift+X` のランチャー / 一覧の右クリック）。エイリアスやキー割当で
    /// 名指しした起動は絞り込まないので、ここを通らない。
    ///
    /// `name` は `patterns` が照合する表示名（押した行のカーソル項目）。`selected` は
    /// `when` を持つ候補があるときだけ呼ばれる、選択集合（と各項目の走査済みメタデータ, #2578）を
    /// 取るクロージャ。
    pub fn selection(
        name: Option<String>,
        selected: &'a dyn Fn() -> Vec<(FileItem, MetadataKey)>,
    ) -> Self {
        Self {
            name,
            condition: ConditionTarget::Selection(selected),
        }
    }

    /// ツリーのノード・タブが指す場所が対象（#1735 / #1734）。
    pub fn place(name: Option<String>) -> Self {
        Self {
            name: name.clone(),
            condition: ConditionTarget::Place { name },
        }
    }
}

/// ポップアップへ並べた登録と、その並びに割り当てた帯 id（#867 / #1440 / #1358）。
///
/// # id は「表示した並びの位置」であって、config での位置ではない
///
/// 以前は `config.user_commands()` での index をそのまま
/// [`menu::USER_CMD_FIRST`] へ足していた。`patterns`（#1358）の絞り込みが入るまでは両者が
/// 一致していたが、入った途端にずれる——しかも**上限（[`menu::USER_CMD_CAPACITY`]）の判定が
/// 絞り込みより先に効く**ため、一致する登録が上限より後ろにあると
/// 「実行できる項目が 1 つも無いポップアップ」（区切り線と『N 件は載せられません』だけ）が
/// 出た（PR #1923 レビュー P3）。同じ理由で、右クリックメニューは上限より後ろの一致登録を
/// 黙って落としていた。
///
/// そこで**絞り込んでから**上限を当て、id は残った並びの位置（slot）にする。解決先は
/// `config` を引き直すのではなく**この型が持つ並びそのもの**——`PopupRequest` の `data` で
/// 選択の確定まで運ぶので、利用者が見てクリックした行と起動する登録が構造的に一致する。
/// タグ帯（#1317）が既に採っている作法と同じで、`config.toml` を開いたまま並べ替えられても
/// 取り違えが起きない（PR #1534 / #1733 レビュー P2 が塞いだ穴も、読み直す余地が無いので
/// 同じく閉じたまま）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntries {
    /// **表示した順**の登録。帯 id はこの並びの位置で決まる。
    shown: Vec<UserCommandConfig>,
    /// 帯（64 枠）に載りきらなかった件数。**数えるのは絞り込みを通った登録だけ**——
    /// 一致しなかった登録まで「載りきらなかった」に数えると、出るはずのないものが隠れて
    /// いると読める。
    dropped: usize,
}

impl MenuEntries {
    /// `Shift+X` のランチャーに並べる登録（実行できる登録すべてが候補）。
    pub fn for_launcher(config: &crate::domain::config::AppConfig, target: &MenuTarget) -> Self {
        Self::collect(config, target, |_| true)
    }

    /// 右クリックメニュー（#1440 / #1735）に並べる登録（`scope` を書いた登録だけが候補）。
    pub fn for_context_menu(
        config: &crate::domain::config::AppConfig,
        scope: crate::domain::user_command::ContextMenuScope,
        target: &MenuTarget,
    ) -> Self {
        Self::collect(config, target, |entry| entry.shows_in(scope))
    }

    /// 候補を絞り、**絞った後の並び**へ帯の上限を当てる。
    fn collect(
        config: &crate::domain::config::AppConfig,
        target: &MenuTarget,
        keep: impl Fn(&UserCommandConfig) -> bool,
    ) -> Self {
        // `when`（#1736）を持つ候補があるときだけ選択集合を取る。項目ごとの小文字名は
        // 1 回だけ作って登録間で共有する（`ItemCondition::matcher` は登録ごとに 1 回組む）。
        let selection: OnceCell<Vec<(FileItem, String, MetadataKey)>> = OnceCell::new();
        let matching: Vec<UserCommandConfig> = config
            .user_commands()
            .into_iter()
            .filter(|entry| keep(entry))
            .filter(|entry| UserCommandController::matches_target(entry, target.name.as_deref()))
            .filter(|entry| UserCommandController::matches_condition(entry, target, &selection))
            .cloned()
            .collect();
        let dropped = matching.len().saturating_sub(menu::USER_CMD_CAPACITY);
        let mut shown = matching;
        shown.truncate(menu::USER_CMD_CAPACITY);
        Self { shown, dropped }
    }

    /// メニューへ積む `(コマンド id, 表示名)`。
    ///
    /// 表示名を欠く登録は `config.user_commands()` が既に落としているので、ここで消える行は
    /// 無い（`unwrap_or_default` に落ちる並びを作らないための `filter_map` ではなく、
    /// 型の都合で `Option` を剥がすだけ）。
    pub fn items(&self) -> Vec<(usize, String)> {
        self.shown
            .iter()
            .enumerate()
            .filter_map(|(slot, entry)| {
                entry
                    .display_name()
                    .map(|name| (menu::USER_CMD_FIRST + slot, name.to_string()))
            })
            .collect()
    }

    /// 並べる登録が 1 件も無いか。
    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    /// 帯に載りきらなかった件数（ポップアップの末尾に明示する）。
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// 帯 id が指す登録を、**その id を振ったときの並び**から引く。帯の外・範囲外なら `None`。
    ///
    /// # 設定を引数に取らないのが肝
    ///
    /// 以前は `&AppConfig` を受け取り `user_commands()` の index で引いていたため、
    /// 「メニューを並べたときと同じスナップショットを渡すこと」が呼び出し側の約束事だった。
    /// ここが持つのは**並べた登録そのもの**なので、その約束が型で守られる。
    pub fn entry_for_command_id(&self, id: usize) -> Option<UserCommandConfig> {
        let slot = menu::user_cmd_index(id)?;
        self.shown.get(slot).cloned()
    }
}

/// ランチャーの項目を選んだときに実際に何が起きるか。
#[derive(Debug, PartialEq, Eq)]
enum RunAction {
    /// この計画どおりに起動する（`Box` は他の枝との大きさの差を詰めるため）。
    Launch(Box<LaunchPlan>),
    /// 起動できない理由をトーストで知らせる。
    Warn(UserCommandBlocked),
}

/// 起動の計画（登録の内容と、**起動 1 回ぶんずつ**の値, #867 / #1345）。
///
/// 件数の関門（[`confirm_from`](Self::confirm_from)）を計画に載せて運ぶのは `E`（#1490）と
/// 同じ理由——閾値が config の値なので、副作用側で読み直すと 1 打鍵で 2 回ディスクを読み、
/// 判定と関門が別々の世代の設定を見うる。
#[derive(Debug, PartialEq, Eq)]
pub struct LaunchPlan {
    entry: UserCommandConfig,
    /// 起動 1 回ぶんの値の並び。**外側の長さが起動の回数**で、`per_item` を書いていない
    /// 登録では 1 要素だけになる（#1345 以前の挙動そのもの）。
    values: Vec<MacroValues>,
    /// 起動回数がこの数**以上**なら起こす前に確認する。`None` は確認しない（閾値 `0`）。
    confirm_from: Option<usize>,
    /// `$I`（#1537）を使う登録で、起動前に入力を尋ねるための材料。使わなければ `None`。
    prompt: Option<InputPrompt>,
}

/// `$I` の入力ダイアログに出す材料（#1537）。
#[derive(Debug, PartialEq, Eq)]
struct InputPrompt {
    /// ダイアログのタイトル（登録名入り）。
    title: String,
    /// 入力欄の初期値（カーソル項目の名前。無ければ空）。
    initial: String,
}

impl LaunchPlan {
    /// 起動前に何かダイアログを出すべきか（入力 `$I` と件数確認のどちらか）。
    fn needs_dialog(&self) -> bool {
        self.prompt.is_some() || self.needs_confirm()
    }

    /// 尋ねた入力を全起動へ配る。`per_item` でも尋ねるのは 1 回で、全起動が同じ値を使う。
    fn fill_input(&mut self, input: std::ffi::OsString) {
        for values in &mut self.values {
            values.input = Some(input.clone());
        }
    }

    /// 起こすプロセスの数。関門の判定と文言に使う。
    ///
    /// 数えるのが**起動回数**であって対象の件数でないのは、この関門が守るのが「N 個の
    /// プロセスが一斉に立ち上がる」事故だからである。`$MF`（1 プロセスへ N 引数）は件数が
    /// 伸びてもプロセスは 1 つで、事故の形が別——そちらへ関門を掛けるかは #1371 で
    /// 「趣旨が違うので別 Issue」と判断済みなので、ここでは 1 と数える。
    /// `E`（[`EditPlan::target_count`]）が件数を数えるのとは意図的に違う。
    ///
    /// [`EditPlan::target_count`]:
    ///     crate::presentation::windows::window_state::file_execute_controller::EditPlan
    fn launch_count(&self) -> usize {
        self.values.len()
    }

    /// 起動前に確認ダイアログを出すべきか。
    fn needs_confirm(&self) -> bool {
        self.confirm_from
            .is_some_and(|threshold| self.launch_count() >= threshold)
    }
}

/// 外部コマンドを起動できない理由（#867）。
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum UserCommandBlocked {
    /// 設定に外部コマンドが 1 件も登録されていない。
    NotConfigured,
    /// 登録はあるが、どれも `patterns`（#1358、カーソル行の名前）か `when`（#1736、選択項目の
    /// 全件）に一致しなかった。
    ///
    /// **[`NotConfigured`](Self::NotConfigured) へ畳まない。** 絞り込みを書いている利用者に
    /// 「登録されていません」と出すのは事実と違い、直しに行く先（登録を足すのか、`patterns` /
    /// `when` を直すのか）も変わる（`V` の `NoRuleMatched` と同じ理由）。
    NoneForTarget,
    /// `[keybindings]` が名指ししたエイリアスの登録がもう無い（#1344）。
    ///
    /// 起動後に設定ダイアログでその登録を消した／エイリアスを書き換えた場合に起こる。
    /// 黙って何もしないと「キーが効かなくなった」としか見えないので、理由を出す。
    UnknownAlias,
    /// 対象がローカルの実体ではない（クラウド／アーカイブ／疑似 FS／ごみ箱）。
    /// マクロを使わない登録（アプリを起動するだけ）はここで止めない。
    NotLocal,
    /// 使っているマクロの値が今の状態から取れない（1 ペイン表示で `$O` を使う等）。
    Missing(CommandMacro),
    /// 作業ディレクトリのマクロ（`$MF` / `$MO`）が複数の項目を指している（#2395）。
    /// 作業ディレクトリは 1 つしか受け取れない。
    MultiValuedWorkingDir(CommandMacro),
    /// `CreateProcessW` が失敗した（実行ファイルが無い・登録の打ち間違い）。
    LaunchFailed,
}

/// マクロへ差し込む値を**どこから**取るか（#1735）。
///
/// 呼び出し側は必ずどちらかを**明示する**（既定値を置かない）。次に右クリックメニューを足す人が
/// 「何を対象にするか」を決めないまま書けてしまうと、その場で取り違えが入る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacroTarget {
    /// アクティブペインの一覧（`Shift+X` のランチャー / 一覧の右クリック / エイリアス）。
    ActivePane,
    /// ツリーで右クリックしたノード（#1735）。
    ///
    /// 一覧のフォーカス行で埋めてはならない——ツリーはアクティブペインとは**別の場所**を
    /// 指しうるので、利用者が押したノードと無関係な対象で外部ツールが動く（#1103 / #1113 と
    /// 同型）。ノードは `PopupRequest` の `data` で運ぶので、メニューを開いている間に選択が
    /// 動いても押した行のままである。
    TreeNode(crate::domain::virtual_path::VirtualPath),
    /// タブバーで右クリックしたタブ（#1734）。
    ///
    /// アクティブタブで埋めてはならない——押したタブがアクティブとは限らず、そうすると
    /// 利用者が見ていない場所で外部ツールが動く（[`TreeNode`](Self::TreeNode) と同じ理由）。
    ///
    /// **ペイン番号も一緒に運ぶ。** タブは必ずどちらかのペインに属しており、`$O`（逆ペイン）の
    /// 「逆」はそのペインから見た側である。アクティブペインから数えると、非アクティブ側の
    /// タブを押したときに `$D` と `$O` が同じペインを指しうる。
    Tab {
        pane_index: usize,
        path: crate::domain::virtual_path::VirtualPath,
    },
}

pub struct UserCommandController;

impl UserCommandController {
    /// ランチャーのポップアップを開き、選ばれた登録を起動する（`Shift+X`）。
    ///
    /// ポップアップ（`popup_host`。自前ポップアップ #853 も `TrackPopupMenu` への降格も）は
    /// 同期（閉じるまで戻らない）なので、**閉じた後に**起動する
    /// （#825 のブレッドクラムフライアウトと同じ形）。
    ///
    /// **設定は 1 度だけ読み、選ばれた id は並べたときのスナップショットへ突き合わせる**
    /// （PR #1733 レビュー P2）。id は並び順 index を写しただけの動的帯
    /// （[`menu::USER_CMD_FIRST`]）なので、開いている隙に `config.toml` が並べ替わると、
    /// 読み直した側では**利用者が見てクリックした名前とは別の登録**を指す。index が有効な
    /// 範囲に収まっている限り範囲検査でも防げず、起動するのは任意の外部プロセスである。
    /// 運び先は [`PopupRequest`] の `data`——`WindowState` を借りていない値だけが載る枠で、
    /// まさにここで要るもの。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと（ポップアップのモーダルループを
    /// 回すため `WindowState` を引数に取らない, #1725。コマンドディスパッチは `&mut WindowState`
    /// を握ったまま呼ぶので、`AppMessage::ShowPopupMenu` で投函してから来る）。
    pub unsafe fn open_launcher(window: HWND) {
        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let config = Self::config(state);
                    let target_name = Self::active_pane_target_name(state);
                    let active_index = state.ui.pane_manager.active_pane_index();
                    let get_selected = || {
                        state.ui.pane_manager.panes[active_index]
                            .get_selected_file_items_with_metadata()
                    };
                    let target = MenuTarget::selection(target_name, &get_selected);
                    let entries = match Self::launcher_action(&config, &target) {
                        LauncherAction::Show(entries) => entries,
                        LauncherAction::Warn(reason) => {
                            Self::warn(state, reason);
                            return None;
                        }
                    };
                    let anchor = popup_host::active_list_anchor(state, window);
                    let builder = Self::build_launcher_menu(state, &entries)?;
                    Some(PopupRequest::new(builder, window, anchor).with_data(entries))
                },
                |state, cmd, entries| {
                    if let Some(entry) = entries.entry_for_command_id(cmd) {
                        Self::run_entry(state, entry, MacroTarget::ActivePane, window);
                    }
                    || {}
                },
            );
        }
    }

    /// ランチャーに並べる登録。並べるものが 1 件も無ければ理由を返す。
    ///
    /// 並びと id の対応は [`MenuEntries`] が持つ（絞り込んでから帯の上限を当て、id は残った
    /// 並びの位置にする理由はそちらの doc）。帯に載りきらなかった分は落とすが、**落としたことは
    /// ポップアップ側で明示する**（黙って消すと「全部出ている」と誤読される）。
    ///
    /// 設定を自分で読まず受け取るのは、**並べたのと同じスナップショットから id を解決する**
    /// ため（[`open_launcher`](Self::open_launcher) の doc を参照）。
    fn launcher_action(
        config: &crate::domain::config::AppConfig,
        target: &MenuTarget,
    ) -> LauncherAction {
        let runnable = config.user_commands();
        if runnable.is_empty() {
            return LauncherAction::Warn(UserCommandBlocked::NotConfigured);
        }

        let entries = MenuEntries::for_launcher(config, target);
        if entries.is_empty() {
            // 登録はあるのに 1 件も残らなかった＝どれも対象に一致しなかった（`patterns` / `when`）。
            // 「未登録」へ畳まない——直しに行く先（登録を足すのか、`patterns` を直すのか）が
            // 違うので、畳むと事実と違う案内になる（`V` の `NoRuleMatched` と同じ）。
            //
            // **`dropped` の有無で分岐しない。** 上限を絞り込みの後に当てるので、1 件も
            // 一致しなければ `dropped` も 0 である（以前はここが `items.is_empty() &&
            // dropped == 0` で、一致する登録が上限より後ろにあると「実行できる項目が無い
            // ポップアップ」を出していた, PR #1923 レビュー P3）。
            return LauncherAction::Warn(UserCommandBlocked::NoneForTarget);
        }
        LauncherAction::Show(entries)
    }

    /// 右クリックメニュー（#1440 / #1735）へ載せる登録。
    ///
    /// **並べた登録そのものを返すのが肝。** id を振るのも解決するのも [`MenuEntries`] の中で
    /// 完結するので、呼び出し側が「並べたのと同じ列で引く」ことを約束する必要が無い（以前は
    /// `Vec<(id, 表示名)>` を返し、選択時に**同じ `config`** を渡し直す約束事だった）。
    /// 選択の確定までこの値を `PopupRequest` の `data` で運ぶこと。
    ///
    /// 帯（[`menu::USER_CMD_CAPACITY`]）に載りきらない分は落ちる（id を振れないため。
    /// エイリアスの [`AliasProblem::OutOfBand`] と同じ境界）。**上限を当てるのは絞り込みの後**
    /// なので、`scope` にも `target_name` にも一致する登録が上限より後ろにあるという理由で
    /// 黙って消えることはない（PR #1923 レビュー P3）。
    ///
    /// `target` は押した対象（#1358 の `patterns` と #1736 の `when` の両方が見る）。対象が
    /// 決まらない場所（一覧の余白）では [`MenuTarget::none`] を渡すこと。
    ///
    /// [`AliasProblem::OutOfBand`]:
    ///     crate::presentation::command_registry::user_entries::AliasProblem::OutOfBand
    pub fn context_menu_entries(
        config: &crate::domain::config::AppConfig,
        scope: crate::domain::user_command::ContextMenuScope,
        target: &MenuTarget,
    ) -> MenuEntries {
        MenuEntries::for_context_menu(config, scope, target)
    }

    /// この登録を `target_name` の上で掲載するか（#1358）。
    ///
    /// `patterns` を書いていない登録は**常に載る**（#1358 以前の挙動）。書いてあれば
    /// [`NameMatcher`] で照合し、対象が決まらない場所（`None`）では載せない——「この拡張子の
    /// ときだけ出す」と書いた登録を、対象が無いところへ出す理由が無い。
    ///
    /// **読めないパターン（空白のみ）は絞り込みなしとして扱う。** ここで落とすと、打ち間違えた
    /// 瞬間に登録がどこからも消えて直す手掛かりが無くなる（掲載の可否だけを決める欄なので、
    /// `context_menus` の未知の綴りと同じ寛容さに揃える）。
    ///
    /// [`NameMatcher`]: crate::domain::name_matcher::NameMatcher
    fn matches_target(entry: &UserCommandConfig, target_name: Option<&str>) -> bool {
        use crate::domain::name_matcher::NameMatcher;

        let Some(patterns) = entry.patterns() else {
            return true;
        };
        let Some(matcher) = NameMatcher::parse(patterns) else {
            return true;
        };
        target_name.is_some_and(|name| matcher.matches(name, &name.to_lowercase()))
    }

    /// この登録を `target` の上で掲載するか（#1736、`when`）。[`matches_target`](Self::matches_target)
    /// （`patterns`）とは別欄で **AND**。
    ///
    /// `when` を書いていない登録・解析結果が空（`content:` 等しか書いていない）登録は
    /// **常に載る**（`patterns` と同じ寛容さ、#1446）。
    fn matches_condition(
        entry: &UserCommandConfig,
        target: &MenuTarget,
        selection: &OnceCell<Vec<(FileItem, String, MetadataKey)>>,
    ) -> bool {
        let Some(when) = entry.when() else {
            return true;
        };
        // メタデータ条件（#2578）は落とさず、一覧が走査済みの値で評価する。ここから走査は
        // 起こさない（メニューを開くたびに全件を読むことはしない）ので、未走査の項目は満たすと
        // 確かめられず不一致——その登録は掲載しない。
        let parsed = ItemCondition::parse_for_listing(when);
        if parsed.condition.is_empty() {
            return true;
        }
        let matcher = parsed.condition.matcher();
        match &target.condition {
            ConditionTarget::None => false,
            ConditionTarget::Selection(get_selected) => {
                let items = selection.get_or_init(|| {
                    get_selected()
                        .into_iter()
                        .map(|(item, metadata)| {
                            let lower = item.name.to_lowercase();
                            (item, lower, metadata)
                        })
                        .collect()
                });
                if items.is_empty() {
                    return false;
                }
                items.iter().all(|(item, lower, metadata)| {
                    matcher.matches_with_metadata(item, lower, metadata.value())
                })
            }
            ConditionTarget::Place { name } => {
                // size/日付/attr は実体を要求するので、実体を持たない「場所」を合成
                // `FileItem` で照合すると常に不一致になり掲載が黙って消える。
                if !parsed.condition.reads_only_name_and_kind() {
                    return false;
                }
                // 名前が取れない対象（ドライブルート等）に名前条件を掛けても判定できない。
                if name.is_none() && parsed.condition.name().is_some() {
                    return false;
                }
                let synthetic = Self::synthetic_place_item(name.as_deref().unwrap_or(""));
                let lower = synthetic.name.to_lowercase();
                matcher.matches(&synthetic, &lower)
            }
        }
    }

    /// `when` の場所照合のために合成する `FileItem`（#1736）。名前＋種類（フォルダー）以外は
    /// 実体を持たない——size 0・attributes 0・modified None で、`reads_only_name_and_kind`
    /// が真の条件でしか使わない。
    fn synthetic_place_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// 絞り込みの対象になるアクティブペインのカーソル行の表示名（#1358）。
    ///
    /// `..`（[`FileType::ParentDir`](crate::domain::FileType::ParentDir)）は対象にしない
    /// ——マクロの対象から落とすのと同じ理由で、`..` に合わせて登録を出し分けても意味が無い。
    fn active_pane_target_name(state: &WindowState) -> Option<String> {
        let index = state.ui.pane_manager.active_pane_index();
        let item = NavigationController::get_focused_item(state, index)?;
        (item.file_type != crate::domain::FileType::ParentDir).then_some(item.name)
    }

    /// ランチャーの項目を積む。表示位置は**アクティブペインの一覧の左上**にする（キーボード
    /// `Shift+X` やコマンドパレットからも開くので、マウスカーソル位置に出すと「別モニターの
    /// どこか」に開きうる。一覧の角なら常に画面内で、操作対象の近くになる）——そちらは
    /// [`popup_host::active_list_anchor`] が決める。
    fn build_launcher_menu(
        state: &WindowState,
        entries: &MenuEntries,
    ) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;

        let theme = &state.ui.theme_state.theme;
        let mut builder = MenuBuilder::new_popup()
            .ok()?
            .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
            .with_style(MenuPopupStyle::from_theme(theme));
        // **id は [`MenuEntries`] が振ったものをそのまま積む。** ここで積んだ順に振り直すと、
        // 解決側（`entry_for_command_id`）が見る並びと食い違う。
        let items = entries.items();
        let dropped = entries.dropped();
        for (id, name) in &items {
            builder = builder.add_item(*id, name);
        }
        if dropped > 0 {
            builder = builder
                .add_separator()
                // 無効項目の id は「何も選ばれなかった」と同じ 0 にする。
                .add_disabled_item(0, &crate::fl!("user-commands-truncated", count = dropped));
        }
        Some(builder)
    }

    /// エイリアスで名指しされた登録を起動する（#1344、`[keybindings]` からの経路）。
    ///
    /// **index ではなくエイリアスで受け取るのが肝**。実効束縛表は起動時に 1 度作って据え置く
    /// ため、そこへ並び順 index を焼き込むと、設定ダイアログで登録を並べ替えた瞬間に同じキーが
    /// 別のコマンドを起動する。ここでその時点の設定から引き直すことで並べ替えに追随する。
    ///
    /// 引き当ては [`user_entries::find_by_alias`] を通す——パレットに出ないエイリアス
    /// （内蔵と衝突・語形不正）がキーからだけ効く、という食い違いを作らないため。
    ///
    /// [`user_entries::find_by_alias`]: crate::presentation::command_registry::user_entries::find_by_alias
    pub fn run_by_alias(state: &mut WindowState, alias: &str, window: HWND) {
        match Self::entry_for_alias(state, alias) {
            Some(entry) => Self::run_entry(state, entry, MacroTarget::ActivePane, window),
            None => Self::warn(state, UserCommandBlocked::UnknownAlias),
        }
    }

    /// エイリアスが指す登録。プロセスは起動しない（[`run_by_alias`] の判定部分）。
    ///
    /// **設定は 1 度しか読まない。** エイリアス → index と index → 登録を別々の読み込みで
    /// 行うと、その隙に config が差し替わったときに同じ index の別登録を起動しうる
    /// （PR #1534 レビュー P2）。窓は狭いが、起動するのは任意の外部プロセスなので、
    /// 「エイリアスで指した登録そのもの」を 1 つのスナップショットから取り切る。
    ///
    /// [`run_by_alias`]: Self::run_by_alias
    fn entry_for_alias(state: &WindowState, alias: &str) -> Option<UserCommandConfig> {
        use crate::presentation::command_registry::user_entries;

        let config = Self::config(state);
        let found = user_entries::find_by_alias(&config, alias)?;
        config
            .user_commands()
            .get(found.index)
            .map(|entry| (*entry).clone())
    }

    /// 引き当て済みの登録 1 件を、`target` から作った値で起動する。**どの登録を起動するかは
    /// ここから先で引き直さない**——呼び出し側が既に確定させている。
    ///
    /// 設定そのものは `run_action` が 1 度だけ読む（件数の関門の閾値、#1345）。引き直さないと
    /// 言えるのは**登録の同一性**についてで、そこが崩れると利用者が見てクリックした名前とは
    /// 別の外部プロセスが起動する（PR #1733 レビュー P2）。閾値は登録の同一性と無関係な安全
    /// 設定なので、読む世代がずれても指す先は変わらない。
    ///
    /// `target` に既定値を置かないのは、**どの対象で動かすかを入口ごとに決めさせる**ため
    /// （#1735）。省略できると、次に足す右クリックメニューが黙ってアクティブペイン基準で
    /// 動き、押した場所と違う対象で外部ツールが走る。
    pub fn run_entry(
        state: &mut WindowState,
        entry: UserCommandConfig,
        target: MacroTarget,
        window: HWND,
    ) {
        // 内蔵コマンドの列（#1536）を持つ登録は外部プロセスを起こさない。マクロも対象
        // （`target`）も使わず、各ステップは内蔵コマンドとして今のフォーカスと選択に効く。
        if !entry.steps().is_empty() {
            super::CommandSequenceController::start(state, &entry, window);
            return;
        }
        match Self::run_action(state, entry, &target) {
            RunAction::Launch(plan) => {
                // 確認が要るなら**投函してから**訊く（#1957。`E` の `handle_edit_file` と
                // 同じ作法）。ここは `&mut WindowState` を握った文脈で、`MessageBoxW` は
                // OS の中で投函済みの `AppMessage` を同じスレッドの `wnd_proc` へ配送する。
                // 訊かない登録（＝ほとんど全部）はそのまま起動するので、投函を挟むのは
                // 実際に尋ねるときだけである。
                if plan.needs_dialog() {
                    use crate::presentation::windows::main_window::app_message::{
                        AppMessage, ModalDialogKind, post_app_message,
                    };
                    post_app_message(
                        window,
                        AppMessage::ShowModalDialog(ModalDialogKind::UserCommandPrompt { plan }),
                    );
                    return;
                }
                if let Some(reason) = Self::run_plan(&plan) {
                    Self::warn(state, reason);
                }
            }
            RunAction::Warn(reason) => Self::warn(state, reason),
        }
    }

    /// 入力（`$I`, #1537）と件数確認（#1345）を、この順に訊いてから起動する
    /// （[`ModalDialogKind::UserCommandPrompt`] の配送先）。
    ///
    /// 入力を先に訊くのは、キャンセルされたときに件数確認まで進ませないため。入力は
    /// `per_item` でも 1 回だけで、全起動へ同じ値を配る。
    ///
    /// 借用は 2 区間（`E` の `confirm_bulk_edit_and_run` と同じ形）。起動そのものは
    /// `WindowState` を要らないので、閉じた後に取り直すのは失敗の通知だけである。
    /// 尋ねるかどうかは [`LaunchPlan`] が運んでいるので、ここに判断は残っていない。
    ///
    /// [`ModalDialogKind::UserCommandPrompt`]:
    ///     crate::presentation::windows::main_window::app_message::ModalDialogKind::UserCommandPrompt
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub unsafe fn prompt_and_run(window: HWND, mut plan: LaunchPlan) {
        // --- 1. 開く前 ---
        let Some((dialog_service, font, history_manager, registered_folder_manager)) =
            (unsafe { popup_host::state_of(window) }).map(|state| {
                (
                    state.services.dialog_service.clone(),
                    state.ui.theme_state.ui_font.unwrap_or_default(),
                    state.services.history_manager.clone(),
                    state.services.registered_folder_manager.clone(),
                )
            })
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        if let Some(prompt) = &plan.prompt {
            match dialog_service.show_input_dialog(
                window,
                &prompt.title,
                &prompt.initial,
                Vec::new(),
                font,
                history_manager,
                registered_folder_manager,
            ) {
                Ok(Some(text)) => plan.fill_input(std::ffi::OsString::from(text)),
                // キャンセル。トーストも出さず、件数確認へも進まない。
                Ok(None) => return,
                Err(error) => {
                    log::warn!("ユーザーコマンドの入力ダイアログに失敗: {error}");
                    return;
                }
            }
        }
        if plan.needs_confirm() {
            let title = crate::fl!("confirm-user-command-many-title");
            let message = crate::fl!(
                "confirm-user-command-many-message",
                count = plan.launch_count()
            );
            if !dialog_service.show_confirm_dialog(Some(window), &title, &message) {
                return;
            }
        }
        // --- 3. 閉じた後 ---
        // 起動は `WindowState` を要らないので借用を取り直す前に済ませ、取り直すのは
        // 通知だけにする。
        let reason = Self::run_plan(&plan);
        if let Some(reason) = reason
            && let Some(state) = unsafe { popup_host::state_of(window) }
        {
            Self::warn(state, reason);
        }
    }

    /// 計画どおりに順に起動する。**最初の失敗**だけを返す（全部成功なら `None`）。
    ///
    /// # 途中で失敗しても残りは続ける
    ///
    /// 1 件が起動できなかったからといって、残りを起こさない理由にはならない——利用者が
    /// 求めたのは「この並びに対して実行すること」で、諦める判断はこちらのものではない
    /// （`E` の `run_edit_plan` と同じ）。返すのを最初の 1 件に絞るのは、トーストが 1 本しか
    /// 出ないためである（N 件ぶん積むと画面が埋まり、最初の理由が読めなくなる）。
    ///
    /// # 「直列」は起動の順序であって完了待ちではない
    ///
    /// [`run_user_command`] は起動したら戻る（終了を待たない）。待つと UI スレッドが
    /// 外部ツールの実行時間ぶん止まるので、ここでは**マーク順に起こす**ことだけを保証する。
    /// 前の完了を待って次を起こす形は #1536（内蔵コマンドの列挙）の領分で、ジョブ完了イベント
    /// を列の駆動に使えるようにしてから決める。
    ///
    /// [`run_user_command`]: crate::infrastructure::user_command_launch::run_user_command
    fn run_plan(plan: &LaunchPlan) -> Option<UserCommandBlocked> {
        Self::first_failure(plan.values.iter().map(|values| {
            crate::infrastructure::user_command_launch::run_user_command(
                plan.entry.program().unwrap_or_default(),
                plan.entry.args(),
                plan.entry.working_dir(),
                values,
            )
        }))
    }

    /// 起動結果の並びから、**最初の失敗**だけを取り出す（全部成功なら `None`）。
    ///
    /// [`run_plan`](Self::run_plan) から切り出してあるのは、この規則が**プロセスを起こさずに
    /// 検証できる唯一の部分**だから。中に埋めたままだと「途中で止めない」も「最初のを返す」も
    /// 実機でしか確かめられず、後から `?` を挟んでも誰も気付かない。
    ///
    /// **並びは最後まで消費する。** `filter_map(Result::err).next()` のように書くと、遅延
    /// イテレーターが最初の失敗で止まり、**残りの起動が走らなくなる**——戻り値は同じなので
    /// 型でも目視でも差が出ない。ここが `for` なのはそのためである。
    fn first_failure(
        results: impl Iterator<Item = Result<(), UserCommandError>>,
    ) -> Option<UserCommandBlocked> {
        let mut first = None;
        for result in results {
            if let Err(error) = result {
                first.get_or_insert(match error {
                    UserCommandError::Missing(command_macro) => {
                        UserCommandBlocked::Missing(command_macro)
                    }
                    UserCommandError::MultiValuedWorkingDir(command_macro) => {
                        UserCommandBlocked::MultiValuedWorkingDir(command_macro)
                    }
                    UserCommandError::LaunchFailed => UserCommandBlocked::LaunchFailed,
                });
            }
        }
        first
    }

    /// 起動の判定本体。プロセスは起動せず、何をすべきかだけを返す。
    ///
    /// 登録は**引数で受け取る**（設定を読み直さない）。ここで index から引き直すと、
    /// 呼び出し側が確定させたのとは別の登録を判定・起動しうる。
    fn run_action(
        state: &WindowState,
        entry: UserCommandConfig,
        target: &MacroTarget,
    ) -> RunAction {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let values = Self::macro_values(state, pane_index, target);

        // 可否は「**実際に使っているマクロ**へ差し込む値があるか」で決める（PR #1286
        // レビュー P2）。アクティブペインがローカルかどうかで一括に決めると、`$O` しか
        // 使わない登録が「アクティブはクラウド・逆ペインはローカル」で拒否される——値は
        // 揃っているのに実行できない。マクロを使わない登録（アプリを起動するだけ・作業
        // ディレクトリを固定パスで書いた登録を含む）はどこを開いていても動く。
        let used: Vec<_> = [Some(entry.args()), entry.working_dir()]
            .into_iter()
            .flatten()
            .flat_map(|template| {
                crate::domain::user_command::macros_used(
                    &crate::domain::user_command::parse_template(template),
                )
            })
            .collect();

        // 可否は**割る前の値**で見る。割った後の要素はどれも 1 件なので結論は同じだが、
        // チェックが空のときに「割った結果が 0 要素＝起動 0 回で成功」へ静かに落ちるのを
        // 防ぐ（`$MF` の値が無いことは `Missing` であって、何もしない状態ではない）。
        //
        // `$I` は尋ねる前は値が無いので、ここで見ると登録が常に止まる。尋ねた後の値の有無
        // （空入力）は、組み立て側の `has_value` が同じ判断で拒否する。
        let missing: Vec<CommandMacro> = used
            .iter()
            .copied()
            .filter(|&m| !m.is_prompted() && !values.has_value(m))
            .collect();
        if let Some(&first) = missing.first() {
            // 理由は利用者が次に取れる行動で選ぶ。足りないマクロの**側**がローカルの実体を
            // まったく開いていないなら「ローカルのみ」（場所を移せば解決する）、開いているのに
            // 値が無いならどのマクロが埋まらなかったか（選択やペイン構成の問題）を示す。
            //
            // 側はマクロごとに見る（#2396）。起点全体で一括に見ると、アクティブがクラウド・
            // 逆ペインがローカルのとき `$OF` の値欠け（逆ペインのカーソルが `..`）まで
            // 「ローカルのみ」になり、利用者は原因にたどり着けない。
            //
            // 足りないマクロを**全部**見てから決めるのは、どこに書いたかで理由が変わらない
            // ようにするため。`used` は引数→作業ディレクトリの順に連結しているので、先頭だけで
            // 決めると引数 `$OF`・作業ディレクトリ `$D` と、その逆とで別のトーストになる。
            // 場所を移さない限り解決しない側が 1 つでもあれば、そちらを先に伝える。
            return RunAction::Warn(
                if missing
                    .iter()
                    .all(|&m| Self::is_local_for(state, pane_index, target, m))
                {
                    UserCommandBlocked::Missing(first)
                } else {
                    UserCommandBlocked::NotLocal
                },
            );
        }

        // `per_item` を書いた登録は、チェック項目 1 件ごとに 1 回ずつ起こす（#1345）。
        //
        // **反復するのは項目に紐づくマクロを使っている登録だけ**である。`$D` しか使わない
        // 登録を N 回起こしても、どの起動もその項目と無関係で、同じ引数のプロセスが N 個
        // 並ぶだけになる（外部ツール側は成功するので、事故に見えない形で事故になる）。
        // 「実際に使っているマクロで判断する」のは、すぐ上の可否判定（PR #1286 レビュー
        // P2）と同じ規則の適用である。
        //
        // `$I` の初期値は**割る前**に取る。割った後の各要素の `focused` はチェック項目の
        // 1 件ずつに置き換わるので、そこから取るとカーソル行ではなく 1 件目のチェック項目の
        // 名前が出る（自己レビュー medium）。
        let prompt_initial = Self::prompt_initial(&values);
        let values = if entry.per_item() && used.iter().any(|m| m.is_per_item()) {
            values.per_marked_item()
        } else {
            vec![values]
        };
        // 割った結果が空なら**起動しない**（0 回起こして成功、にはしない）。
        //
        // すぐ上の可否判定は「実際に使っているマクロ」しか見ないので、`$F` / `$N` だけを
        // 使う登録では `focused` があれば通り、`marked` が空でもここまで来られる。通すと
        // `run_plan` が 0 回ループして**トーストも出ず完全に無反応**になる——「キーが
        // 効かない」のか「そういう仕様」なのか利用者に区別が付かない、このモジュールが
        // 一貫して避けている形そのものである。
        //
        // **実 UI からは今のところ到達しない**（`ItemListController` のチェックの入口
        // ——`on_checkbox_click` / `on_toggle_check` / `on_toggle_check_all` / パターンマーク
        // ——はどれも `is_protected` で `..` を外すので、「チェックが `..` だけ」を作れない）。
        // それでも置くのは、その不変条件が `itemviews` 側にあり、ここが寄りかかってよい理由が
        // 無いからである。壁を外すと症状は「無反応」＝原因が最も読めない形になる。
        if values.is_empty() {
            return RunAction::Warn(UserCommandBlocked::Missing(CommandMacro::Marked));
        }

        // 作業ディレクトリへ複数の値を差し込む登録は起こさない（#2395）。空白で連結した
        // 存在しないパスになる。
        //
        // 判定は**割った後**の各回で行う。`per_item` の各回では `$MF` が 1 件を指すので
        // 正当な 1 つのパスになる（割る前に見ると、その登録まで止まる）。入力（`$I`）や件数の
        // 確認より前に止めるのは、訊いた後で結局起動しないのを避けるため。
        if let Some(command_macro) = values.iter().find_map(|values| {
            crate::infrastructure::user_command_launch::working_dir_conflict(
                entry.working_dir(),
                values,
            )
        }) {
            return RunAction::Warn(UserCommandBlocked::MultiValuedWorkingDir(command_macro));
        }

        // 閾値はここで読んで計画に載せる。起動側で読み直すと、判定と関門が別々の世代の
        // 設定を見うる（#1490 の `EditPlan::confirm_from` と同じ）。設定を読むのがこの 1 回
        // ぶん増えるが、`run_action` は打鍵ごとではなく**実行を確定させたとき**にしか
        // 来ないので、`config` の doc が言う「安い門を通したあと」に当たる。
        let confirm_from = match Self::config(state).user_command_confirm_threshold() {
            0 => None,
            threshold => Some(threshold),
        };
        let prompt = used.iter().any(|m| m.is_prompted()).then(|| InputPrompt {
            title: crate::fl!(
                "user-command-input-title",
                name = entry.display_name().unwrap_or_default()
            ),
            initial: prompt_initial,
        });
        RunAction::Launch(Box::new(LaunchPlan {
            entry,
            values,
            confirm_from,
            prompt,
        }))
    }

    /// `$I` の入力欄の初期値（#1537）。カーソル項目の名前（`$N` と同じ導出）で、無ければ空。
    ///
    /// 入力欄は `String` しか受け取らないので、**`String` で表せない名前（未対サロゲート入り）
    /// なら空にする**。`to_string_lossy` で埋めると U+FFFD 入りの存在しない名前が初期値になり、
    /// そのまま OK すると外部ツールへ別の名前が渡る。
    fn prompt_initial(values: &MacroValues) -> String {
        values
            .focused_name
            .clone()
            .or_else(|| {
                values
                    .focused
                    .as_deref()
                    .and_then(std::path::Path::file_name)
                    .map(std::ffi::OsStr::to_os_string)
            })
            .and_then(|name| name.into_string().ok())
            .unwrap_or_default()
    }

    /// `target` からマクロへ差し込める値を集める。
    fn macro_values(state: &WindowState, pane_index: usize, target: &MacroTarget) -> MacroValues {
        match target {
            MacroTarget::ActivePane => Self::pane_macro_values(state, pane_index),
            MacroTarget::TreeNode(vpath) => Self::place_macro_values(state, pane_index, vpath),
            MacroTarget::Tab { pane_index, path } => {
                Self::place_macro_values(state, *pane_index, path)
            }
        }
    }

    /// **場所そのもの**を指す対象から作る値——ツリーで右クリックしたノード（#1735）と、
    /// タブバーで右クリックしたタブ（#1734）。
    ///
    /// # 対象は「項目」であると同時に「場所」である
    ///
    /// 一覧では `$F`（カーソル項目）と `$D`（カレントフォルダー）が別物だが、ツリーのノードも
    /// タブも**それ自体が場所**で、中身を覗いている容れ物が別にあるわけではない。したがって
    /// `$F` も `$D` も押した対象にする。`$D` を親フォルダーにすると、利用者が押していない
    /// フォルダーが対象になり、まさに #1103 / #1113 の「別の対象で動く」になる。
    ///
    /// **タブが持つ一覧の選択（カーソル行・チェック）は使わない。** 非アクティブなタブの一覧は
    /// 生きているので `$F` / `$MF` をそこから埋めることは技術的には可能だが、右クリックした
    /// 瞬間に利用者へ見えていない選択で外部プロセスが動く——同じ穴を向きだけ変えて開けること
    /// になる。タブは場所として扱う。
    ///
    /// `$MF` は対象 1 件。ツリーにもタブにも複数チェックは無いので、一覧側の「未チェックなら
    /// カーソル行 1 件へ落とす」規則をそのまま当てはめる（値なしにすると `$MF` を書いた登録
    /// だけがここで黙って動かない）。
    ///
    /// `$O` は一覧側と同じ導出（逆ペインのカレント）。「逆」の基準になるペインは呼び出し側が
    /// 決める——ツリーはどちらのペインのものでもないのでアクティブペインから、タブは自分が
    /// 属するペインから数える。
    fn place_macro_values(
        state: &WindowState,
        pane_index: usize,
        vpath: &crate::domain::virtual_path::VirtualPath,
    ) -> MacroValues {
        let node = Self::local_node_path(vpath);
        let (other_focused, other_marked) = Self::other_pane_items(state, pane_index);
        MacroValues {
            focused: node.clone(),
            current_dir: node.clone(),
            focused_name: node.as_deref().and_then(Self::node_name),
            marked: node.into_iter().collect(),
            other_pane: Self::other_pane_dir(state, pane_index),
            other_focused,
            other_marked,
            input: None,
            app_dir: Self::app_dir(),
        }
    }

    /// ツリーノードの `$N`（名前）。
    ///
    /// **`file_name()` だけでは足りない**（PR #1740 レビュー P2）。ツリーはドライブルート
    /// （`C:\`）やネットワーク共有のルート（`\\server\share`）を**選べるノードとして持つ**が、
    /// これらの `Path::file_name()` は `None` である。一覧では対象が必ず listing の中の項目
    /// なのでこの穴に落ちず、#867 の「ドライブ直下は名前なし」はそのままでよかった。
    /// 落ちたままにすると、`$N` を使う登録がドライブノードでだけ「値が取れない」で止まる
    /// ——ローカルの実体はあり `$F` / `$D` は埋まっているので、利用者からは理由が見えない。
    ///
    /// 名前が取れないときは**接頭辞**（`Component::Prefix`）を使う。`C:\` なら `C:`、
    /// UNC 共有なら `\\server\share` で、どちらもその根を OS がそう書く形そのもの。
    fn node_name(path: &std::path::Path) -> Option<std::ffi::OsString> {
        use std::path::Component;

        if let Some(name) = path.file_name() {
            return Some(name.to_os_string());
        }
        match path.components().next() {
            Some(Component::Prefix(prefix)) => Some(prefix.as_os_str().to_os_string()),
            _ => None,
        }
    }

    /// ツリーノードを外部プロセスへ渡せる OS の絶対パスとして取る。取れなければ `None`
    /// （＝そのノードでは `$F` / `$N` / `$D` / `$MF` に値が無い, #1735）。
    ///
    /// **判定は 1 つ**——「`VirtualPath::Physical` の絶対パスか」。外部プロセスへ渡せるのは OS の
    /// ファイルシステムパスだけで、それ以外は渡した先で別の場所として解釈されるためである。
    /// これで落ちるものを並べておく。
    ///
    /// - 疑似ルート（セクション見出し `pinned://` / `drives://` / `cloud://`、クラウドの合成
    ///   ルート `onedrive-root://` 等）。`Physical` に載るが `スキーム://` の形なので絶対パスに
    ///   ならない。ツリーの他の入口（タイムスタンプ変更 #1527 / 属性変更 #1620）は
    ///   `is_pseudo_root_vpath` を使うが、ここでそれを併記しても**外しても緑のまま**だった
    ///   （実測）ので置かない。落とす集合は、このモジュールの表テスト
    ///   `a_tree_node_without_a_local_path_supplies_no_values` が名指しで押さえる。
    /// - クラウド（`GoogleDrive` / SFTP 等）・アーカイブ内（`Archive`）・ごみ箱（`Shell`）。
    ///   `Physical` ですらない。
    fn local_node_path(
        vpath: &crate::domain::virtual_path::VirtualPath,
    ) -> Option<std::path::PathBuf> {
        use crate::domain::virtual_path::VirtualPath;

        match vpath {
            VirtualPath::Physical(path) if path.is_absolute() => Some(path.clone()),
            _ => None,
        }
    }

    /// 逆ペインのカレントフォルダー（`$O`）。2 ペイン表示で、そちらがローカルの実体フォルダーの
    /// ときだけ値になる。一覧起点とツリー起点が**同じ導出**を使うための 1 か所。
    fn other_pane_dir(state: &WindowState, pane_index: usize) -> Option<std::path::PathBuf> {
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let panes = &state.ui.pane_manager.panes;
        Self::other_pane_index(state, pane_index)
            .filter(|&other| FileOperationController::local_physical_dest_ok(state, other))
            .and_then(|other| {
                panes
                    .get(other)
                    .map(|pane| pane.get_current_path().fs_boundary_path())
            })
    }

    /// 逆ペインの番号。2 ペイン表示のときだけ（`$O` 系すべての「逆」の導出元）。
    fn other_pane_index(state: &WindowState, pane_index: usize) -> Option<usize> {
        (state.ui.pane_manager.panes.len() > 1).then(|| usize::from(pane_index == 0))
    }

    /// 逆ペインのカーソル項目（`$OF` / `$OC` / `$OX`）とチェック項目（`$MO`）。
    ///
    /// `$O` が `dest_ok`（フォルダー）で、`$OF` / `$MO` が `source_ok`（項目）なのは、
    /// アクティブ側の `$D` / `$F` と同じ使い分け。`..` は落とし、チェックが無ければ
    /// カーソル項目へ落ちる規則もアクティブ側と同じ関数（`get_selected_paths`）に従う。
    fn other_pane_items(
        state: &WindowState,
        pane_index: usize,
    ) -> (Option<std::path::PathBuf>, Vec<std::path::PathBuf>) {
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let Some(other) = Self::other_pane_index(state, pane_index)
            .filter(|&other| FileOperationController::local_physical_source_ok(state, other))
        else {
            return (None, Vec::new());
        };
        let focused = NavigationController::get_focused_item(state, other)
            .filter(|item| item.file_type != crate::domain::FileType::ParentDir)
            .map(|item| item.path);
        let marked = state
            .ui
            .pane_manager
            .panes
            .get(other)
            .map(|pane| pane.get_selected_paths())
            .unwrap_or_default();
        (focused, marked)
    }

    /// NextFiler の実行ファイルのフォルダー（`$~`）。
    fn app_dir() -> Option<std::path::PathBuf> {
        std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
    }

    /// アクティブペインの一覧から作る値。
    fn pane_macro_values(state: &WindowState, pane_index: usize) -> MacroValues {
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let source_ok = FileOperationController::local_physical_source_ok(state, pane_index);
        let dest_ok = FileOperationController::local_physical_dest_ok(state, pane_index);
        let panes = &state.ui.pane_manager.panes;
        let (other_focused, other_marked) = Self::other_pane_items(state, pane_index);

        // `..` は落とす（path が親フォルダー自身なので、通すと親を対象に動く）。
        let focused = source_ok
            .then(|| NavigationController::get_focused_item(state, pane_index))
            .flatten()
            .filter(|item| item.file_type != crate::domain::FileType::ParentDir)
            .map(|item| item.path);

        let marked = if source_ok {
            panes
                .get(pane_index)
                .map(|pane| pane.get_selected_paths())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let current_dir = dest_ok
            .then(|| {
                panes
                    .get(pane_index)
                    .map(|pane| pane.get_current_path().fs_boundary_path())
            })
            .flatten();

        MacroValues {
            focused,
            current_dir,
            marked,
            // 一覧の項目は必ず名前を持つ（listing の中身なので `file_name()` が取れる）ため、
            // `$N` はパスから導かせる。名前を明示するのはツリー起点だけ（#1735）。
            focused_name: None,
            // 逆ペインは 2 ペイン表示のときだけ。こちらもローカルの実体フォルダーに限る。
            other_pane: Self::other_pane_dir(state, pane_index),
            other_focused,
            other_marked,
            input: None,
            app_dir: Self::app_dir(),
        }
    }

    /// `command_macro` が値を取る**側**が、マクロへ渡せるローカルの実体を開いているか
    /// （偽なら値欠けの理由は「ローカル限定」, #2396）。
    ///
    /// - 起点側（`$F` / `$N` / `$D` / `$MF`）は起点そのものを見る。一覧起点でカーソル側と
    ///   カレント側の両方を見るのは、検索結果（`search://`）ではカレントが実体を持たない一方で
    ///   項目は実ローカルファイルであり、逆に `..` しかない空フォルダーでは項目が無くても
    ///   カレントは渡せるため。片方だけで判定すると、そのどちらかで「ローカルなのに使えない」に
    ///   なる。ツリー／タブ起点はノード 1 つが項目でも場所でもあるので、見るのはそのノードだけ
    ///   （#1735）。
    /// - 逆ペイン側（`$O` 系・`$MO`）は逆ペインを見る。「逆」の基準は値の導出
    ///   （[`macro_values`](Self::macro_values)）と同じで、タブ起点では押したタブのペインから
    ///   数える。1 ペイン表示で逆ペインが無いのは場所ではなくペイン構成の問題なので真を返す
    ///   （＝どのマクロが埋まらなかったかを示す）。値は `$O` が `dest_ok`・`$OF` / `$MO` が
    ///   `source_ok` から来るが、判定はアクティブ側の `$D` / `$F` と同じく両者の OR で見る
    ///   （逆ペインが検索結果なら `$O` の値欠けは `Missing($O)`——その場所自体は実ローカル
    ///   ファイルを並べている）。
    /// - `$I` / `$~` は場所に依らないので真。
    ///
    /// 新しいマクロを足したときにここで側を決めさせるため、`match` に既定の腕を置かない。
    fn is_local_for(
        state: &WindowState,
        pane_index: usize,
        target: &MacroTarget,
        command_macro: CommandMacro,
    ) -> bool {
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let pane_is_local = |index: usize| {
            FileOperationController::local_physical_source_ok(state, index)
                || FileOperationController::local_physical_dest_ok(state, index)
        };
        match command_macro {
            CommandMacro::FullPath
            | CommandMacro::Name
            | CommandMacro::Dir
            | CommandMacro::Marked => match target {
                MacroTarget::ActivePane => pane_is_local(pane_index),
                MacroTarget::TreeNode(vpath) | MacroTarget::Tab { path: vpath, .. } => {
                    Self::local_node_path(vpath).is_some()
                }
            },
            CommandMacro::OtherPane
            | CommandMacro::OtherFullPath
            | CommandMacro::OtherName
            | CommandMacro::OtherStem
            | CommandMacro::OtherMarked => {
                let base = match target {
                    MacroTarget::Tab { pane_index, .. } => *pane_index,
                    MacroTarget::ActivePane | MacroTarget::TreeNode(_) => pane_index,
                };
                Self::other_pane_index(state, base).is_none_or(pane_is_local)
            }
            CommandMacro::Input | CommandMacro::AppDir => true,
        }
    }

    /// その時点の設定。**キャッシュを持たない**（`config.toml` の読み込みと TOML 解析が走る）
    /// ので、打鍵ごとに呼ぶ経路からは語形などの安い門を通したあとで呼ぶこと（#1538）。
    pub(crate) fn config(state: &WindowState) -> crate::domain::config::AppConfig {
        state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
    }

    /// 起動しなかった理由をトーストで知らせる。
    ///
    /// 文言に「設定 > ユーザーコマンド」のような**誘導先は入れない**——トーストの幅は固定で、
    /// 超えた分は省略記号に落ちる（#855 で実測）。登録場所は設定ダイアログを開けば見える。
    fn warn(state: &mut WindowState, reason: UserCommandBlocked) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let message = match reason {
            UserCommandBlocked::NotConfigured => crate::fl!("toast-user-command-not-configured"),
            UserCommandBlocked::NoneForTarget => {
                crate::fl!("toast-user-command-none-for-target")
            }
            UserCommandBlocked::UnknownAlias => crate::fl!("toast-user-command-unknown-alias"),
            UserCommandBlocked::NotLocal => crate::fl!("toast-user-command-local-only"),
            UserCommandBlocked::Missing(command_macro) => crate::fl!(
                "toast-user-command-missing-value",
                macro_name = command_macro.spelling()
            ),
            UserCommandBlocked::MultiValuedWorkingDir(command_macro) => crate::fl!(
                "toast-user-command-multi-valued-workdir",
                macro_name = command_macro.spelling()
            ),
            UserCommandBlocked::LaunchFailed => crate::fl!("toast-user-command-failed"),
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{AppConfig, ConfigStore};
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// 固定の `AppConfig` を返す `ConfigStore`。登録内容だけを差し替えるために使う。
    struct FixedConfigStore(AppConfig);

    impl ConfigStore for FixedConfigStore {
        fn load(&self) -> AppConfig {
            self.0.clone()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// 1 回目と 2 回目以降で違う `AppConfig` を返す `ConfigStore`。
    ///
    /// 「設定を読み直しているか」を機械的に検出するために使う（PR #1534 レビュー P2）。
    /// 読み直していれば、1 回目に決めた index が 2 回目の設定では別の登録を指す。
    struct SwappingConfigStore {
        first: AppConfig,
        rest: AppConfig,
        loads: std::sync::atomic::AtomicUsize,
    }

    impl ConfigStore for SwappingConfigStore {
        fn load(&self) -> AppConfig {
            if self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                self.first.clone()
            } else {
                self.rest.clone()
            }
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    fn entry(name: &str, program: &str, args: &str) -> UserCommandConfig {
        UserCommandConfig {
            name: Some(name.to_string()),
            alias: None,
            program: Some(program.to_string()),
            args: (!args.is_empty()).then(|| args.to_string()),
            working_dir: None,
            patterns: None,
            when: None,
            context_menus: None,
            per_item: None,
            steps: None,
        }
    }

    /// `when` を指定した登録 1 件（#1736）。
    fn conditioned(name: &str, when: &str) -> UserCommandConfig {
        UserCommandConfig {
            when: Some(when.to_string()),
            ..entry(name, "tool.exe", "")
        }
    }

    /// 選択集合を取らない、`patterns`（#1358）だけの絞り込みを見るテスト向けの
    /// [`MenuTarget`]。`when` を持つ登録が無いことを前提に、取得クロージャは呼ばれない。
    fn named(name: Option<&str>) -> MenuTarget<'static> {
        fn no_selection() -> Vec<(FileItem, MetadataKey)> {
            panic!("`when` を持たない候補しかないので選択集合は取られないはず");
        }
        MenuTarget::selection(name.map(str::to_string), &no_selection)
    }

    fn set_user_commands(state: &mut WindowState, entries: Vec<UserCommandConfig>) {
        let config = AppConfig {
            user_commands: Some(entries),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
    }

    fn local_state() -> WindowState {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        create_test_state_with_fs(fs)
    }

    /// index が指す登録で起動判定を行う（実行経路と同じ 2 段）。
    ///
    /// 本体（`run_action`）は登録そのものを受け取る形になった（PR #1534 レビュー P2）。
    /// 設定を読み直さないので、呼び出し側が確定させた登録が必ずそのまま判定される。
    fn action_at(state: &WindowState, index: usize) -> Option<RunAction> {
        action_at_for(state, index, &MacroTarget::ActivePane)
    }

    /// 対象を指定して起動判定を行う（ツリー起点, #1735）。
    fn action_at_for(state: &WindowState, index: usize, target: &MacroTarget) -> Option<RunAction> {
        let config = UserCommandController::config(state);
        config
            .user_commands()
            .get(index)
            .map(|entry| UserCommandController::run_action(state, (*entry).clone(), target))
    }

    /// その state が今返す設定（ランチャーの掲載判定に渡す）。
    fn cfg(state: &WindowState) -> AppConfig {
        UserCommandController::config(state)
    }

    fn focus_item(state: &mut WindowState, item: crate::domain::FileItem) {
        let mock = crate::tests::mocks::MockListView::new();
        mock.model_items.lock().unwrap().push(item);
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    }

    fn file_item(name: &str) -> crate::domain::FileItem {
        crate::presentation::windows::window_state::pane_test_support::mk_item(name)
    }

    /// 一覧に `names` を並べ、**全部にチェックを付ける**（`$MF` の対象を作る, #1345）。
    ///
    /// フォーカスは先頭行に置く。`get_selected_file_items` はチェック集合が空のときだけ
    /// フォーカス行へ落ちるので、ここではチェック集合のほうが効く。
    fn check_items(state: &mut WindowState, names: &[&str]) {
        let mock = crate::tests::mocks::MockListView::new();
        for name in names {
            mock.model_items.lock().unwrap().push(file_item(name));
        }
        *mock.item_count.lock().unwrap() = names.len() as i32;
        *mock.checked_indices.lock().unwrap() = (0..names.len() as i32).collect();
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    }

    /// [`file_item`] が作る項目のパス（`C:\\<name>`）。期待値をここから作る。
    fn item_path(name: &str) -> PathBuf {
        file_item(name).path
    }

    /// `per_item` を書いた登録 1 件。
    fn per_item_entry(name: &str, args: &str) -> UserCommandConfig {
        UserCommandConfig {
            per_item: Some(true),
            ..entry(name, "tool.exe", args)
        }
    }

    /// 起動判定が返した計画の値の並びを、`$F` のパスの並びとして取り出す。
    fn launch_paths(action: Option<RunAction>) -> Vec<PathBuf> {
        match action {
            Some(RunAction::Launch(plan)) => plan
                .values
                .iter()
                .map(|values| values.focused.clone().expect("$F の値があるはず"))
                .collect(),
            other => panic!("起動できるはずが {other:?}"),
        }
    }

    /// `[user_command] confirm_threshold` を仕込んだ state を作る（#1345）。
    fn set_user_commands_with_threshold(
        state: &mut WindowState,
        entries: Vec<UserCommandConfig>,
        threshold: Option<i64>,
    ) {
        let config = AppConfig {
            user_commands: Some(entries),
            user_command: Some(crate::domain::config::UserCommandOptionsConfig {
                confirm_threshold: threshold,
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
    }

    fn parent_dir_item() -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            "..".to_string(),
            // `..` の FileItem は path が**親フォルダー自身**（#1274）。
            PathBuf::from("C:\\"),
            crate::domain::FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// ランチャーの判定結果を `(コマンド id, 表示名)` の並びと `dropped` へ開く。
    /// `Warn` なら `None`。
    fn shown(action: LauncherAction) -> Option<(Vec<(usize, String)>, usize)> {
        match action {
            LauncherAction::Show(entries) => Some((entries.items(), entries.dropped())),
            LauncherAction::Warn(_) => None,
        }
    }

    /// 登録が無ければポップアップを出さず、未登録として知らせる（#867）。
    ///
    /// 空のメニューを出すと「壊れている」ように見え、無反応にすると「キーが効いていない」のか
    /// 区別が付かない。
    #[test]
    fn the_launcher_reports_when_nothing_is_registered() {
        let state = local_state();
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NotConfigured),
            "config に user_commands が無ければ未登録"
        );

        let mut state = local_state();
        set_user_commands(&mut state, vec![]);
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NotConfigured),
            "空の配列も未登録"
        );

        // 実行できない登録（表示名を欠く等、`is_runnable`）は選べないので、あっても未登録扱い。
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![
                entry("", "tool.exe", ""),
                UserCommandConfig {
                    name: Some("名前だけ".to_string()),
                    ..Default::default()
                },
            ],
        );
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NotConfigured),
            "実行できない登録だけならランチャーは開かない"
        );
    }

    /// ランチャーの並びは登録順そのもの（帯 id の index と一致する）。
    ///
    /// ここがずれると「選んだのと違うコマンドが起動する」。不完全な登録を**飛ばす**のではなく
    /// **落とした後の詰めた並び**である点が肝で、実行側も同じ `user_commands()` を引く。
    #[test]
    fn the_launcher_lists_runnable_entries_in_registration_order() {
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![
                entry("差分", "diff.exe", "$D $O"),
                entry("", "broken.exe", ""),
                entry("エディター", "notepad.exe", "$F"),
            ],
        );

        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &named(Some("a.txt"))
            )),
            Some((
                vec![
                    (menu::USER_CMD_FIRST, "差分".to_string()),
                    (menu::USER_CMD_FIRST + 1, "エディター".to_string()),
                ],
                0
            ))
        );

        // 実行側の index も同じ並びを指す（表示 1 番目 = エディターではなく差分）。
        focus_item(&mut state, file_item("a.txt"));
        let Some(RunAction::Launch(launch)) = action_at(&state, 1) else {
            panic!("2 番目の登録は起動できるはず");
        };
        assert_eq!(launch.entry.display_name(), Some("エディター"));
    }

    /// 帯に載らない index（設定を入れ替えた後の遅れた選択）では何も起動しない。
    #[test]
    fn a_stale_index_launches_nothing() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("エディター", "notepad.exe", "$F")]);
        focus_item(&mut state, file_item("a.txt"));

        assert!(action_at(&state, 1).is_none());
    }

    // ===== 右クリックメニューへの掲載（#1440）=====

    use crate::domain::user_command::ContextMenuScope;

    /// 右クリックメニューのスコープを指定した登録 1 件。
    fn scoped(name: &str, scopes: &[&str]) -> UserCommandConfig {
        UserCommandConfig {
            context_menus: Some(scopes.iter().map(|s| s.to_string()).collect()),
            ..entry(name, "tool.exe", "")
        }
    }

    fn entries(config: &AppConfig, scope: ContextMenuScope) -> MenuEntries {
        UserCommandController::context_menu_entries(config, scope, &named(Some("a.txt")))
    }

    fn items(config: &AppConfig, scope: ContextMenuScope) -> Vec<(usize, String)> {
        entries(config, scope).items()
    }

    fn with(entries: Vec<UserCommandConfig>) -> AppConfig {
        AppConfig {
            user_commands: Some(entries),
            ..Default::default()
        }
    }

    /// 掲載されるのは**そのスコープを書いた登録だけ**（#1440）。
    ///
    /// `context_menus` を書いていない登録（＝既存の設定ファイル）が右クリックメニューへ
    /// 勝手に現れないことが、この機能をオプトインにしている意味である。
    #[test]
    fn only_entries_that_opted_into_the_scope_are_listed() {
        let config = with(vec![
            scoped("項目だけ", &["item"]),
            scoped("余白だけ", &["background"]),
            scoped("両方", &["item", "background"]),
            entry("ランチャー専用", "tool.exe", ""),
            scoped("空の指定", &[]),
            scoped("ツリーだけ", &["tree"]),
            scoped("項目とツリー", &["item", "tree"]),
        ]);

        let names = |scope| {
            items(&config, scope)
                .into_iter()
                .map(|(_, name)| name)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(ContextMenuScope::Item),
            vec!["項目だけ", "両方", "項目とツリー"]
        );
        assert_eq!(
            names(ContextMenuScope::Background),
            vec!["余白だけ", "両方"]
        );
        // ツリー（#1735）。一覧のスコープを書いた登録は**ツリーへ出さない**——出す先は
        // 利用者が明示した集合そのもので、右クリックできる場所すべてではない。
        assert_eq!(
            names(ContextMenuScope::Tree),
            vec!["ツリーだけ", "項目とツリー"]
        );
    }

    /// **id は掲載した並びの位置**で、解決も同じ並びへ戻る（#1440 / PR #1923 レビュー P3）。
    ///
    /// 数値そのものではなく「id をそのまま起動側へ通すと、掲載した登録に戻ってくる」ことを
    /// 見る——id の数値だけを見ると、掲載側と解決側を同じ間違いで書いたときに緑のまま通る。
    #[test]
    fn the_command_id_points_back_at_the_same_entry() {
        let config = with(vec![
            scoped("先頭", &["item"]),
            entry("あいだ", "tool.exe", ""),
            scoped("あと", &["item"]),
        ]);

        let listed = entries(&config, ContextMenuScope::Item);
        let items = listed.items();
        assert_eq!(
            items
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>(),
            vec!["先頭", "あと"],
            "掲載しない登録（スコープ違い）は並びから消える"
        );
        assert_eq!(
            items.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![menu::USER_CMD_FIRST, menu::USER_CMD_FIRST + 1],
            "id は掲載した並びの位置（詰めた後）で振る"
        );

        for (id, name) in items {
            assert_eq!(
                listed
                    .entry_for_command_id(id)
                    .and_then(|e| e.display_name().map(str::to_string)),
                Some(name.clone()),
                "id {id:#x} が別の登録を指している"
            );
        }
    }

    /// **起動対象は「メニューを並べたときの設定」から決まる**（PR #1733 レビュー P2）。
    ///
    /// 帯 id は並び順 index を写しただけなので、開いている隙に `config.toml` が並べ替わると、
    /// 読み直した側では利用者が見てクリックした名前とは別の登録を指す。index は有効な範囲に
    /// 収まったままなので、範囲検査では防げない——起動するのは任意の外部プロセスである。
    ///
    /// `MenuEntries` が**並べた登録そのもの**を持つことがこの性質の担保だが、
    /// **型だけで満足すると呼び出し側が組み直す形で同じ事故が戻る**ので、
    /// 「並べた設定」と「今の設定」が食い違う状況を作って指す先を固定する。
    #[test]
    fn a_reorder_while_the_menu_is_open_does_not_change_the_target() {
        // メニューを組んだ時点の設定。
        let shown = with(vec![scoped("差分", &["item"]), scoped("端末", &["item"])]);
        let listed = entries(&shown, ContextMenuScope::Item);
        let id = listed.items()[0].0;
        assert_eq!(listed.items()[0].1, "差分");

        // その後、外部エディターで並べ替えて保存された設定。同じ id が別の登録を指す。
        let reordered = with(vec![scoped("端末", &["item"]), scoped("差分", &["item"])]);
        assert_eq!(
            entries(&reordered, ContextMenuScope::Item)
                .entry_for_command_id(id)
                .and_then(|e| e.display_name().map(str::to_string)),
            Some("端末".to_string()),
            "前提: 組み直すと別の登録を指す並びであること"
        );

        // 起動対象は並べたときの `MenuEntries` から決まる。
        assert_eq!(
            listed
                .entry_for_command_id(id)
                .and_then(|e| e.display_name().map(str::to_string)),
            Some("差分".to_string()),
        );
    }

    /// 帯の外・範囲外の id は起動対象を持たない（#1440）。
    ///
    /// 設定を差し替えた直後の遅れた選択で、`IDM_*` や別の帯の id を index として読まない。
    #[test]
    fn an_id_outside_the_band_resolves_to_nothing() {
        let config = with(vec![scoped("唯一", &["item"])]);
        let listed = entries(&config, ContextMenuScope::Item);

        assert!(listed.entry_for_command_id(menu::USER_CMD_FIRST).is_some());
        // 帯の中だが登録が無い位置（遅れた選択）。
        assert!(
            listed
                .entry_for_command_id(menu::USER_CMD_FIRST + 1)
                .is_none()
        );
        // 帯の外。
        assert!(
            listed
                .entry_for_command_id(menu::USER_CMD_FIRST - 1)
                .is_none()
        );
        assert!(
            listed
                .entry_for_command_id(menu::USER_CMD_LAST + 1)
                .is_none()
        );
    }

    /// 実行できない登録（表示名を欠く・実行ファイルと steps のちょうど一方を持たない）は index を消費しない（#1440）。
    ///
    /// 走査するのが `user_commands()`（実行できる行だけの列）である以上、ランチャー・パレットと
    /// 同じ基準になる。生の配列を見ると、編集途中の空行が index をずらす。
    #[test]
    fn unrunnable_entries_do_not_shift_the_context_menu_ids() {
        let config = with(vec![
            UserCommandConfig {
                name: Some("打ちかけ".to_string()),
                context_menus: Some(vec!["item".to_string()]),
                ..Default::default() // program 無し = 実行できない
            },
            scoped("使える登録", &["item"]),
        ]);

        assert_eq!(
            items(&config, ContextMenuScope::Item),
            vec![(menu::USER_CMD_FIRST, "使える登録".to_string())],
        );
    }

    /// 帯（[`menu::USER_CMD_CAPACITY`]）の上限は**掲載する登録の数**に当たる
    /// （#1440 / PR #1923 レビュー P3）。
    ///
    /// id を振れる枠は 64 個しかないので、そこを超えた分は載せられない（載せると帯の外の値が
    /// `WM_COMMAND` へ流れる）。**以前はこの上限を「元の列での位置」に当てていた**ため、
    /// 掲載しない登録まで枠を消費し、条件に合う登録が上限より後ろにあると黙って落ちていた。
    /// 境界の向きを取り違えていないことを、ちょうど収まる件数と 1 つ溢れた件数の対で見る。
    #[test]
    fn the_band_limit_applies_to_the_listed_entries() {
        let exact: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| scoped(&format!("登録{i}"), &["item"]))
            .collect();
        let listed = entries(&with(exact.clone()), ContextMenuScope::Item);
        assert_eq!(listed.items().len(), menu::USER_CMD_CAPACITY);
        assert_eq!(listed.dropped(), 0);
        assert_eq!(
            listed.items().last().unwrap().0,
            menu::USER_CMD_FIRST + menu::USER_CMD_CAPACITY - 1,
            "ちょうど収まる件数では末尾が帯の最後の枠を使う"
        );

        let mut overflow = exact;
        overflow.push(scoped("溢れた", &["item"]));
        let listed = entries(&with(overflow), ContextMenuScope::Item);
        assert_eq!(listed.items().len(), menu::USER_CMD_CAPACITY);
        assert_eq!(listed.dropped(), 1);
        assert!(
            listed.items().iter().all(|(_, name)| name != "溢れた"),
            "溢れた 1 件は載せない"
        );

        // **掲載しない登録は枠を消費しない。** 以前はここで「最後の 1 件が出ない」になっていた。
        let mut fillers: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| entry(&format!("対象外{i}"), "tool.exe", ""))
            .collect();
        fillers.push(scoped("末尾", &["item"]));
        let listed = entries(&with(fillers), ContextMenuScope::Item);
        assert_eq!(
            listed.items(),
            vec![(menu::USER_CMD_FIRST, "末尾".to_string())]
        );
        assert_eq!(listed.dropped(), 0);
    }

    /// 登録が無い設定でも空を返すだけ（メニューは区切り線も足さない）。
    #[test]
    fn an_empty_config_lists_nothing() {
        assert!(items(&AppConfig::default(), ContextMenuScope::Item).is_empty());
    }

    // ===== エイリアスによる名指し（#1344）=====

    fn aliased(name: &str, alias: &str) -> UserCommandConfig {
        UserCommandConfig {
            alias: Some(alias.to_string()),
            ..entry(name, "tool.exe", "")
        }
    }

    /// エイリアスから引き当てるのは index ではなく**登録そのもの**（PR #1534 レビュー P2）。
    fn resolved(state: &WindowState, alias: &str) -> Option<String> {
        UserCommandController::entry_for_alias(state, alias)
            .and_then(|entry| entry.display_name().map(str::to_string))
    }

    /// **並べ替えても同じ登録が起動する**（#1344 の要）。
    ///
    /// キーの束縛値が並び順 index だと、設定ダイアログで登録を入れ替えた瞬間に別のコマンドが
    /// 起動する。エイリアスから引き直す経路が index の変化を吸収することを、index の差が
    /// 実際に出る並びで確かめる。**照合は index ではなく引き当てた登録の表示名で行う**——
    /// index が合っていても指す先が別の登録なら意味がない。
    #[test]
    fn an_alias_follows_the_registration_across_a_reorder() {
        let mut state = local_state();

        set_user_commands(
            &mut state,
            vec![aliased("差分", "winmerge"), aliased("端末", "term")],
        );
        assert_eq!(resolved(&state, "winmerge").as_deref(), Some("差分"));

        // 並べ替え: winmerge は index 0 → 1 へ動く。
        set_user_commands(
            &mut state,
            vec![aliased("端末", "term"), aliased("差分", "winmerge")],
        );
        assert_eq!(resolved(&state, "winmerge").as_deref(), Some("差分"));
        assert_eq!(resolved(&state, "term").as_deref(), Some("端末"));
    }

    /// **エイリアスの引き当てから起動対象の確定までを 1 つのスナップショットで行う**
    /// （PR #1534 レビュー P2）。
    ///
    /// エイリアス → index と index → 登録を別々の読み込みで行うと、その隙に config が
    /// 差し替わったとき同じ index の別登録を起動する。窓は狭いが、起動するのは任意の外部
    /// プロセスなので取り違えの実害が大きい。
    ///
    /// 1 回目と 2 回目で違う設定を返すストアを噛ませ、**2 回目の設定に混ざっていない
    /// 登録が返ること**で「読み直していない」ことを示す。構造（`Self::config` の呼び出しが
    /// 1 か所）だけで担保すると、後から中で読み直す変更が入っても緑のまま通る。
    #[test]
    fn resolving_an_alias_reads_the_config_only_once() {
        let with = |entries: Vec<UserCommandConfig>| AppConfig {
            user_commands: Some(entries),
            ..Default::default()
        };
        let store = SwappingConfigStore {
            first: with(vec![aliased("差分", "winmerge"), aliased("端末", "term")]),
            // 同じ index 0 に別の登録が座った設定。読み直せばこちらを起動してしまう。
            rest: with(vec![
                aliased("すり替え", "swapped"),
                aliased("端末", "term"),
            ]),
            loads: std::sync::atomic::AtomicUsize::new(0),
        };
        let store = Arc::new(store);
        let mut state = local_state();
        state.services.config_repository = Some(store.clone());

        assert_eq!(
            UserCommandController::entry_for_alias(&state, "winmerge")
                .and_then(|e| e.display_name().map(str::to_string))
                .as_deref(),
            Some("差分"),
            "設定を読み直して別の登録を掴んでいる"
        );
        assert_eq!(
            store.loads.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "設定の読み込みは 1 回だけであるべき"
        );
    }

    /// エイリアスの登録が消えていれば起動しない（トーストで知らせる側へ倒す）。
    #[test]
    fn a_removed_alias_resolves_to_nothing() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![aliased("端末", "term")]);

        assert_eq!(resolved(&state, "winmerge"), None);
        // 内蔵と衝突するエイリアスは登録があっても引けない（パレットと同じ判定）。
        set_user_commands(&mut state, vec![aliased("横取り", "copy")]);
        assert_eq!(resolved(&state, "copy"), None);
    }

    /// カーソル行・チェック項目・カレント・逆ペインがマクロの値になる（#867）。
    #[test]
    fn macro_values_come_from_the_current_selection() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$F")]);
        focus_item(&mut state, file_item("a.txt"));
        push_second_pane(&mut state);

        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.focused, Some(PathBuf::from("C:\\a.txt")));
        assert_eq!(values.marked, vec![PathBuf::from("C:\\a.txt")]);
        assert_eq!(values.current_dir, Some(PathBuf::from("C:\\")));
        assert_eq!(
            values.other_pane,
            Some(PathBuf::from("C:\\")),
            "2 ペイン表示なら逆ペインのカレントが取れる"
        );
    }

    /// 1 ペイン表示では逆ペインの値が無い（`$O` を使う登録は起動時に弾かれる）。
    #[test]
    fn the_other_pane_value_is_absent_in_single_pane_mode() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("差分", "diff.exe", "$D $O")]);

        assert_eq!(
            UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane).other_pane,
            None
        );
    }

    /// `..` にカーソルがあるときは `$F` の値にしない（#1274 と同型）。
    ///
    /// `..` の `FileItem` は path が親フォルダー自身なので、通すと外部ツールが**親フォルダー**
    /// を対象に動く（#1103 では複製が祖父フォルダーへ、#1113 ではプロパティが親を開いた）。
    #[test]
    fn the_parent_dir_row_is_not_a_macro_value() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$F")]);
        focus_item(&mut state, parent_dir_item());

        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.focused, None, "`..` は $F の値にしない");
        assert!(values.marked.is_empty(), "`..` は $MF にも入らない");
        assert_eq!(
            values.current_dir,
            Some(PathBuf::from("C:\\")),
            "カレント自身は渡せる"
        );
    }

    /// 非ローカル（クラウド／アーカイブ／疑似 FS）ではマクロを使う登録を起動しない。
    ///
    /// 外部プロセスへ渡せるのは OS のファイルシステムパスだけで、これらの項目には対応する
    /// 実体が無い。空のまま起動すると外部ツールが別の対象に対して動く。
    #[test]
    fn macro_commands_are_refused_outside_the_local_filesystem() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_user_commands(
            &mut state,
            vec![
                entry("ツール", "tool.exe", "$F"),
                entry("電卓", "calc.exe", ""),
            ],
        );

        assert_eq!(
            action_at(&state, 0),
            Some(RunAction::Warn(UserCommandBlocked::NotLocal))
        );

        // マクロを使わない登録（アプリを起動するだけ）はどこを開いていても実行できる。
        let Some(RunAction::Launch(launch)) = action_at(&state, 1) else {
            panic!("マクロを使わない登録は場所に依らず起動できるべき");
        };
        assert_eq!(launch.entry.display_name(), Some("電卓"));
    }

    /// 作業ディレクトリだけがマクロを使う登録も、非ローカルでは弾く。
    ///
    /// 引数テンプレートだけを見ていると、`working_dir = "$D"` の登録が非ローカルのまま
    /// 起動して「値が無い」という別の理由の警告になる（利用者には原因が伝わらない）。
    #[test]
    fn a_macro_in_the_working_directory_also_requires_a_local_target() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_user_commands(
            &mut state,
            vec![UserCommandConfig {
                name: Some("ツール".to_string()),
                alias: None,
                program: Some("tool.exe".to_string()),
                args: None,
                working_dir: Some("$D".to_string()),
                patterns: None,
                when: None,
                context_menus: None,
                per_item: None,
                steps: None,
            }],
        );

        assert_eq!(
            action_at(&state, 0),
            Some(RunAction::Warn(UserCommandBlocked::NotLocal))
        );
    }

    /// アクティブペインが非ローカルでも、`$O` だけを使う登録は**逆ペインがローカルなら**
    /// 起動できる（PR #1286 レビュー P2）。
    ///
    /// アクティブペインだけを見て一括で拒否すると、値は揃っているのに
    /// 「ローカル項目だけです」で実行できない。判定は**実際に使うマクロの値**で行う。
    #[test]
    fn a_command_using_only_the_other_pane_runs_when_that_pane_is_local() {
        let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(cloud);
        // アプリのローカル FS を据えてから 2 枚目を足す（2 枚目はこの FS を使う）。
        state.services.file_system = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        push_second_pane(&mut state);
        set_user_commands(&mut state, vec![entry("逆ペインを開く", "tool.exe", "$O")]);

        assert_eq!(
            UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane).other_pane,
            Some(PathBuf::from("C:\\")),
            "逆ペインの値は取れているはず"
        );
        let Some(RunAction::Launch(launch)) = action_at(&state, 0) else {
            panic!("逆ペインがローカルなら $O だけの登録は起動できるべき");
        };
        assert_eq!(launch.entry.display_name(), Some("逆ペインを開く"));
    }

    /// ローカルの実体を開いているのに値が無いときは、**どのマクロが埋まらなかったか**を返す
    /// （「ローカルのみ」では利用者に何をすればよいか伝わらない）。
    #[test]
    fn a_missing_value_names_the_macro_when_the_pane_is_local() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("差分", "diff.exe", "$D $O")]);

        assert_eq!(
            action_at(&state, 0),
            Some(RunAction::Warn(UserCommandBlocked::Missing(
                CommandMacro::OtherPane
            ))),
            "1 ペイン表示なら $O が埋まらない"
        );
    }

    // ===== 値欠けの理由はマクロの側ごとに決める（#2396）=====

    /// アクティブ（0 番）がクラウド・逆ペイン（1 番）がローカルの 2 ペイン状態。
    /// 逆ペインのカーソルは `..` に置く（`$OF` 系・`$MO` に値が無い）。
    fn cloud_active_with_local_other_on_parent_row() -> WindowState {
        let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(cloud);
        // アプリのローカル FS を据えてから 2 枚目を足す（2 枚目はこの FS を使う）。
        state.services.file_system = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        push_second_pane(&mut state);
        put_other_pane_cursor_on_parent_row(&mut state);
        state
    }

    /// アクティブ（0 番）がローカル・逆ペイン（1 番）がクラウドの 2 ペイン状態。
    fn local_active_with_cloud_other() -> WindowState {
        let mut state = local_state();
        let local = state.services.file_system.clone();
        // 2 枚目はアプリの FS を使うので、足す間だけクラウドへ差し替える。
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).web_openable());
        push_second_pane(&mut state);
        state.services.file_system = local;
        state
    }

    fn put_other_pane_cursor_on_parent_row(state: &mut WindowState) {
        let mock = crate::tests::mocks::MockListView::new();
        mock.model_items.lock().unwrap().push(parent_dir_item());
        *mock.item_count.lock().unwrap() = 1;
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(mock));
    }

    /// アクティブがクラウドでも、足りないのが**逆ペイン側**のマクロで逆ペインがローカルなら、
    /// そのマクロを名指しする（「ローカルのみ」にしない, #2396）。
    ///
    /// 起点全体のローカル性で一括に決めると、逆ペインのカーソルが `..` なだけの状態が
    /// 「ローカルのファイルだけです」になり、利用者は原因（逆ペインのカーソル位置）に
    /// たどり着けない。
    #[test]
    fn an_other_pane_macro_names_itself_when_only_the_active_pane_is_cloud() {
        // (テンプレート, 名指しされるマクロ)
        let cases = [
            ("$OF", CommandMacro::OtherFullPath),
            ("$OC", CommandMacro::OtherName),
            ("$OX", CommandMacro::OtherStem),
            ("$MO", CommandMacro::OtherMarked),
        ];
        for (template, expected) in cases {
            let mut state = cloud_active_with_local_other_on_parent_row();
            set_user_commands(&mut state, vec![entry("ツール", "tool.exe", template)]);
            assert_eq!(
                action_at(&state, 0),
                Some(RunAction::Warn(UserCommandBlocked::Missing(expected))),
                "{template}: 逆ペインはローカルなので、埋まらなかったマクロを示す"
            );
        }
    }

    /// 逆ペインがクラウドなら、`$O` の値欠けは「ローカルのみ」（アクティブがローカルでも,
    /// #2396）。
    ///
    /// 解決するには逆ペインの場所を移すしかない。マクロ名を示しても、利用者が選択やペイン
    /// 構成を見直して解決できる問題ではない。
    #[test]
    fn an_other_pane_macro_is_local_only_when_the_other_pane_is_cloud() {
        let mut state = local_active_with_cloud_other();
        set_user_commands(
            &mut state,
            vec![
                entry("差分", "diff.exe", "$D $O"),
                entry("ツール", "tool.exe", "$OF"),
            ],
        );

        for index in [0, 1] {
            assert_eq!(
                action_at(&state, index),
                Some(RunAction::Warn(UserCommandBlocked::NotLocal)),
                "登録 {index}: 逆ペインがクラウドなので「ローカルのみ」"
            );
        }
    }

    /// 足りないマクロの側が混ざるときは、書いた場所に依らず「ローカルのみ」が勝つ（#2396）。
    ///
    /// 1 つのテンプレート内では使っているマクロが宣言順（アクティブ側が先）に並ぶが、
    /// 引数と作業ディレクトリは**引数が先**に連結される。先頭の 1 つだけで決めると、引数
    /// `$OF`・作業ディレクトリ `$D` は `Missing($OF)` を出し、利用者が逆ペインのカーソルを
    /// 直したあとで初めて「ローカルのみ」が出る——2 段階でしか原因が見えない。
    #[test]
    fn a_missing_active_macro_wins_as_local_only_regardless_of_order() {
        let mut state = cloud_active_with_local_other_on_parent_row();
        let with_working_dir = |name: &str, args: &str, working_dir: &str| UserCommandConfig {
            working_dir: Some(working_dir.to_string()),
            ..entry(name, "tool.exe", args)
        };
        set_user_commands(
            &mut state,
            vec![
                with_working_dir("逆ペインが引数", "$OF", "$D"),
                with_working_dir("逆ペインが作業ディレクトリ", "$D", "$OF"),
                entry("同じテンプレート", "tool.exe", "$OF $F"),
            ],
        );

        for index in [0, 1, 2] {
            assert_eq!(
                action_at(&state, index),
                Some(RunAction::Warn(UserCommandBlocked::NotLocal)),
                "登録 {index}: アクティブ側のマクロは場所を移さないと埋まらない"
            );
        }
    }

    /// ツリー起点でも、逆ペイン側のマクロは逆ペインのローカル性で判定する（#2396）。
    ///
    /// クラウドのノードを押しても、足りないのが逆ペイン（ローカル）の `$OF` なら名指しする。
    #[test]
    fn a_cloud_tree_node_names_a_missing_other_pane_macro() {
        let mut state = cloud_active_with_local_other_on_parent_row();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$OF")]);

        let node = MacroTarget::TreeNode(VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        });
        assert_eq!(
            action_at_for(&state, 0, &node),
            Some(RunAction::Warn(UserCommandBlocked::Missing(
                CommandMacro::OtherFullPath
            )))
        );
    }

    /// タブ起点では「逆」を**押したタブのペイン**から数えて判定する（#2396）。
    ///
    /// 1 番（ローカル）のタブを押したときの逆ペインは 0 番（クラウド）なので、`$OF` の値欠けは
    /// 「ローカルのみ」。アクティブペイン（0 番）から数える実装だと逆ペインは 1 番＝ローカルに
    /// なり、`Missing($OF)` を返してしまう。
    #[test]
    fn a_tab_counts_the_other_pane_from_its_own_pane() {
        let mut state = cloud_active_with_local_other_on_parent_row();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$OF")]);

        let tab = MacroTarget::Tab {
            pane_index: 1,
            path: VirtualPath::from_physical(PathBuf::from("C:\\")),
        };
        assert_eq!(
            action_at_for(&state, 0, &tab),
            Some(RunAction::Warn(UserCommandBlocked::NotLocal))
        );
    }

    /// **固定パスの作業ディレクトリはマクロではない**ので、非ローカルでも起動できる。
    ///
    /// 「テンプレートが空でないか」で代用すると、この登録まで「ローカル項目だけです」で
    /// 拒否される（クラウドを開いているだけで、対象を取らないコマンドが使えなくなる）。
    #[test]
    fn a_literal_working_directory_does_not_require_a_local_target() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_user_commands(
            &mut state,
            vec![UserCommandConfig {
                name: Some("ビルド".to_string()),
                alias: None,
                program: Some("build.exe".to_string()),
                args: None,
                working_dir: Some(r"C:\work".to_string()),
                patterns: None,
                when: None,
                context_menus: None,
                per_item: None,
                steps: None,
            }],
        );

        let Some(RunAction::Launch(launch)) = action_at(&state, 0) else {
            panic!("マクロを含まない登録は場所に依らず起動できるべき");
        };
        assert_eq!(launch.entry.display_name(), Some("ビルド"));
    }

    // ===== ツリーの右クリック（#1735）=====

    use crate::domain::virtual_path::VirtualPath;

    fn tree_node(path: &str) -> MacroTarget {
        MacroTarget::TreeNode(VirtualPath::Physical(PathBuf::from(path)))
    }

    /// ツリーから起動したときの `$F` / `$N` / `$D` / `$MF` は**押したノード**から取る（#1735）。
    ///
    /// アクティブペインは別の場所（`C:\`）を開き、カーソルも別の項目（`C:\a.txt`）に置いた
    /// 状態で測る。一覧側の導出が漏れていれば、どの値もペイン由来の別のパスになる。
    /// `$D` を「ノードの親」にする実装でも落ちる（`C:\work` になる）。
    #[test]
    fn tree_macro_values_come_from_the_clicked_node() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$F")]);
        focus_item(&mut state, file_item("a.txt"));
        push_second_pane(&mut state);

        let node = PathBuf::from("C:\\work\\proj");
        let values = UserCommandController::macro_values(&state, 0, &tree_node("C:\\work\\proj"));
        assert_eq!(values.focused, Some(node.clone()), "$F はノード自身");
        assert_eq!(
            values.current_dir,
            Some(node.clone()),
            "$D もノード自身（親にすると押していないフォルダーが対象になる）"
        );
        assert_eq!(values.marked, vec![node], "$MF はノード 1 件");
        assert!(
            values.has_value(CommandMacro::Name),
            "$N はノード名から取れる"
        );
        assert_eq!(
            values.other_pane,
            Some(PathBuf::from("C:\\")),
            "$O だけは一覧側と同じ導出（逆ペインのカレント）"
        );
    }

    /// タブから起動したときの `$F` / `$N` / `$D` / `$MF` は**押したタブ**から取る（#1734）。
    ///
    /// 足場は「押したタブがアクティブでない」かつ「そのペインがアクティブでない」形にして
    /// ある——両方を外さないと、たまたま一致する経路で「運べている」と読み違える。
    ///
    /// `$O` の基準が**押したタブのペイン**であることも同時に測る。アクティブペイン
    /// （0 番）から数える実装だと逆ペインは 1 番になり、`$O` はそのペインのアクティブタブ
    /// （`C:\\`）を指してしまう。
    #[test]
    fn tab_macro_values_come_from_the_clicked_tab() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$F")]);
        focus_item(&mut state, file_item("a.txt"));
        push_second_pane(&mut state);

        // 0 番（アクティブペイン）は `C:\\left` を、1 番は `C:\\` を表に出す。押すのは
        // 1 番の**非アクティブ**タブ `C:\\right`。
        let left = VirtualPath::from_physical(PathBuf::from("C:\\left"));
        state.ui.pane_manager.panes[0].add_tab(left);
        let tabs = state.ui.pane_manager.panes[0].tabs.len();
        state.ui.pane_manager.panes[0].switch_tab(tabs - 1);
        let right = VirtualPath::from_physical(PathBuf::from("C:\\right"));
        state.ui.pane_manager.panes[1].add_tab(right.clone());

        let target = MacroTarget::Tab {
            pane_index: 1,
            path: right,
        };
        let values = UserCommandController::macro_values(&state, 0, &target);

        let clicked = PathBuf::from("C:\\right");
        assert_eq!(
            values.focused,
            Some(clicked.clone()),
            "$F は押したタブの場所"
        );
        assert_eq!(
            values.current_dir,
            Some(clicked.clone()),
            "$D も押したタブの場所（アクティブタブでもアクティブペインでもない）"
        );
        assert_eq!(values.marked, vec![clicked], "$MF は 1 件");
        assert!(values.has_value(CommandMacro::Name), "$N も取れる");
        assert_eq!(
            values.other_pane,
            Some(PathBuf::from("C:\\left")),
            "$O の「逆」は押したタブが属するペインから数える"
        );
    }

    /// 実体を持たないノードでは値を 1 つも供給しない（#1735）。
    ///
    /// 供給してしまうと、`pinned://` のような文字列や ID ベースの合成パスが外部ツールへ渡る。
    /// 値がゼロなら、マクロを使う登録は既存の「ローカル限定」トーストで止まる。
    #[test]
    fn a_tree_node_without_a_local_path_supplies_no_values() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$F")]);

        // (説明, 押したノード)
        let cases: Vec<(&str, MacroTarget)> = vec![
            ("セクション見出し（ピン留め）", tree_node("pinned://")),
            ("セクション見出し（ドライブ）", tree_node("drives://")),
            ("セクション見出し（クラウド）", tree_node("cloud://")),
            ("クラウドの合成ルート", tree_node("onedrive-root://")),
            (
                "クラウドの実フォルダー",
                MacroTarget::TreeNode(VirtualPath::GoogleDrive {
                    segments: vec![
                        ("root".to_string(), "Google Drive".to_string()),
                        ("abc123".to_string(), "資料".to_string()),
                    ],
                }),
            ),
            (
                "ごみ箱（シェル名前空間）",
                MacroTarget::TreeNode(VirtualPath::Shell(
                    crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
                )),
            ),
            (
                "アーカイブの中",
                MacroTarget::TreeNode(VirtualPath::Archive {
                    archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\a.zip"))),
                    internal_path: PathBuf::from("docs"),
                }),
            ),
        ];

        for (desc, target) in cases {
            let values = UserCommandController::macro_values(&state, 0, &target);
            assert_eq!(values.focused, None, "{desc}: $F");
            assert_eq!(values.current_dir, None, "{desc}: $D");
            assert!(values.marked.is_empty(), "{desc}: $MF");
            assert_eq!(
                action_at_for(&state, 0, &target),
                Some(RunAction::Warn(UserCommandBlocked::NotLocal)),
                "{desc}: マクロを使う登録は「ローカル限定」で止まる"
            );
        }
    }

    /// ドライブルートのノードでも `$N` が埋まる（PR #1740 レビュー P2）。
    ///
    /// ツリーは `C:\` を**選べるノードとして持つ**が `Path::file_name()` は `None` なので、
    /// パス任せにすると `$N` を使う登録がドライブノードでだけ `Missing(Name)` で止まる
    /// ——ローカルの実体はあり `$F` / `$D` は埋まっているため、利用者には理由が見えない。
    /// 一覧起点（項目は必ず名前を持つ）でこの穴に落ちないことも対で押さえる。
    #[test]
    fn a_drive_root_node_still_supplies_a_name() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$N")]);

        let values = UserCommandController::macro_values(&state, 0, &tree_node("C:\\"));
        assert_eq!(
            values.focused,
            Some(PathBuf::from("C:\\")),
            "$F はドライブルートそのもの"
        );
        assert_eq!(
            values.focused_name,
            Some(std::ffi::OsString::from("C:")),
            "$N は接頭辞から作る（`file_name()` は None）"
        );
        assert!(
            matches!(
                action_at_for(&state, 0, &tree_node("C:\\")),
                Some(RunAction::Launch(_))
            ),
            "$N を使う登録がドライブノードで止まってはならない"
        );

        // UNC 共有のルートも同じ（`\\server\share` に `file_name()` は無い）。
        assert_eq!(
            UserCommandController::macro_values(&state, 0, &tree_node("\\\\server\\share"))
                .focused_name,
            Some(std::ffi::OsString::from("\\\\server\\share"))
        );

        // 名前を持つノードは従来どおりパス由来（明示しても値がずれない）。
        assert_eq!(
            UserCommandController::macro_values(&state, 0, &tree_node("C:\\work\\proj"))
                .focused_name,
            Some(std::ffi::OsString::from("proj"))
        );
    }

    /// ローカルノードなら、埋まらなかったマクロを名指しする（「ローカル限定」ではない）。
    ///
    /// ツリー起点の「ローカルの実体があるか」をアクティブペイン基準のままにすると、
    /// ペインがクラウドのときにローカルノードを押しても `NotLocal` になる。
    #[test]
    fn a_local_tree_node_names_the_missing_macro_even_when_the_pane_is_not_local() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_user_commands(&mut state, vec![entry("差分", "diff.exe", "$D $O")]);

        assert_eq!(
            action_at_for(&state, 0, &tree_node("C:\\work")),
            Some(RunAction::Warn(UserCommandBlocked::Missing(
                CommandMacro::OtherPane
            ))),
            "$D はノードから埋まり、足りないのは 1 ペイン表示の $O だけ"
        );
    }

    /// ペインがクラウドでも、ツリーのローカルノードを押した登録は起動できる（#1735）。
    #[test]
    fn a_tree_command_runs_from_a_local_node_while_the_pane_is_elsewhere() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_user_commands(&mut state, vec![entry("エディター", "notepad.exe", "$F")]);

        let Some(RunAction::Launch(launch)) = action_at_for(&state, 0, &tree_node("C:\\work"))
        else {
            panic!("ローカルノードなら起動できるべき");
        };
        assert_eq!(
            launch.values,
            vec![UserCommandController::macro_values(
                &state,
                0,
                &tree_node("C:\\work")
            )],
            "起動 1 回ぶんで、その値はノード由来"
        );
    }

    // ===== チェック項目ごとの繰り返し実行（#1345、`per_item`）=====

    /// `per_item` を書いた登録は、チェック項目の**件数ぶん**の起動へ割れる（#1345）。
    ///
    /// 並びはマーク順（＝一覧の並び）。順序を落とすと、連番を振る用途や「1 枚目から順に
    /// 変換する」といった使い方で結果が変わる。各回の `$MF` がその 1 件だけになることまで
    /// 見るのは、ここが割れていないと**全件を渡す起動が N 回**という最悪の形になるため。
    #[test]
    fn per_item_splits_the_launch_once_per_checked_item() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F")]);
        check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);

        let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
            panic!("チェックがあれば起動できるべき");
        };
        assert_eq!(plan.launch_count(), 3);
        assert_eq!(
            plan.values
                .iter()
                .map(|v| v.focused.clone().expect("$F"))
                .collect::<Vec<_>>(),
            ["a.txt", "b.txt", "c.txt"].map(item_path).to_vec(),
            "マーク順に 1 件ずつ"
        );
        for (values, name) in plan.values.iter().zip(["a.txt", "b.txt", "c.txt"]) {
            assert_eq!(
                values.marked,
                vec![item_path(name)],
                "各回の $MF はその 1 件だけ"
            );
        }
    }

    /// `per_item` を書いていない登録は 1 回だけ起動する（#1345 以前の挙動）。
    ///
    /// **既定を変えないことの番人**。既定で反復するようにすると、`$MF` を書いた既存の登録が
    /// 設定を触っていない環境で黙って N プロセスを起こすようになる。
    #[test]
    fn without_per_item_the_launch_stays_single() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("まとめて", "tool.exe", "$MF")]);
        check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);

        let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
            panic!("チェックがあれば起動できるべき");
        };
        assert_eq!(plan.launch_count(), 1);
        assert_eq!(
            plan.values[0].marked,
            ["a.txt", "b.txt", "c.txt"].map(item_path).to_vec(),
            "1 プロセスへ全件を渡す従来の形"
        );
    }

    /// 項目を指すマクロを 1 つも使っていない登録は、`per_item` を書いても反復しない（#1345）。
    ///
    /// 反復しても**どの起動もその項目と無関係**で、同じ引数のプロセスが N 個並ぶだけになる
    /// （外部ツール側は成功するので、事故に見えない形で事故になる）。判定の材料が
    /// 「チェックの件数」ではなく「テンプレートが何を指しているか」であることを押さえる。
    #[test]
    fn per_item_does_not_repeat_a_command_that_names_no_item() {
        let mut state = local_state();
        // (説明, 引数テンプレート, 作業ディレクトリ, 期待する起動回数)
        let cases = [
            ("場所しか指していない", "$D", None, 1),
            ("マクロを使わない", "--build", None, 1),
            ("作業ディレクトリだけが場所", "--build", Some("$D"), 1),
            ("引数が項目を指す", "$F", None, 3),
            ("作業ディレクトリが項目を指す", "--build", Some("$N"), 3),
        ];

        for (desc, args, working_dir, expected) in cases {
            set_user_commands(
                &mut state,
                vec![UserCommandConfig {
                    working_dir: working_dir.map(str::to_string),
                    ..per_item_entry("反復", args)
                }],
            );
            check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
            let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
                panic!("{desc}: 起動できるべき");
            };
            assert_eq!(plan.launch_count(), expected, "{desc}");
        }
    }

    /// 2 ペインにして、逆ペインに `names` を並べて全部にチェックを付ける（`$MO` の対象, #1537）。
    fn check_other_items(state: &mut WindowState, names: &[&str]) {
        push_second_pane(state);
        let mock = crate::tests::mocks::MockListView::new();
        for name in names {
            mock.model_items.lock().unwrap().push(file_item(name));
        }
        *mock.item_count.lock().unwrap() = names.len() as i32;
        *mock.checked_indices.lock().unwrap() = (0..names.len() as i32).collect();
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(mock));
    }

    /// 作業ディレクトリの `$MF` / `$MO` が複数の項目を指すなら起動しない（#2395）。
    ///
    /// 通すと値が空白で連結された存在しないパスが `CreateProcessW` へ渡る。入力（`$I`）や
    /// 件数の確認より前の、起動判定の段で止まることを見る（`Launch` にならない）。
    #[test]
    fn a_multi_valued_working_directory_blocks_before_launch() {
        // (説明, 作業ディレクトリ, per_item, 逆ペインのチェック, 期待するマクロ)
        let cases = [
            ("$MF に 2 件", "$MF", false, None, CommandMacro::Marked),
            (
                "$MO に 2 件",
                "$MO",
                false,
                Some(&["x", "y"][..]),
                CommandMacro::OtherMarked,
            ),
            // `$MO` は `per_item` で割られない（逆ペインの値は据え置き）ので、per_item でも止まる。
            (
                "$MO に 2 件・per_item",
                "$MO",
                true,
                Some(&["x", "y"][..]),
                CommandMacro::OtherMarked,
            ),
        ];
        for (desc, working_dir, per_item, other, expected) in cases {
            let mut state = local_state();
            check_items(&mut state, &["a", "b"]);
            if let Some(names) = other {
                check_other_items(&mut state, names);
            }
            set_user_commands(
                &mut state,
                vec![UserCommandConfig {
                    working_dir: Some(working_dir.to_string()),
                    per_item: per_item.then_some(true),
                    ..entry("ここで", "tool.exe", "$I $F")
                }],
            );
            assert_eq!(
                action_at(&state, 0),
                Some(RunAction::Warn(UserCommandBlocked::MultiValuedWorkingDir(
                    expected
                ))),
                "{desc}"
            );
        }
    }

    /// 作業ディレクトリの `$MF` / `$MO` が **1 件**を指すなら起動できる（#2395）。
    ///
    /// 判定を `is_multi_valued` や「割る前の値」で行うと、チェックしたフォルダーで起動する
    /// 登録（チェック 1 件）や、`per_item` で 1 件ずつ起動する登録まで止まる。
    #[test]
    fn a_multi_valued_working_directory_passes_with_per_item_or_one_mark() {
        // (説明, 作業ディレクトリ, per_item, アクティブのチェック, 逆ペインのチェック, 起動回数)
        let cases = [
            ("$MF・チェック 1 件", "$MF", false, &["a"][..], None, 1),
            (
                "$MF・per_item で 2 件",
                "$MF",
                true,
                &["a", "b"][..],
                None,
                2,
            ),
            (
                "$MO・逆ペイン 1 件",
                "$MO",
                false,
                &["a"][..],
                Some(&["x"][..]),
                1,
            ),
        ];
        for (desc, working_dir, per_item, marks, other, expected) in cases {
            let mut state = local_state();
            check_items(&mut state, marks);
            if let Some(names) = other {
                check_other_items(&mut state, names);
            }
            set_user_commands(
                &mut state,
                vec![UserCommandConfig {
                    working_dir: Some(working_dir.to_string()),
                    per_item: per_item.then_some(true),
                    ..entry("ここで", "tool.exe", "")
                }],
            );
            let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
                panic!("{desc}: 起動できるべき");
            };
            assert_eq!(plan.launch_count(), expected, "{desc}");
        }
    }

    /// チェックが無ければカーソル行 1 件へ落ちる（`get_selected_file_items` の規則そのもの）。
    ///
    /// **0 回起動で成功、にはしない。** 対象が取れないことは `Missing` であって、静かに
    /// 何もしない状態ではない——そこを取り違えると「押しても無反応」になる。
    #[test]
    fn per_item_falls_back_to_the_cursor_row_and_never_launches_zero_times() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F")]);

        // チェック無し・カーソルだけ → 1 件。
        focus_item(&mut state, file_item("only.txt"));
        assert_eq!(
            launch_paths(action_at(&state, 0)),
            vec![item_path("only.txt")]
        );

        // 一覧そのものが空 → 起動しない（理由つき）。
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = None;
        assert_eq!(
            action_at(&state, 0),
            Some(RunAction::Warn(UserCommandBlocked::Missing(
                CommandMacro::FullPath
            )))
        );
    }

    /// 件数の関門は**起動回数**を閾値と比べる（#1345 / #1371）。
    ///
    /// 境界（ちょうど閾値）で訊く側に倒すのは、閾値の意味が「この回数**以上**」だから。
    /// `0` は「確認しない」で、これが効かないと閾値を消せない。
    #[test]
    fn the_confirmation_gate_counts_launches_not_targets() {
        let mut state = local_state();

        // (説明, 閾値, チェック件数, 反復するか, 確認するか)
        let cases = [
            ("閾値ちょうど", Some(3), 3, true, true),
            ("閾値の 1 つ手前", Some(4), 3, true, false),
            ("閾値を超える", Some(2), 3, true, true),
            ("0 は確認しない", Some(0), 3, true, false),
            // 反復しない登録は起動 1 回。件数が伸びても 1 プロセスなので訊かない
            // （`$MF` へ関門を掛けるかは #1371 で別 Issue と判断済み）。
            ("$MF は件数が伸びても 1 回", Some(2), 5, false, false),
            ("未設定は既定の 10 回", None, 3, true, false),
        ];

        for (desc, threshold, checked, repeats, expects_confirm) in cases {
            let entry = if repeats {
                per_item_entry("変換", "$F")
            } else {
                entry("まとめて", "tool.exe", "$MF")
            };
            set_user_commands_with_threshold(&mut state, vec![entry], threshold);
            let names: Vec<String> = (0..checked).map(|i| format!("f{i}.txt")).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            check_items(&mut state, &refs);

            let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
                panic!("{desc}: 起動できるべき");
            };
            assert_eq!(plan.needs_confirm(), expects_confirm, "{desc}");
        }
    }

    /// 既定（設定を書いていない環境）でも、10 回以上なら訊く（#1345 / #1371）。
    ///
    /// 上の表の「未設定は既定の 10 回」は**訊かない側**しか見ていない。既定の値そのものを
    /// 定数から取らずに書き写すと、既定を変えたときにこの行だけが古い値で緑のまま残る。
    #[test]
    fn the_default_threshold_still_asks_for_a_large_repeat() {
        use crate::domain::config::DEFAULT_LAUNCH_CONFIRM_THRESHOLD;

        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F")]);
        let names: Vec<String> = (0..DEFAULT_LAUNCH_CONFIRM_THRESHOLD)
            .map(|i| format!("f{i}.txt"))
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        check_items(&mut state, &refs);

        let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
            panic!("起動できるべき");
        };
        assert_eq!(
            plan.launch_count(),
            DEFAULT_LAUNCH_CONFIRM_THRESHOLD as usize
        );
        assert!(plan.needs_confirm(), "既定の閾値ちょうどなら訊く");
    }

    /// 割った結果が 0 件なら、無反応ではなく理由を返す（#1345）。
    ///
    /// **`$F` があるのに `$MF` が空**という状態を作るのが要点。`run_action` の可否判定は
    /// 「実際に使っているマクロ」しか見ないので、`$F` だけを使う `per_item` 登録はここを
    /// 素通りできてしまう。素通りすると `run_plan` が 0 回ループして**トーストも出ず完全に
    /// 無反応**になり、「キーが効かない」のか「そういう仕様」なのか区別が付かない。
    ///
    /// 作り方は `..` **だけ**にチェックを付け、カーソルは通常行に置く——
    /// [`Pane::get_selected_file_items`] は `..` を中央で落とす（#1274）ので `$MF` は空、
    /// [`NavigationController::get_focused_item`] はカーソル行を見るので `$F` は埋まる。
    ///
    /// **この状態は実 UI からは作れない**（チェックの入口が全部 `..` を保護している）。
    /// ここはビューの層を飛ばして `Pane` の契約の側から組んでいるので、測っているのは
    /// 「`itemviews` の保護が将来外れても、こちらが無反応にならないこと」である。
    ///
    /// [`Pane::get_selected_file_items`]: crate::presentation::components::pane::Pane::get_selected_file_items
    #[test]
    fn a_repeat_over_nothing_reports_a_reason_instead_of_doing_nothing() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F")]);

        let mock = crate::tests::mocks::MockListView::new();
        mock.model_items.lock().unwrap().push(parent_dir_item());
        mock.model_items.lock().unwrap().push(file_item("a.txt"));
        *mock.item_count.lock().unwrap() = 2;
        // チェックは `..` の行だけ。カーソルは通常行。
        *mock.checked_indices.lock().unwrap() = vec![0];
        *mock.selected_index.lock().unwrap() = Some(1);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

        // 前提（この状態が本当に「$F あり・$MF 空」であること）を先に固定する。
        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.focused, Some(item_path("a.txt")), "$F は埋まる");
        assert!(values.marked.is_empty(), "$MF は空");

        assert_eq!(
            action_at(&state, 0),
            Some(RunAction::Warn(UserCommandBlocked::Missing(
                CommandMacro::Marked
            ))),
            "0 回起動して成功、にはしない"
        );
    }

    /// 件数の関門を**入口から**通す（#1345 / #1957）。
    ///
    /// 上の表は `run_action` の戻り値しか見ておらず、`run_entry` の「投函してから訊く」枝は
    /// 1 度も走らない——あの枝を丸ごと削っても表は緑のままで、**安全装置が無言で消えて
    /// 承認なしに N プロセスが起動する**（#1961 の「配送先を直に叩くテストは通らない＝
    /// 入口から通す」がそのまま当てはまる）。そこで `with_modal_pump` で投函から配送まで
    /// 製品の経路を回し、`MockDialogService` に答えさせる。
    ///
    /// 見るのは `confirm_calls`——**「呼ばれて拒否された」と「呼ばれなかった」を戻り値では
    /// 区別できない**ので、開いたこと自体を呼び出し列で観測する。文言に載る件数まで見るのは、
    /// 投函と配送のあいだで計画がすり替わっていないことの確認である。
    ///
    /// 起動そのものはここでは観測しない（テストの `WindowState` は `toast_manager` を持たず、
    /// 実在しない実行ファイルの起動失敗は何も残さない）。承認後に走る中身は
    /// [`first_failure`](UserCommandController::first_failure) の表が受け持つ。
    #[test]
    fn the_confirmation_gate_is_reached_from_the_entry_point() {
        use crate::tests::modal_pump::with_modal_pump;
        crate::tests::i18n::init_i18n();

        let dialogs = crate::tests::mocks::MockDialogService::new();
        let confirm_calls = dialogs.confirm_calls.clone();
        // 1 回目（閾値未満）は訊かれない想定。2 回目の答えとして「いいえ」を積む。
        dialogs.confirm_results.lock().unwrap().push_back(false);

        let mut state = local_state();
        state.services.dialog_service = Arc::new(dialogs);

        // (説明, 閾値, 期待する確認回数)
        for (desc, threshold, expected_calls) in
            [("閾値未満は訊かない", 4, 0), ("閾値以上は訊く", 3, 1)]
        {
            set_user_commands_with_threshold(
                &mut state,
                vec![per_item_entry("変換", "$F")],
                Some(threshold),
            );
            check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
            let entry = UserCommandController::config(&state).user_commands()[0].clone();
            with_modal_pump(&mut state, |s, w| {
                UserCommandController::run_entry(s, entry, MacroTarget::ActivePane, w);
            });
            assert_eq!(
                confirm_calls.lock().unwrap().len(),
                expected_calls,
                "{desc}"
            );
        }

        let calls = confirm_calls.lock().unwrap();
        let (_, message) = &calls[0];
        assert!(message.contains('3'), "文言に起動回数が載るべき: {message}");
    }

    /// `$I` は尋ねる前に値が無いので、可否判定で止めず、計画に入力の要否を載せる（#1537）。
    /// 初期値はカーソル項目の名前。`$I` を使わない登録には載らない。
    #[test]
    fn input_macro_does_not_block_and_plans_a_prompt() {
        crate::tests::i18n::init_i18n();
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![
                entry("尋ねる", "tool.exe", "$I"),
                entry("尋ねない", "tool.exe", "$F"),
            ],
        );
        focus_item(&mut state, file_item("a.txt"));

        match action_at(&state, 0) {
            Some(RunAction::Launch(plan)) => {
                let prompt = plan.prompt.as_ref().expect("$I は入力を尋ねるはず");
                assert_eq!(prompt.initial, "a.txt");
                assert!(prompt.title.contains("尋ねる"), "{}", prompt.title);
                assert!(plan.needs_dialog());
            }
            other => panic!("$I だけの登録は起動計画になるはず: {other:?}"),
        }
        match action_at(&state, 1) {
            Some(RunAction::Launch(plan)) => {
                assert_eq!(plan.prompt, None);
                assert!(!plan.needs_dialog());
            }
            other => panic!("起動できるはず: {other:?}"),
        }
    }

    /// `per_item` で割っても、`$I` の初期値は**カーソル行**の名前（#1537 自己レビュー medium）。
    ///
    /// 割った後の値から取ると、各要素の `focused` はチェック項目 1 件ずつなので、カーソル行
    /// ではなく 1 件目のチェック項目の名前が出る。カーソルをチェック項目と別の行に置かないと
    /// 両者が一致してしまい測れないので、カーソルは 3 行目・チェックは 1〜2 行目にする。
    #[test]
    fn the_input_prompt_starts_from_the_cursor_row_even_when_split_per_item() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F $I")]);
        let mock = crate::tests::mocks::MockListView::new();
        for name in ["b.txt", "c.txt", "a.txt"] {
            mock.model_items.lock().unwrap().push(file_item(name));
        }
        *mock.item_count.lock().unwrap() = 3;
        *mock.checked_indices.lock().unwrap() = vec![0, 1];
        *mock.selected_index.lock().unwrap() = Some(2);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

        let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
            panic!("起動計画になるはず");
        };
        assert_eq!(plan.launch_count(), 2, "チェック 2 件ぶんに割れている前提");
        assert_eq!(
            plan.prompt.as_ref().map(|prompt| prompt.initial.as_str()),
            Some("a.txt")
        );
    }

    /// 2 ペインでは逆ペインのカーソル項目・チェック項目が `$OF` / `$MO` の値になる（#1537）。
    #[test]
    fn other_pane_items_supply_other_macros() {
        let mut state = local_state();
        push_second_pane(&mut state);
        // 逆ペイン（1）: x / y をチェック、カーソルは先頭。
        let mock = crate::tests::mocks::MockListView::new();
        for name in ["x.txt", "y.txt"] {
            mock.model_items.lock().unwrap().push(file_item(name));
        }
        *mock.item_count.lock().unwrap() = 2;
        *mock.checked_indices.lock().unwrap() = vec![0, 1];
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(mock));

        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.other_focused, Some(item_path("x.txt")));
        assert_eq!(
            values.other_marked,
            vec![item_path("x.txt"), item_path("y.txt")]
        );
        // ツリー起点でも逆ペインはその基準 pane から数える。
        let tree = MacroTarget::TreeNode(crate::domain::virtual_path::VirtualPath::from_physical(
            PathBuf::from("C:\\"),
        ));
        let values = UserCommandController::macro_values(&state, 0, &tree);
        assert_eq!(values.other_focused, Some(item_path("x.txt")));

        // 逆ペインのカーソルが `..` なら $OF は無い。
        let mock = crate::tests::mocks::MockListView::new();
        mock.model_items.lock().unwrap().push(parent_dir_item());
        *mock.item_count.lock().unwrap() = 1;
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(mock));
        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.other_focused, None);
    }

    /// 1 ペイン表示では逆ペインの項目が無い（#1537）。
    #[test]
    fn other_pane_items_are_empty_in_single_pane_mode() {
        let mut state = local_state();
        focus_item(&mut state, file_item("a.txt"));
        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.other_focused, None);
        assert!(values.other_marked.is_empty());
    }

    /// `$I` の入力は入口から届き、入力 → 件数確認の順に 1 回ずつ訊く。入力のキャンセルは
    /// 件数確認へ進まない（#1537）。
    #[test]
    fn the_input_prompt_is_reached_from_the_entry_point() {
        use crate::tests::modal_pump::with_modal_pump;

        // (説明, 入力の答え, 期待する確認回数)。入力は毎回 1 回だけ尋ねられる。
        for (desc, answer, expected_confirms) in [
            ("入力したら件数確認へ進む", Some("x".to_string()), 1),
            ("入力をキャンセルしたら件数確認へ進まない", None, 0),
        ] {
            let dialogs = crate::tests::mocks::MockDialogService::new();
            let input_calls = dialogs.input_calls.clone();
            let confirm_calls = dialogs.confirm_calls.clone();
            dialogs.input_results.lock().unwrap().push_back(answer);
            dialogs.confirm_results.lock().unwrap().push_back(false);

            let mut state = local_state();
            state.services.dialog_service = Arc::new(dialogs);
            set_user_commands_with_threshold(
                &mut state,
                vec![per_item_entry("変換", "$F $I")],
                Some(3),
            );
            check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
            let entry = UserCommandController::config(&state).user_commands()[0].clone();
            with_modal_pump(&mut state, |s, w| {
                UserCommandController::run_entry(s, entry, MacroTarget::ActivePane, w);
            });
            assert_eq!(
                input_calls.lock().unwrap().len(),
                1,
                "{desc}: 入力は 1 回だけ"
            );
            assert_eq!(
                confirm_calls.lock().unwrap().len(),
                expected_confirms,
                "{desc}"
            );
        }
    }

    /// 途中の失敗で止めず、返すのは**最初の失敗だけ**（#1345）。
    ///
    /// 数え上げまで見るのが肝。`filter_map(Result::err).next()` のような遅延の書き方は
    /// **戻り値が同じまま残りの起動を飛ばす**ので、返り値だけを見ていると通ってしまう
    /// （実機では「3 件マークして 2 件目で失敗すると 3 件目が起動しない」になる）。
    #[test]
    fn every_launch_is_attempted_and_only_the_first_failure_is_reported() {
        use std::cell::Cell;

        let attempted = Cell::new(0usize);
        let results = [
            Ok(()),
            Err(UserCommandError::LaunchFailed),
            Err(UserCommandError::Missing(CommandMacro::FullPath)),
            Ok(()),
        ];
        let reason = UserCommandController::first_failure(results.into_iter().inspect(|_| {
            attempted.set(attempted.get() + 1);
        }));

        assert_eq!(attempted.get(), 4, "失敗の後も残りを起動し続けるべき");
        assert_eq!(
            reason,
            Some(UserCommandBlocked::LaunchFailed),
            "2 番目（最初の失敗）の理由を返すべき"
        );

        // 全部成功なら通知しない。
        assert_eq!(
            UserCommandController::first_failure([Ok(()), Ok(())].into_iter()),
            None
        );
        // 1 件も無ければ（起動 0 回の計画は作らないが）当然 `None`。
        assert_eq!(
            UserCommandController::first_failure(std::iter::empty()),
            None
        );
    }

    /// ツリーから起動した `per_item` の登録は、押したノード 1 件だけを対象にする（#1735）。
    ///
    /// ツリーに複数チェックは無いので、`$MF` をノード 1 件へ落とす既存の規則がそのまま
    /// 起動回数 1 になる。ここが一覧のチェック集合を見に行くと、**押していないフォルダーの
    /// 中身**に対して N 回起動する（#1103 / #1113 と同型）。
    #[test]
    fn a_tree_target_repeats_only_over_the_node_itself() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F")]);
        check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);

        assert_eq!(
            launch_paths(action_at_for(&state, 0, &tree_node("C:\\work"))),
            vec![PathBuf::from("C:\\work")],
            "一覧のチェックではなく押したノード 1 件"
        );
    }

    // ===== 対象のファイル名による絞り込み（#1358、`patterns`）=====

    /// `patterns` を指定した登録 1 件。
    fn filtered(name: &str, patterns: &str) -> UserCommandConfig {
        UserCommandConfig {
            patterns: Some(patterns.to_string()),
            ..entry(name, "tool.exe", "")
        }
    }

    /// `patterns` を書いていない登録は**常に出る**（#1358 以前の設定が無変更で動く）。
    #[test]
    fn entries_without_patterns_are_always_listed() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("いつでも", "tool.exe", "")]);

        for target in [Some("a.txt"), Some("b.png"), None] {
            assert_eq!(
                shown(UserCommandController::launcher_action(
                    &cfg(&state),
                    &named(target)
                )),
                Some((vec![(menu::USER_CMD_FIRST, "いつでも".to_string())], 0)),
                "target = {target:?}"
            );
        }
    }

    /// `patterns` を書いた登録は一致した名前のときだけ出る。対象が無ければ出ない。
    #[test]
    fn entries_with_patterns_are_listed_only_for_matching_targets() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![filtered("画像", "*.png;*.jpg")]);

        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &named(Some("photo.png"))
            )),
            Some((vec![(menu::USER_CMD_FIRST, "画像".to_string())], 0))
        );
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NoneForTarget),
            "一致しなければ「未登録」ではなく「一致しない」で断る"
        );
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&state), &named(None)),
            LauncherAction::Warn(UserCommandBlocked::NoneForTarget),
            "カーソル行が無ければ絞り込みつきの登録は出ない"
        );
    }

    /// 登録が 1 件も無い場合と、どれも一致しない場合は**別の理由**にする。
    ///
    /// 畳むと、絞り込みを書いている利用者に「登録されていません」という事実と違う案内が出て、
    /// 直しに行く先（登録を足すのか、`patterns` を直すのか）も変わる。
    #[test]
    fn nothing_registered_and_nothing_matching_are_different_reasons() {
        let mut empty = local_state();
        set_user_commands(&mut empty, vec![]);
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&empty), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NotConfigured)
        );

        let mut filtered_out = local_state();
        set_user_commands(&mut filtered_out, vec![filtered("画像", "*.png")]);
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&filtered_out), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NoneForTarget)
        );
    }

    /// **絞り込みで前の登録が消えても、id は掲載した行を指す**（#1440 と同型の事故）。
    ///
    /// ランチャーは以前「`config.user_commands()` での位置」で id を振っており、絞り込みが
    /// 無いあいだは表示順とたまたま一致していた。#1358 で絞り込みが入ると一致しなくなり、
    /// 利用者が見てクリックした名前とは**別の外部プロセスが起動する**。id を起動側へ通して、
    /// 指す先が掲載した登録と同じであることまで見る（数値だけを見ると、掲載側と解決側を
    /// 同じ間違いで書いたときに緑のまま通る）。
    #[test]
    fn filtering_does_not_shift_the_launcher_command_ids() {
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![
                filtered("画像だけ", "*.png"),
                entry("いつでも", "notepad.exe", "$F"),
            ],
        );

        let LauncherAction::Show(entries) =
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt")))
        else {
            panic!("絞り込みを通る登録があるので出るはず");
        };
        let items = entries.items();
        assert_eq!(
            items,
            vec![(menu::USER_CMD_FIRST, "いつでも".to_string())],
            "絞り込みで 1 件目が消えたので、残った 1 件が先頭の slot を取る"
        );

        // id → 登録の解決は選択後に実際に通る `entry_for_command_id` そのものを使う。
        let selected = entries
            .entry_for_command_id(items[0].0)
            .expect("id が指す登録を引けるはず");
        assert_eq!(selected.display_name(), Some("いつでも"));
    }

    /// **一致する登録が帯の上限より後ろにあっても到達できる**（PR #1923 レビュー P3）。
    ///
    /// 以前は上限の判定が絞り込みより先に効いており、上限（64 件）ぶんの登録がどれも一致
    /// しない設定では `items` が空のまま `dropped > 0` になり、`Shift+X` が**区切り線と
    /// 「N 件は載せられません」だけの、実行できる項目が 1 つも無いポップアップ**になった。
    /// 右クリックメニューは同じ登録を黙って落としていた。
    #[test]
    fn a_matching_entry_past_the_band_is_still_reachable() {
        let mut state = local_state();
        let mut registrations: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| filtered(&format!("画像{i}"), "*.png"))
            .collect();
        registrations.push(entry("末尾のテキスト", "notepad.exe", "$F"));
        set_user_commands(&mut state, registrations);

        let LauncherAction::Show(entries) =
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt")))
        else {
            panic!("一致する登録が 1 件あるので出るはず");
        };
        let items = entries.items();
        assert_eq!(
            items,
            vec![(menu::USER_CMD_FIRST, "末尾のテキスト".to_string())],
            "上限より後ろでも、絞り込みを通れば先頭の slot に載る"
        );
        assert_eq!(entries.dropped(), 0, "載りきらなかった一致登録は無い");
        assert_eq!(
            entries
                .entry_for_command_id(items[0].0)
                .and_then(|e| e.display_name().map(str::to_string)),
            Some("末尾のテキスト".to_string())
        );
    }

    /// 一致する登録が上限を超えるときだけ `dropped` が立つ（数えるのは**一致した登録**だけ）。
    #[test]
    fn only_matching_entries_are_counted_as_dropped() {
        let mut state = local_state();
        let mut registrations: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| filtered(&format!("画像{i}"), "*.png"))
            .collect();
        registrations.push(filtered("画像あふれ", "*.png"));
        // `patterns` を書かない登録はどの対象にも一致する＝両方の数に入ってしまうので、
        // ここは「テキストにだけ一致する登録」にする。
        registrations.push(filtered("テキスト", "*.txt"));
        set_user_commands(&mut state, registrations);

        let LauncherAction::Show(entries) =
            UserCommandController::launcher_action(&cfg(&state), &named(Some("photo.png")))
        else {
            panic!("一致する登録があるので出るはず");
        };
        assert_eq!(entries.items().len(), menu::USER_CMD_CAPACITY);
        assert_eq!(entries.dropped(), 1, "一致した 65 件のうち 1 件が載らない");

        // 一致しない 64 件は「載りきらなかった」に数えない。
        let LauncherAction::Show(text) =
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt")))
        else {
            panic!("テキスト向けの登録があるので出るはず");
        };
        assert_eq!(text.dropped(), 0);
    }

    /// 右クリックメニューも同じ絞り込みを通る（`patterns` を書いた登録は一致時だけ出る）。
    #[test]
    fn the_context_menu_applies_the_same_filter() {
        let config = with(vec![
            UserCommandConfig {
                patterns: Some("*.png".to_string()),
                ..scoped("画像", &["item"])
            },
            scoped("いつでも", &["item"]),
        ]);

        let names = |target: Option<&str>| {
            UserCommandController::context_menu_entries(
                &config,
                ContextMenuScope::Item,
                &named(target),
            )
            .items()
            .into_iter()
            .map(|(_, name)| name)
            .collect::<Vec<_>>()
        };
        assert_eq!(names(Some("photo.png")), vec!["画像", "いつでも"]);
        assert_eq!(names(Some("a.txt")), vec!["いつでも"]);
        assert_eq!(
            names(None),
            vec!["いつでも"],
            "対象が決まらない余白では絞り込みつきの登録を出さない"
        );
    }

    /// 読めないパターン（空白のみ）は**絞り込みなし**として扱う。
    ///
    /// ここで落とすと、打ち間違えた瞬間に登録がどこからも消えて直す手掛かりが無くなる。
    #[test]
    fn an_unusable_pattern_does_not_hide_the_entry() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![filtered("空白のみ", "   ")]);

        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &named(Some("a.txt"))
            )),
            Some((vec![(menu::USER_CMD_FIRST, "空白のみ".to_string())], 0))
        );
    }

    // ===== 項目のメタデータ条件による絞り込み（#1736、`when`）=====

    fn sized_item(name: &str, size: u64) -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            crate::domain::FileType::File,
            size,
            None,
            0,
        )
    }

    /// `when` を持つ登録は**選択項目の全件**が一致したときだけ出る（1 件でも不一致なら出ない）。
    #[test]
    fn when_filters_on_every_selected_item() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![conditioned("画像だけ", "type:image")]);

        check_items(&mut state, &["a.png", "b.txt"]);
        let get_selected =
            || state.ui.pane_manager.panes[0].get_selected_file_items_with_metadata();
        let target = MenuTarget::selection(None, &get_selected);
        assert!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            ))
            .is_none(),
            "混在なら 1 件でも不一致なので出ないはず"
        );

        check_items(&mut state, &["a.png", "c.png"]);
        let get_selected =
            || state.ui.pane_manager.panes[0].get_selected_file_items_with_metadata();
        let target = MenuTarget::selection(None, &get_selected);
        assert!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            ))
            .is_some(),
            "全件一致なら出るはず"
        );
    }

    /// `patterns`（表示名）と `when`（メタデータ）は別欄で **AND**。
    #[test]
    fn when_and_patterns_both_apply() {
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![UserCommandConfig {
                patterns: Some("*.png".to_string()),
                when: Some("size:>1KB".to_string()),
                ..entry("組み合わせ", "tool.exe", "")
            }],
        );

        // 名前は一致するがサイズが不一致。
        check_items(&mut state, &["a.png"]);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new({
            let mock = crate::tests::mocks::MockListView::new();
            mock.model_items
                .lock()
                .unwrap()
                .push(sized_item("a.png", 10));
            *mock.item_count.lock().unwrap() = 1;
            *mock.checked_indices.lock().unwrap() = vec![0];
            mock
        }));
        let get_selected =
            || state.ui.pane_manager.panes[0].get_selected_file_items_with_metadata();
        let target = MenuTarget::selection(Some("a.png".to_string()), &get_selected);
        assert!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            ))
            .is_none(),
            "名前は一致してもサイズが不一致なら出ない"
        );

        // 名前が不一致だがサイズは一致。
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new({
            let mock = crate::tests::mocks::MockListView::new();
            mock.model_items
                .lock()
                .unwrap()
                .push(sized_item("a.txt", 5000));
            *mock.item_count.lock().unwrap() = 1;
            *mock.checked_indices.lock().unwrap() = vec![0];
            mock
        }));
        let get_selected =
            || state.ui.pane_manager.panes[0].get_selected_file_items_with_metadata();
        let target = MenuTarget::selection(Some("a.txt".to_string()), &get_selected);
        assert!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            ))
            .is_none(),
            "サイズは一致しても名前が不一致なら出ない"
        );

        // 両方一致。
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new({
            let mock = crate::tests::mocks::MockListView::new();
            mock.model_items
                .lock()
                .unwrap()
                .push(sized_item("a.png", 5000));
            *mock.item_count.lock().unwrap() = 1;
            *mock.checked_indices.lock().unwrap() = vec![0];
            mock
        }));
        let get_selected =
            || state.ui.pane_manager.panes[0].get_selected_file_items_with_metadata();
        let target = MenuTarget::selection(Some("a.png".to_string()), &get_selected);
        assert!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            ))
            .is_some(),
            "両方一致すれば出る"
        );
    }

    /// 対象が無ければ `when` を持つ登録は出ない。`when` を持たない登録は影響を受けない。
    #[test]
    fn when_hides_entry_without_items() {
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![
                conditioned("条件あり", "type:file"),
                entry("いつでも", "tool.exe", ""),
            ],
        );

        // 対象そのものが無い（余白）。
        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &MenuTarget::none()
            )),
            Some((vec![(menu::USER_CMD_FIRST, "いつでも".to_string())], 0)),
            "条件を持つ登録だけ出ない"
        );

        // 選択集合が空。
        let empty = || Vec::new();
        let target = MenuTarget::selection(None, &empty);
        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            )),
            Some((vec![(menu::USER_CMD_FIRST, "いつでも".to_string())], 0)),
            "選択が空でも条件を持つ登録だけ出ない"
        );
    }

    /// I/O トークンだけの `when`（`content:` 等）は解析結果が空になり、絞り込みなしとして扱う。
    #[test]
    fn when_with_only_dropped_tokens_is_no_filter() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![conditioned("落ちるだけ", "content:x")]);

        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &MenuTarget::none()
            )),
            Some((vec![(menu::USER_CMD_FIRST, "落ちるだけ".to_string())], 0)),
            "対象が無くても絞り込みなしとして出る"
        );
    }

    /// ツリー・タブが指す「場所」は名前と種類（フォルダー）だけで照合する。
    #[test]
    fn place_target_evaluates_name_and_kind_only() {
        let scoped_when = |when: &str| UserCommandConfig {
            when: Some(when.to_string()),
            ..scoped("対象", &["tree"])
        };

        let shows = |when: &str, name: Option<&str>| {
            let config = with(vec![scoped_when(when)]);
            !UserCommandController::context_menu_entries(
                &config,
                ContextMenuScope::Tree,
                &MenuTarget::place(name.map(str::to_string)),
            )
            .is_empty()
        };

        assert!(shows("type:folder", Some("docs")), "種類だけの条件は出る");
        assert!(!shows("size:>1KB", Some("docs")), "size を含む条件は出ない");
        assert!(
            !shows("type:image", Some("docs")),
            "場所は常にフォルダーとして合成するので type:image には一致しない"
        );
        assert!(
            !shows("*.x", None),
            "名前が取れない対象に名前条件があると出ない"
        );
        assert!(
            shows("type:folder", None),
            "名前条件が無ければ名前が取れなくても出る"
        );
    }

    /// 幅 `w` を走査済みとして持つメタデータキー（#2578 のテスト用）。
    fn scanned_width(w: u32) -> MetadataKey {
        MetadataKey::Scanned(Some(
            crate::domain::item_metadata::MetadataSortValues::from(std::sync::Arc::new(
                crate::domain::item_metadata::ItemMetadata {
                    width: Some(w),
                    ..Default::default()
                },
            )),
        ))
    }

    fn png(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::File,
            1,
            None,
            0,
        )
    }

    /// `when` のメタデータ条件は、選択項目の**走査済みの値**で評価する（#2578）。全件が満たせば
    /// 出て、1 件でも満たさなければ出ない。
    ///
    /// 落ちる条件: `matches_condition` が `ItemCondition::parse` のままメタデータ条件を落とす
    /// （条件が空になり常に出る）／値を渡さず `matches` で評価する（常に出ない）。
    #[test]
    fn when_metadata_evaluates_scanned_selection() {
        let config = with(vec![conditioned("大きい画像", "width:>1000")]);
        let both_wide = || {
            vec![
                (png("a.png"), scanned_width(2000)),
                (png("b.png"), scanned_width(1500)),
            ]
        };
        let target = MenuTarget::selection(None, &both_wide);
        assert!(
            shown(UserCommandController::launcher_action(&config, &target)).is_some(),
            "全件が条件を満たすので出るはず"
        );

        let one_narrow = || {
            vec![
                (png("a.png"), scanned_width(2000)),
                (png("b.png"), scanned_width(10)),
            ]
        };
        let target = MenuTarget::selection(None, &one_narrow);
        assert!(
            shown(UserCommandController::launcher_action(&config, &target)).is_none(),
            "1 件でも満たさなければ出ないはず"
        );
    }

    /// 未走査・値なしの項目ではメタデータ条件を確かめられないので、その登録は出さない（#2578。
    /// メニューを開くたびに走査は起こさない）。
    ///
    /// 落ちる条件: 未走査を一致扱いにする（確かめていないのに掲載する）。
    #[test]
    fn when_metadata_hides_when_unscanned() {
        let config = with(vec![conditioned("大きい画像", "width:>1000")]);
        let unscanned = || vec![(png("a.png"), MetadataKey::Unscanned)];
        let target = MenuTarget::selection(None, &unscanned);
        assert!(
            shown(UserCommandController::launcher_action(&config, &target)).is_none(),
            "未走査なら出ないはず"
        );
        let no_value = || vec![(png("a.png"), MetadataKey::Scanned(None))];
        let target = MenuTarget::selection(None, &no_value);
        assert!(
            shown(UserCommandController::launcher_action(&config, &target)).is_none(),
            "値なしでも出ないはず"
        );
    }

    /// `when` を持つ候補が無ければ選択集合を取るクロージャは 1 度も呼ばれない。
    /// 持つ候補が複数あっても、取得は 1 回だけ（`OnceCell` で共有）。
    #[test]
    fn selection_is_not_collected_without_when() {
        let calls = std::cell::Cell::new(0usize);
        let get_selected = || {
            calls.set(calls.get() + 1);
            Vec::new()
        };

        let config = with(vec![
            scoped("いつでも1", &["item"]),
            scoped("いつでも2", &["item"]),
        ]);
        let target = MenuTarget::selection(None, &get_selected);
        let _ =
            UserCommandController::context_menu_entries(&config, ContextMenuScope::Item, &target);
        assert_eq!(calls.get(), 0, "when を持つ候補が無ければ呼ばれないはず");

        let config = with(vec![
            UserCommandConfig {
                when: Some("type:file".to_string()),
                ..scoped("条件1", &["item"])
            },
            UserCommandConfig {
                when: Some("type:file".to_string()),
                ..scoped("条件2", &["item"])
            },
        ]);
        let target = MenuTarget::selection(None, &get_selected);
        let _ =
            UserCommandController::context_menu_entries(&config, ContextMenuScope::Item, &target);
        assert_eq!(calls.get(), 1, "候補が複数でも取得は 1 回だけのはず");
    }
}
