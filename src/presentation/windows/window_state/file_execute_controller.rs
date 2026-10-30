use super::{WindowState, layout_controller::LayoutController};
use crate::domain::error::AppError;
use crate::domain::shortcut::ShortcutTarget;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::NavigationController;
use std::path::Path;
use windows::Win32::Foundation::HWND;

/// リンク項目（`.lnk` / `.url`）を実行したときの行き先（#1054 / #1055 / #1062）。
///
/// 参照先の解決（Win32 依存・ファイル読み取り）と、解決結果に対する UI の振る舞いを分ける
/// ための中間表現。`.lnk` のローカル参照先も `.url` のクラウド参照先も同じ表現に載るよう、
/// 遷移先は物理パスではなく [`VirtualPath`] で持つ。
#[derive(Debug)]
enum LinkOpen {
    /// アクティブペインをこの場所へ遷移させる。
    Navigate(VirtualPath),
    /// 確定済みの URI を外部（デスクトップ Office ／ブラウザー）で開く（#1063）。
    OpenUri(String),
    /// 解決後のローカル参照先パスを実行する（#1062）。リンク項目自体がシェルへ渡せない
    /// FS（クラウド等）にあるときの経路。
    ExecuteLocal(std::path::PathBuf),
    /// 従来経路（リンク項目自体を、置き場所の FS の能力どおりに開く）を続行する。
    /// ローカルならシェル実行、クラウドならブラウザー／Office URI（#1062 以前は前者だけだった）。
    OpenDirectly,
    /// シンボリックリンクの行そのものを**フォルダー行として**開く（#2879）。行き先の導出は
    /// フォルダー行と同じ入口（`open_directory_listing_item`）が持つ。
    EnterLinkedDirectory,
    /// 開く先へ到達できない旨を通知して終わる。
    Report(AppError),
}

/// `V`（登録ビューアーで開く、#855）を押したときに実際に何が起きるか。
///
/// プロセス起動を伴わない判定部分をここへ切り出し、表として検証できるようにする
/// （拒否の 3 条件はどれも「無反応にしない」ことが受け入れ条件なので、取りこぼしは
/// 実機でしか気付けない）。
#[derive(Debug, PartialEq, Eq)]
enum ViewerAction {
    /// このコマンドライン前置きとパスでビューアーを起動する。
    Launch {
        command: String,
        path: std::path::PathBuf,
    },
    /// 一致した行が**開き先を 2 件以上**持つので、実行時に選ばせる（#1919）。
    ///
    /// `X` / Enter 側（[`OpenRuleAction::Choose`]）とまったく同じ意味にしてある。器が違っても
    /// 行の読み方は 1 つ、という共有型の前提を `V` だけ破ると、同じ編集ダイアログで足した
    /// 2 件目が片方でしか効かない。
    Choose {
        candidates: Vec<String>,
        path: std::path::PathBuf,
    },
    /// 起動できない理由をトーストで知らせる。
    Warn(ViewerBlocked),
    /// 対象そのものが無い（フォーカス行なし）。コマンドは無効化済みなので黙って戻る。
    Nothing,
}

/// ビューアーを起動できない理由（#855 / #1384）。
///
/// 判定順は「利用者が次に取れる行動が最短になる順」にする。未登録を最初に見るのは、
/// フォルダーにカーソルがある状態で押したときに「フォルダーは開けません」→ ファイルへ移動 →
/// 「ビューアーが未登録です」と 2 段で気付かせるより、最初から設定へ誘導したほうが早いため。
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum ViewerBlocked {
    /// 設定にビューアーアプリが登録されていない（振り分けもフォールバックも 0 件）。
    NotConfigured,
    /// 対象がフォルダー（閲覧専用アプリに渡す意味が無い）。
    IsDirectory,
    /// 外部プロセスへ渡せる実体パスが無い（クラウド／アーカイブ／疑似 FS／ごみ箱）。
    /// 検索結果（`search://`）の項目は実ローカルファイルなのでここには落ちない（#1278）。
    NotLocal,
    /// 振り分け（#1384）は登録されているが、この名前に一致する行が無く、フォールバックの
    /// `[viewer] command` も未登録。
    ///
    /// **[`NotConfigured`](Self::NotConfigured) へ畳まない。** 振り分けを登録している利用者に
    /// 「ビューアーが登録されていません」と出すのは事実と違い、直しに行く先（`command` を
    /// 足すのか、パターンを直すのか）も変わる。
    NoRuleMatched,
    /// 組み立てたコマンドラインが `CreateProcessW` の長さ上限を超える（#1490 の規約）。
    ///
    /// 起動を試みてはいけない。試みると失敗が [`AppError::ExternalOpenFailed`] になり、
    /// 前置きを差し込んだ「対応するアプリがインストールされているか確認してください」という
    /// **原因の違う案内**が出る。
    TooLong,
}

/// `X` / Enter で項目を開くとき、`[[open_rules]]`（#1358）が何を決めたか。
///
/// **この表は Windows の関連付けを置き換えるのではなく、上から被せるだけ**である。したがって
/// 既定は [`Fallthrough`](Self::Fallthrough)——一致する行が無いときも、外部プロセスへ渡せない
/// 項目のときも、#1358 以前とまったく同じ経路（置き場所の FS の能力どおり）へ落ちる。
///
/// [`ViewerAction`] と違い「未登録」に相当する枝を持たないのは、落ちる先が設定ではなく OS
/// だから。振り分けを 1 件も書いていない利用者に知らせることは何も無い。
#[derive(Debug, PartialEq, Eq)]
enum OpenRuleAction {
    /// 一致した行の前置きで起動する。
    Launch(String),
    /// 一致した行が**開き先を 2 件以上**持つので、実行時に選ばせる（#1919）。
    ///
    /// 並びは登録順そのままで、これがメニューの並びになる。長さ超過の判定を**ここでしない**
    /// のは、候補ごとに結果が違ううえ、並べる前に落とすと「登録したはずのアプリがメニューに
    /// 出ない」という原因の読み取れない消え方になるため（判定は選択後、`open_with_menu`）。
    Choose(Vec<String>),
    /// 一致はしたが、組み立てたコマンドラインが `CreateProcessW` の長さ上限を超える。
    ///
    /// **関連付けへ落とさずトーストで知らせる。** 落とすと「振り分けを書いたのに既定のアプリで
    /// 開いた」という、設定が効いていないのと区別の付かない結果になる（`V` の
    /// [`ViewerBlocked::TooLong`] と同じ理由で、起動を試みてもいけない——失敗が
    /// [`AppError::ExternalOpenFailed`] になり、原因の違う案内が出る）。
    TooLong,
    /// 振り分けは効かない。従来どおり置き場所の FS の能力で開く。
    Fallthrough,
}

/// `E`（編集、#1886 / #1490）を押したときに実際に何が起きるか。
///
/// [`ViewerAction`] と同じ理由でプロセス起動を伴わない判定部分を切り出してある（拒否条件は
/// どれも「無反応にしない」ことが受け入れ条件なので、取りこぼしは実機でしか気付けない）。
enum EditAction {
    /// この計画どおりに起動する。
    Launch(EditPlan),
    /// 開けない理由をトーストで知らせる。
    Warn(EditBlocked),
    /// リモートの 1 件を一時フォルダーへ取得して編集する（#1458）。
    Remote(super::remote_edit_controller::RemoteEditRequest),
    /// 対象そのものが無い（フォーカス行なし／選択が空）。コマンドは無効化済みなので黙って戻る。
    Nothing,
}

/// `E` の起動計画（#1490）。
///
/// 件数の関門（[`confirm_from`](Self::confirm_from)）を**計画に載せて**運ぶのは、閾値が
/// config の値だから。副作用側で読み直すと `ConfigStore::load()` が 1 打鍵で 2 回ディスクを
/// 読むうえ、判定と関門が別々の世代の設定を見うる。
pub struct EditPlan {
    /// どう起動するか。
    method: EditLaunch,
    /// 対象がこの件数**以上**なら起動前に確認する。`None` は確認しない（閾値 `0`）。
    confirm_from: Option<usize>,
}

/// `E` の起動方法（#1490）。
///
/// [`Verb`](Self::Verb) が FS を運ぶのは、**どの FS へ渡すかがこの判定そのもの**だから（#857 で
/// `open_directly` が直したのと同じ点）。パスも一緒に運ぶのは、項目のロケーションと FS が
/// 受け取る形が別物だから（#963 / #1318）。
enum EditLaunch {
    /// 設定で明示指定されたエディター（`[editor] command`）。**外側の並びが起動の回数**で、
    /// 内側がその 1 回に渡すパス——`"together"` は 1 回に全件、`"separate"` は 1 件ずつ N 回。
    ///
    /// FS を運ばないのは、この経路が OS のパスを外部プロセスへ直接渡すから。渡せることは
    /// 判定側が `is_same_shell_backend` で確かめてある。
    Editor {
        command: String,
        launches: Vec<Vec<std::path::PathBuf>>,
    },
    /// Windows の `edit` 動詞（明示指定なし、#1886）。`ShellExecuteW` は 1 回に 1 ファイル
    /// しか受け取らないので、対象が複数なら 1 件ずつ投げる。
    Verb {
        targets: Vec<(
            std::sync::Arc<dyn crate::domain::FileSystem>,
            std::path::PathBuf,
        )>,
    },
}

impl EditPlan {
    /// 開こうとしているファイルの件数。関門の判定と文言に使う。
    ///
    /// 数えるのは**ファイルの数**で、起こすプロセスの数ではない。`"together"` の 1 プロセス
    /// でも 500 件を渡してしまえば事故であることに変わりはなく、利用者が確認したいのは
    /// 「何件開くのか」だから。
    fn target_count(&self) -> usize {
        match &self.method {
            EditLaunch::Editor { launches, .. } => launches.iter().map(Vec::len).sum(),
            EditLaunch::Verb { targets } => targets.len(),
        }
    }

    /// 起動前に確認ダイアログを出すべきか。
    fn needs_confirm(&self) -> bool {
        self.confirm_from
            .is_some_and(|threshold| self.target_count() >= threshold)
    }
}

/// `E`（編集）で開けない理由（#1886 / #1490）。
///
/// 複数選択では**1 件でも該当すれば全体を止める**（[`edit_action`](FileExecuteController::edit_action)）
/// ので、ここに載るのは「その 1 件がなぜ開けないか」である。
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum EditBlocked {
    /// 対象がフォルダー（`..` を含む）。複数選択ではフォルダーだけが落ちるので、これになるのは
    /// **1 件も残らなかった**とき。
    IsDirectory,
    /// ごみ箱の中の項目（#1672）。素通しすると削除済みファイルがエディターで開く。
    InRecycleBin,
    /// 置き場所の FS が対象を外部へ渡せない（OS シェルの名前空間を明示指定のエディターへ
    /// 渡そうとした等）。クラウド／接続型／書庫は #1458 で取得して編集する側
    /// （[`EditAction::Remote`]）へ回るので、ここには落ちない。検索結果（`search://`）は
    /// 基底へ委譲されるのでここには落ちない（#1278）。
    ///
    /// **見る条件は開き方で変わる**（#1490）。`edit` 動詞は FS 自身が実行するので
    /// 「OS シェルへパスを渡せるか」（`as_shell_actionable`）で足りるが、明示指定のエディターは
    /// 外部プロセスへ OS のパスを直接渡すので「ローカル実体 FS か」（`is_same_shell_backend`）
    /// まで見る。利用者へ返す文言（「編集で開けるのはローカルファイルだけです」）はどちらでも
    /// 同じなので、理由は 1 つのままにしてある。
    NotShellActionable,
    /// 明示指定のエディターへ渡すコマンドラインが `CreateProcessW` の上限を超える（#1490 の
    /// PR レビュー P2）。`"together"` で長いパスを大量に選んだときに届く。
    ///
    /// [`NotShellActionable`](Self::NotShellActionable) と分けるのは、利用者が取れる行動が
    /// 違うから——選択を減らせば開ける。`edit` 動詞の経路には無い（1 件ずつ渡すため）。
    CommandLineTooLong,
    /// 横断集約一覧の行から**出所 FS を解決できなかった**（サインアウト・未対応スキーム）。
    /// [`NotShellActionable`](Self::NotShellActionable) と分けるのは、利用者に返す理由が
    /// 違うから——「ローカルファイルだけです」は解決できなかった行への案内にならない。
    Unresolvable,
    /// リモートの項目を含む複数選択（#1458）。リモート編集は 1 件ずつ監視・確認する。
    RemoteMultiple,
    /// リモートだが書き戻せない（書庫などの置き場所・Google ネイティブ形式などバイト列の実体を
    /// 持たない項目、#1458）。編集しても保存の行き先が無い。
    NotWritable,
}

pub struct FileExecuteController;

impl FileExecuteController {
    /// ファイルをエディターで開く（`E`、#1886 / #1490）。
    ///
    /// 開き方は設定 `[editor] command` で決まる。指定があればそのアプリを起動し、無ければ
    /// 従来どおり Windows の **`edit` 動詞**へ回す。対象は既定では**アクティブペインの
    /// カーソル行 1 件**（`Scope::List`）で、`[editor] multiple` を設定した利用者だけが
    /// チェック済みの複数選択に到達する。
    ///
    /// 開けない 4 条件（フォルダー・ごみ箱・外部へ渡せない FS・出所を解決できない行）と
    /// 起動の失敗は、どれも通知で返す。兄弟の `V`
    /// （[`handle_view_file`](Self::handle_view_file)）と同じ理由で、無反応にすると
    /// 「キーが効いていない」のか「そういう仕様」なのか利用者に区別が付かない。
    pub fn handle_edit_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        match Self::edit_action(state, active_idx) {
            EditAction::Launch(plan) => {
                // 確認が要るなら**投函してから**訊く（#1957）。ここは `&mut WindowState` を
                // 握った文脈で、`MessageBoxW` も OS の中で投函済みの `AppMessage` を同じ
                // スレッドの `wnd_proc` へ配送する。要らない設定ならそのまま起動するので、
                // 投函を挟むのは実際に尋ねるときだけ（削除の確認 #1942 と同じ作法）。
                if plan.needs_confirm() {
                    post_app_message(
                        window,
                        AppMessage::ShowModalDialog(ModalDialogKind::BulkEditConfirm {
                            plan: Box::new(plan),
                        }),
                    );
                    return;
                }
                if let Err(error) = Self::run_edit_plan(plan, window) {
                    Self::notify_error(window, &error);
                }
            }
            // 拒否は 1 つの網羅 `match` で扱う。腕を分けて `unreachable!` で穴を塞ぐと、
            // 理由を 1 つ足したときに落ちるのが実行時になる。
            EditAction::Warn(reason) => match reason {
                EditBlocked::IsDirectory => {
                    Self::show_warning(state, crate::fl!("toast-edit-file-only"));
                }
                EditBlocked::NotShellActionable => {
                    Self::show_warning(state, crate::fl!("toast-edit-local-only"));
                }
                // 文言を短く保つ。トーストの幅は固定（実測 480px @144dpi）で、超えた分は
                // 省略記号で切られる——「登録場所へ誘導する 1 文」を足して肝心の助言が
                // 読めなくなったのが #855 の失敗。
                EditBlocked::CommandLineTooLong => {
                    Self::show_warning(state, crate::fl!("toast-edit-too-long"));
                }
                // 文言も経路も `open_file_item` と共有する。同じ項目に `X` と `E` を押して
                // 別のことを言われる状態を作らない。
                EditBlocked::InRecycleBin => {
                    Self::notify_error(window, &AppError::RecycleBinItemNotOpenable);
                }
                // 解決できなかった行も `open_directly` と同じ文言にする。「ローカルファイル
                // だけです」と言うと、サインアウトしたクラウドのピンに対して**原因の違う
                // 案内**になる。
                EditBlocked::Unresolvable => {
                    Self::notify_error(window, &AppError::ExternalOpenUnavailable);
                }
                EditBlocked::RemoteMultiple => {
                    Self::show_warning(state, crate::fl!("toast-edit-remote-multiple"));
                }
                EditBlocked::NotWritable => {
                    Self::show_warning(state, crate::fl!("toast-edit-not-writable"));
                }
            },
            EditAction::Remote(request) => {
                super::RemoteEditController::start(state, request);
            }
            EditAction::Nothing => {}
        }
    }

    /// 件数の関門（#1490 / #1371）。続行してよければ `true`。
    ///
    /// #1371 が単独では「越えられない閾値」だとして見送られたのは、複数選択を外部プロセスへ
    /// 渡す経路が 1 つも無かったから。`[editor] multiple` でその経路が生まれるので、関門も
    /// 同時に入れる。
    /// 複数件の編集起動を確認し、承認されたら起動する
    /// （[`ModalDialogKind::BulkEditConfirm`] の配送先, #1957）。
    ///
    /// 借用は 2 区間（`popup_host` と同じ形。起動そのものは `WindowState` を要らないので
    /// 「閉じた後」に取り直すのは失敗の通知だけ、それも投函する）。件数の関門は
    /// [`EditPlan::needs_confirm`] が計画に載せて運んでいるので、ここに判断は残っていない。
    ///
    /// [`ModalDialogKind::BulkEditConfirm`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::BulkEditConfirm
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn confirm_bulk_edit_and_run(window: HWND, plan: EditPlan) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. 開く前 ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let title = crate::fl!("confirm-edit-many-title");
        let message = crate::fl!("confirm-edit-many-message", count = plan.target_count());
        if !dialog_service.show_confirm_dialog(Some(window), &title, &message) {
            return;
        }
        if let Err(error) = Self::run_edit_plan(plan, window) {
            Self::notify_error(window, &error);
        }
    }

    /// 計画どおりに起動する。**最初の失敗**を返す（成功なら `Ok`）。
    ///
    /// 途中で失敗しても残りの起動は続ける。1 件が開けなかったからといって、残りを開かない
    /// 理由にはならない——利用者が求めたのは「この並びを開くこと」で、諦める判断は
    /// こちらのものではない。返すのを最初の 1 件に絞るのは、トーストが 1 本しか出ないため
    /// （N 件ぶん積むと画面が埋まり、最初の理由が読めなくなる）。
    ///
    /// `state` を取らないのは、ここが**通知の手前まで**を受け持つ純粋な起動部だから。
    /// 判定（`edit_action`）と通知（`handle_edit_file`）の間に副作用を挟まない。
    fn run_edit_plan(plan: EditPlan, window: HWND) -> Result<(), AppError> {
        let mut first_error = None;
        let mut record = |result: Result<(), AppError>| {
            if let Err(error) = result
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        };

        match plan.method {
            EditLaunch::Editor { command, launches } => {
                for paths in &launches {
                    record(
                        crate::infrastructure::external_app_launch::open_in_external_app(
                            &command, paths,
                        ),
                    );
                }
            }
            EditLaunch::Verb { targets } => {
                for (fs, path) in &targets {
                    // 能力は `edit_action` が確かめてあるが、`Arc<dyn FileSystem>` からは
                    // 取り出し直すしかない（借用を跨いで持ち出せない）。取り出せなかったときに
                    // **黙って戻らない**——それは #1886 で潰した無反応そのものである。
                    record(match fs.as_shell_actionable() {
                        Some(shell_fs) => shell_fs.edit(path, Some(window.0 as isize)),
                        None => Err(AppError::ExternalOpenUnavailable),
                    });
                }
            }
        }

        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// 警告トーストを出す（トーストマネージャーが無いヘッドレス経路では何もしない）。
    fn show_warning(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// `E` の判定本体。プロセスは起動せず、何をすべきかだけを返す。
    ///
    /// **FS とパスは [`open_target`](Self::open_target) から引く**（#857 / #1318）。従来は
    /// ペインに関わらず `services.file_system`（＝アプリ全体で 1 つの `LocalFileSystem`）へ
    /// edit 動詞を投げており、クラウド／接続型／アーカイブ内の項目のパスは OS のパスとして
    /// 解決できず起動しなかった。`open_directly` は #857 でここを直しているのに、`E` だけが
    /// その移行から取り残されていた。合流点を共有すれば、横断集約一覧（`pinned://` /
    /// `tag://`）で行ごとに FS が違う件と、FS が受け取るパス形（#963）も同時に揃う。
    ///
    /// 判定順は「フォルダー → ごみ箱 → 出所の解決 → FS の能力」。フォルダーを先に見るのは、ごみ箱の
    /// フォルダー行に対して「ごみ箱の項目は開けません。先に元に戻してください。」と言うより
    /// 「編集で開けるのはファイルだけです」のほうが、利用者が次に取れる行動に直結するため。
    ///
    /// # 明示指定があると述語が変わる（#1490）
    ///
    /// `edit` 動詞は**FS 自身が実行する**ので、必要なのは `as_shell_actionable()` だけでよい。
    /// 明示指定のエディターは**外部プロセスへ OS のパスを直接渡す**ので、そこまででは足りず
    /// 「ローカル実体 FS か」（`is_same_shell_backend`）まで見る。`V` の
    /// `FileOperationController::local_physical_source_ok` と
    /// 同じ観点だが、あちらは**ペイン単位**（`pane.get_current_fs()`）で、横断集約一覧
    /// （`pinned://` / `tag://`）の行ごとの解決を持たない。`E` は #1886 で `open_target` を
    /// 通っているので、そこで解決した FS に掛けられる——より強い形になる。`V` を揃えるかは
    /// #1384（ビューアーの外部アプリ振り分け）の領分。
    ///
    /// # 1 件でも通らなければ起動しない
    ///
    /// 複数選択の途中に開けない行が混ざっていたら、**1 件も起動しない**。部分的に開くと
    /// 「押したのに一部だけ開いた」になり、どれが開かなかったかを返す手段が無い（トーストは
    /// 1 本で、N 件の理由を運べない）。全部止めれば理由は 1 つに定まり、利用者はチェックを
    /// 外して押し直せる。
    fn edit_action(state: &mut WindowState, pane_index: usize) -> EditAction {
        use crate::domain::config::EditorMultiple;

        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        let command = config.editor_command().map(str::to_string);
        let mode = config.editor_multiple();
        let confirm_from = match config.editor_confirm_threshold() {
            0 => None,
            threshold => Some(threshold),
        };

        let items = Self::edit_targets(state, pane_index, mode);
        if items.is_empty() {
            return EditAction::Nothing;
        }
        // `..` も `is_dir()` に含まれる（`Directory | ParentDir`）。書庫（`Archive`）は含まれず
        // 従来どおり開く対象になる——中へ入るのは活性化側の役目で、`E` は「編集」である。
        //
        // 複数選択ではフォルダーを**落として**先へ進む。フォルダーとファイルをまとめて
        // チェックする状況（ビュー全体を選んだ等）は普通にあり、そこで 1 件も開かないのは
        // 意図から遠い。落とした結果 0 件なら、1 件のときと同じ「ファイルだけ」を返す。
        let files: Vec<_> = items
            .into_iter()
            .filter(|item| !item.file_type.is_dir())
            .collect();
        if files.is_empty() {
            return EditAction::Warn(EditBlocked::IsDirectory);
        }
        // ごみ箱の項目は開かない（#1672）。ここを塞がないと**削除済みファイルがエディターで
        // 開く**——行のパス `C:\$Recycle.Bin\{SID}\$R….txt` は実在するローカルパスなので、
        // `edit` 動詞は素直に成功してしまう。`open_file_item` と同じ述語を使い、`X` では
        // 止まるのに `E` では開ける、という食い違いを作らない。
        if files
            .iter()
            .any(|item| crate::domain::virtual_path::is_recycle_bin_internal_path(&item.path))
        {
            return EditAction::Warn(EditBlocked::InRecycleBin);
        }

        let mut targets = Vec::with_capacity(files.len());
        for item in &files {
            let Some(resolved) = Self::open_target(state, pane_index, &item.path) else {
                return EditAction::Warn(EditBlocked::Unresolvable);
            };
            targets.push(resolved);
        }

        // リモート（クラウド／接続型／S3／書庫）の項目は、一時フォルダーへ取得して編集し、
        // 保存を書き戻す（#1458）。「リモート」の述語は差分ツールの取得（`DiffController::
        // resolve_side`）と同じ——ローカル実体でもなく、OS シェルの名前空間（自前の
        // `as_shell_actionable` を持つ FS。`open_read` を持たない）でもないもの。
        if let Some(index) = targets
            .iter()
            .position(|(fs, _)| Self::is_fetchable_remote(state, fs.as_ref()))
        {
            // セッションは 1 件ずつ監視・確認するので、複数をまとめては始めない（どの確認が
            // どのファイルのものかを取り違えさせない）。ローカルと混ざった選択も同じ理由で断る。
            if targets.len() > 1 {
                return EditAction::Warn(EditBlocked::RemoteMultiple);
            }
            let (fs, path) = targets.swap_remove(index);
            // 書き戻せない置き場所（ネスト書庫・ZIP 以外の書庫など）では、編集しても保存の行き先が無い。
            if fs.as_writable().is_none() {
                return EditAction::Warn(EditBlocked::NotWritable);
            }
            let item = &files[0];
            // バイト列の実体を持たない項目（Google ネイティブ形式・Box のブックマーク）は、
            // 取得しても書き出した別形式（docx 等）か URL で、書き戻すと元の項目の位置へ
            // それを上書きすることになる。
            if item.subkind.is_some() {
                return EditAction::Warn(EditBlocked::NotWritable);
            }
            let location = Self::remote_edit_location(state, pane_index, item);
            return EditAction::Remote(super::remote_edit_controller::RemoteEditRequest {
                fs,
                path,
                name: item.name.clone(),
                size: item.size,
                location,
                command,
            });
        }

        let method = match command {
            Some(command) => {
                if targets.iter().any(|(fs, _)| {
                    !crate::domain::file_system::is_same_shell_backend(
                        fs.as_ref(),
                        state.services.file_system.as_ref(),
                    )
                }) {
                    return EditAction::Warn(EditBlocked::NotShellActionable);
                }
                let paths: Vec<_> = targets.into_iter().map(|(_, path)| path).collect();
                let launches: Vec<Vec<_>> = match mode {
                    EditorMultiple::Together => vec![paths],
                    _ => paths.into_iter().map(|path| vec![path]).collect(),
                };
                // `CreateProcessW` の長さ制限を**起動する前に**見る（PR #1902 レビュー P2）。
                // 超えたまま渡すとプロセス生成そのものが失敗し、1 件も開かないうえに
                // `ExternalOpenFailed` が前置きを差し込むので「登録したエディターが悪い」と
                // 読める——原因の違う案内になる（実機で確認: 200 件の長いパスで
                // 「外部アプリで開けませんでした（pwsh.exe …」だけが出た）。
                //
                // 関門（確認ダイアログ）より手前に置く。件数を確認させてから断るのは、
                // 利用者に無駄な判断をさせることになる。
                if launches.iter().any(|paths| {
                    !crate::infrastructure::external_app_launch::fits_command_line(&command, paths)
                }) {
                    return EditAction::Warn(EditBlocked::CommandLineTooLong);
                }
                EditLaunch::Editor { command, launches }
            }
            // 明示指定が無ければ `edit` 動詞。**`mode` はここでは見ない**——`ShellExecuteW` は
            // 1 回に 1 ファイルしか受け取らないので、`"together"` は自然に `"separate"` と
            // 同じ 1 件ずつの並びになる。畳むのを config のアクセサ側でやらないのは、
            // 設定パネルが利用者の選んだ値をそのまま出し入れする必要があるため（畳むと
            // 明示指定を消して開き直しただけでコンボボックスの選択が黙って変わる）。
            None => {
                if targets
                    .iter()
                    .any(|(fs, _)| fs.as_shell_actionable().is_none())
                {
                    return EditAction::Warn(EditBlocked::NotShellActionable);
                }
                EditLaunch::Verb { targets }
            }
        };

        EditAction::Launch(EditPlan {
            method,
            confirm_from,
        })
    }

    /// リモート編集の確認に出す置き場所（項目の親フォルダー, #1458）。分からなければ `None`。
    ///
    /// **表示にだけ使う。** 書き戻し先は取得に使った項目のパスそのもの（ID 方式の FS ならその
    /// 実体）なので、ここが決まらなくても編集は始められる——断ると、クラウドの検索結果から
    /// 編集できなくなる（PR#2568 レビュー P2）。
    ///
    /// - 普通のフォルダー一覧: 項目の親は**表示中のフォルダーそのもの**。項目のパスから逆算
    ///   しない——ID 方式の FS（Google Drive / Box）の項目は `gdrive://{fileId}` という親を
    ///   含まない形で、`parent()` は「クラウドドライブ」セクション（`cloud://`）になる。
    /// - 検索結果: 行が運ぶ所在を引く既存の親解決（[`search_hit_parent`]。基点直下なら基点、
    ///   配下なら `relative_dir` の所在）。
    /// - それ以外（横断集約・再帰列挙の行）: 項目のパスから引き、ID 方式で区間が 1 つしか
    ///   無いものは分からない。
    ///
    /// [`search_hit_parent`]: crate::application::navigator::search_hit_parent
    fn remote_edit_location(
        state: &WindowState,
        pane_index: usize,
        item: &crate::domain::FileItem,
    ) -> Option<VirtualPath> {
        let current = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)?
            .get_current_path();
        if current.is_search() {
            return crate::application::navigator::search_hit_parent(current, item);
        }
        if !crate::application::navigator::is_cross_fs_listing(current)
            && item.relative_dir.is_none()
        {
            return Some(current.clone());
        }
        match VirtualPath::from_string(&item.path.to_string_lossy()) {
            VirtualPath::GoogleDrive { segments }
            | VirtualPath::Box { segments }
            | VirtualPath::PCloud { segments }
                if segments.len() <= 1 =>
            {
                None
            }
            path => path.parent(),
        }
    }

    /// 取得して編集する対象か（#1458）。ローカル実体でも OS シェルの名前空間でもない FS。
    fn is_fetchable_remote(state: &WindowState, fs: &dyn crate::domain::FileSystem) -> bool {
        !crate::domain::file_system::is_same_shell_backend(fs, state.services.file_system.as_ref())
            && fs.as_shell_actionable().is_none()
    }

    /// `E` が開く対象の並び（#1490）。
    ///
    /// `Focused` はカーソル行 1 件で、#1886 までの挙動そのもの。それ以外は中央の
    /// [`Pane::get_selected_file_items`](crate::presentation::components::Pane::get_selected_file_items)
    /// を通す——チェックが無ければカーソル行 1 件へ落ち、`..` は除かれる。**対象の集め方を
    /// ここで書き直さない**のは、`..` の除外を入口ごとに置いた頃に取りこぼしが入口の数だけ
    /// 再発したから（#1274）。
    fn edit_targets(
        state: &WindowState,
        pane_index: usize,
        mode: crate::domain::config::EditorMultiple,
    ) -> Vec<crate::domain::FileItem> {
        use crate::domain::config::EditorMultiple;

        if mode == EditorMultiple::Focused {
            return NavigationController::get_focused_item(state, pane_index)
                .into_iter()
                .collect();
        }
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.get_selected_file_items())
            .unwrap_or_default()
    }

    /// フォーカス中のファイルを、設定に登録した**閲覧専用アプリ**で開く（#855、`V`）。
    ///
    /// `X`（[`handle_execute_file`](Self::handle_execute_file)）が Windows の関連付けに従う
    /// のに対し、こちらは拡張子に関係なく常に同じ登録アプリへ渡す。FD / あふ系ファイラーの
    /// `V` = View に相当し、「中身をざっと見る」ためのアプリを 1 つ決め打ちできる。
    ///
    /// 一致した行が**開き先を 2 件以上**持つときだけは起動せず、選択メニューを投函する
    /// （#1919。`X` / Enter 側と同じ枠へ合流する）。
    ///
    /// 起動は速い（`CreateProcessW` 1 回で、`.lnk` 解決のようなネットワーク I/O を伴う読み取りは
    /// 挟まらない）ので UI スレッドで呼ぶ。#877 のターミナル起動と同じ扱い。
    ///
    /// 起動しない条件（未登録・フォルダー・非ローカル・一致する振り分けなし・コマンドライン
    /// 超過）はいずれもトーストで返す。無反応にすると「キーが効いていない」のか「そういう
    /// 仕様」なのか利用者に区別が付かない。**理由ごとに別の文言にする**——直しに行く先が
    /// 違うので、畳むと事実と違う案内になる（#1384）。
    ///
    /// 文言に「設定 > 一般 > ビューアー」のような**誘導先は入れない**。トーストの幅は固定
    /// （実測 480px @144dpi）で、超えた分は省略記号で切られる——実機で
    /// 「ビューアーアプリが登録されていません（設定 > 一般 > ビュ…」と肝心の誘導先が
    /// 読めなくなった。登録場所は設定ダイアログを開けばツリーに見える。
    pub fn handle_view_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;

        match Self::viewer_action(state, active_idx) {
            ViewerAction::Launch { command, path } => {
                if let Err(error) = crate::infrastructure::external_app_launch::open_in_external_app(
                    &command,
                    std::slice::from_ref(&path),
                ) {
                    Self::notify_error(window, &error);
                }
            }
            ViewerAction::Choose { candidates, path } => Self::request_open_with_menu(
                window,
                path,
                candidates,
                crate::presentation::windows::window_state::open_with_menu::OpenWithOrigin::View,
            ),
            ViewerAction::Warn(reason) => {
                let message = match reason {
                    ViewerBlocked::NotConfigured => crate::fl!("toast-viewer-not-configured"),
                    ViewerBlocked::IsDirectory => crate::fl!("toast-viewer-file-only"),
                    ViewerBlocked::NotLocal => crate::fl!("toast-viewer-local-only"),
                    ViewerBlocked::NoRuleMatched => crate::fl!("toast-viewer-no-rule-matched"),
                    ViewerBlocked::TooLong => crate::fl!("toast-viewer-command-too-long"),
                };
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(message));
                }
            }
            ViewerAction::Nothing => {}
        }
    }

    /// `V` の判定本体。プロセスは起動せず、何をすべきかだけを返す。
    ///
    /// 対象は**アクティブペインのカーソル行 1 件**（チェック済みの複数選択ではない）。ビューアーは
    /// 1 ファイルを見るための道具で、チェックした 10 件を一斉に別プロセスで開くのは事故に近い。
    /// 束縛は `Scope::Any` だが、ツリーにフォーカスがあるときも対象はアクティブペインの
    /// カーソル行のまま（ツリーの選択ノードは常にフォルダーで、ビューアーへ渡す意味が無い）。
    ///
    /// **どのアプリで開くかは対象の名前で決まる**（#1384）。解決は
    /// [`ViewerDispatch`](crate::application::viewer_rules::ViewerDispatch) が持ち、ここは
    /// 「未登録か」だけを先に見る——`[viewer]` に振り分けも `command` も無いなら、対象が何で
    /// あれ次に取るべき行動は設定を開くことなので、フォルダー判定より前に返す。
    ///
    /// ローカル判定は**対象項目**を見る
    /// [`FileOperationController::local_physical_source_ok`] を使う（#1278）。外部プロセスへ
    /// 渡せるのは OS のファイルシステムパスだけで、クラウド／アーカイブ／疑似 FS／ごみ箱の
    /// 項目には対応する実体が無い。
    ///
    /// #877（ターミナル）・#882（`.lnk` 作成）の `local_physical_dest_ok` を**流用しない**。
    /// あちらは「カレントが書き込み先になれるか」で、対象がカレントフォルダー自身のコマンド
    /// 用の判定。`V` の対象はフォーカス行なので観点が違い、検索結果（`search://`, #482）で
    /// 食い違う——カレントは実体を持たない検索ロケーションだが、項目は実ローカルファイルで
    /// 渡せる。兄弟の `E`（編集）が検索結果で動くのと同じ観点へ揃えてある。
    fn viewer_action(state: &WindowState, pane_index: usize) -> ViewerAction {
        use crate::application::viewer_rules::ViewerDispatch;
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let Some(item) = NavigationController::get_focused_item(state, pane_index) else {
            return ViewerAction::Nothing;
        };
        let is_dir = item.file_type.is_dir();
        let name = item.name.clone();
        let path = item.path.clone();

        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        let dispatch = ViewerDispatch::from_config(&config);
        if dispatch.is_empty() {
            return ViewerAction::Warn(ViewerBlocked::NotConfigured);
        }

        if is_dir {
            return ViewerAction::Warn(ViewerBlocked::IsDirectory);
        }
        if !FileOperationController::local_physical_source_ok(state, pane_index) {
            return ViewerAction::Warn(ViewerBlocked::NotLocal);
        }

        // 振り分けの解決は**拒否条件をすべて通ってから**。フォルダーや非ローカルの項目に
        // 「一致する行がありません」と返すと、直す先がパターンだと誤って読める。
        let Some(commands) = dispatch.resolve(&name) else {
            return ViewerAction::Warn(ViewerBlocked::NoRuleMatched);
        };
        // 2 件以上ある行は実行時に選ばせる（#1919）。長さの検査は候補ごとに違う結果になるので
        // 選択の後（`open_with_menu`）へ回す。
        let [command] = commands else {
            return ViewerAction::Choose {
                candidates: commands.to_vec(),
                path,
            };
        };
        let command = command.clone();

        // 長さは**組み立てた結果**で、起動 1 回ぶんごとに測る（#1490）。`V` が渡すのは常に
        // 1 件だが、前置きは自由記述なのでここだけで上限に届きうる。
        if !crate::infrastructure::external_app_launch::fits_command_line(
            &command,
            std::slice::from_ref(&path),
        ) {
            return ViewerAction::Warn(ViewerBlocked::TooLong);
        }

        ViewerAction::Launch { command, path }
    }

    /// 一覧のフォルダーでない行を開く（#2879）。入口（Enter / ダブルクリック / `X` / 「開く」）は
    /// 行を持ったままここへ合流する——[`open_file_item`](Self::open_file_item) はパスと名前しか
    /// 受け取らず、行の種別を見られない。
    ///
    /// **シェルへパスを渡せない FS（SFTP / FTP）上のシンボリックリンク**は、参照先がフォルダーかも
    /// しれないので、ファイルとして開く前に背景ジョブでリンクをたどる。フォルダーならリンク行
    /// そのものをフォルダー行と同じ入口で開き（アドレスはリンクのパスのまま）、ファイルなら従来の
    /// ファイル経路へ戻る。たどるのはネットワーク往復なので UI スレッドでは行わない。
    ///
    /// ローカル（シェル能力あり）の `Symlink` 行は従来どおりシェルへ渡す。ローカルではフォルダーへの
    /// リンクは `Directory` として列挙されるので、ここへ来るのはファイルへのリンクだけ。
    pub fn open_non_directory_item(
        state: &mut WindowState,
        pane_index: usize,
        item: &crate::domain::FileItem,
        window: HWND,
    ) {
        if item.file_type == crate::domain::FileType::Symlink
            && Self::request_symlink_resolution(state, pane_index, item)
        {
            return;
        }
        Self::open_file_item(state, pane_index, &item.path, &item.name, window);
    }

    /// シェル能力の無い FS 上のシンボリックリンクなら参照先の種別の確認を背景ジョブへ投入し、
    /// `true`（＝開くのを保留した）を返す（#2879）。FS は**行の出所**で見る（[`open_target`]、
    /// 横断集約一覧の行はペインの FS では表せない）。
    ///
    /// ごみ箱の内部表現は投入しない——[`open_file_item`](Self::open_file_item) の拒否へ流す。
    ///
    /// [`open_target`]: Self::open_target
    fn request_symlink_resolution(
        state: &mut WindowState,
        pane_index: usize,
        item: &crate::domain::FileItem,
    ) -> bool {
        if crate::domain::virtual_path::is_recycle_bin_internal_path(&item.path) {
            return false;
        }
        let Some((source_fs, _)) = Self::open_target(state, pane_index, &item.path) else {
            return false;
        };
        if source_fs.as_shell_actionable().is_some() {
            return false;
        }
        Self::submit_link_resolution(
            state,
            pane_index,
            &item.path,
            &item.name,
            crate::application::job_manager::LinkSubject::Symlink(item.clone()),
        )
    }

    /// 非ディレクトリ項目を「実行」する（Enter / ダブルクリック共通の唯一の経路、#857 / #858）。
    ///
    /// 判定は**アクティブペインの FS の能力**で行う（従来はペインに関わらずローカル FS を
    /// 使っていたため、クラウド上の項目でもローカル FS の `ShellExecuteW` に落ちていた）:
    ///
    /// 1. [`ShellActionFileSystem`](crate::domain::file_system::ShellActionFileSystem) —
    ///    ローカル / シェル名前空間 / 検索結果。従来どおり OS シェルへ委ねる。
    /// 2. [`WebOpenableFileSystem`](crate::domain::file_system::WebOpenableFileSystem) —
    ///    OS シェルで実行できないクラウド。まず `document_url()` の直リンクを Office URI
    ///    スキームに包めるか試し（＝編集・保存が本体へ反映される）、包めなければ
    ///    `browser_url()` を既定ハンドラー（ブラウザー）へ渡す。
    /// 3. どちらの能力も持たない FS（SFTP / FTP / S3 / MEGA / WPD / 書庫の中）は、一時フォルダーへ
    ///    読み取り専用のコピーとして取得してから関連付けで開く（#2880、
    ///    [`RemoteOpenController`](super::RemoteOpenController)）。取得はジョブで、起動は完了通知の後。
    ///
    /// Office 経路は「Office 対象拡張子」「直リンクである」の両方を満たしたときだけ選ばれる。
    /// この振り分け自体は [`web_open_uri`](crate::application::web_open::web_open_uri) に集約して
    /// あり、`.url` のリンク先がクラウド上のファイルだった場合（#1063）も同じ関数を通るため、
    /// 経路によって開き方が食い違わない。
    ///
    /// 起動に失敗したときは無反応にせず、トースト（`ExternalOpen*` は Recoverable）で知らせる。
    ///
    /// この振り分けの**前段**に、**リンク項目（`.lnk` / `.url`）の参照先解決**が挟まる
    /// （#1054 / #1055 / #1062）。参照先がフォルダーの `.lnk` をシェルへ丸投げすると
    /// エクスプローラーが別プロセスで起動し、クラウドのフォルダーを指す `.url` はブラウザーで
    /// 開いてしまう。どちらもファイラーとして自分のペインで遷移する。解決は
    /// [`handle_shortcut_resolved`](Self::handle_shortcut_resolved) へ**非同期に続く**。
    ///
    /// 解決の投入は FS 種別に依らない（#1062）。シェル経路の内側に置くと、クラウド／WebDAV／
    /// FTP／SFTP／アーカイブ上の `.lnk` が素通りしてブラウザーで Web URL が開くだけになる
    /// （＝ショートカットとして機能しない）。読み方の違いは解決側が吸収する。
    pub fn open_file_item(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
        window: HWND,
    ) {
        // ごみ箱の項目は開く対象ではない（#1672）。ここへ渡るのは `C:\$Recycle.Bin\{SID}\$R…`
        // という内部表現で、素通しすると削除済みファイルが関連付けアプリで起動する
        // （Explorer は実行しない）。フォルダー側の遷移を止める `prepare_set_path` と**同じ
        // 述語**を使い、フォルダーは開けないのにファイルは開ける、という食い違いを作らない。
        //
        // リンク解決より**前**に落とす。後ろに置くと削除済みの `.lnk` で解決ジョブが走り、
        // 解決結果の到着（`handle_shortcut_resolved`）という別の入口から実行へ抜ける。
        if crate::domain::virtual_path::is_recycle_bin_internal_path(path) {
            Self::notify_error(window, &AppError::RecycleBinItemNotOpenable);
            return;
        }
        // 解決は止まりうるので背景ジョブへ投げ、ここでは実行を保留して戻る。
        if Self::request_link_resolution(state, pane_index, path, name) {
            return;
        }
        Self::open_directly(state, pane_index, path, name, window);
    }

    /// リンク解決を挟まず、項目を**置き場所の FS の能力どおりに**開く（上記 1〜3 の振り分け）。
    ///
    /// リンク項目でなかったときと、解決できずに従来経路へフォールバックするときの両方から
    /// 呼ばれる。後者を「シェル実行」に固定してしまうと、シェル能力を持たないクラウド上の
    /// `.lnk` が解決できなかったときに**無反応**になる（#1062）。
    ///
    /// **`[[open_rules]]`（#1358）が効くのはここ**。上の 1〜3 の手前へ 1 段挟む形にしてあり、
    /// 一致しなければ従来の経路がそのまま続く。入口（`X` / Enter / ダブルクリック / 右クリック
    /// 「開く」）は既にここへ合流しているので、振り分けの適用点も 1 つで済む。
    fn open_directly(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
        window: HWND,
    ) {
        let Some((fs, target)) = Self::open_target(state, pane_index, path) else {
            Self::notify_error(window, &AppError::ExternalOpenUnavailable);
            return;
        };

        if Self::launch_by_open_rule(state, window, fs.as_ref(), &target, name) {
            return;
        }

        if let Some(shell_fs) = fs.as_shell_actionable() {
            let _ = shell_fs.execute(&target, Some(window.0 as isize));
            return;
        }

        // シェルにもブラウザーにも渡せない FS は、取得したコピーを開く（#2880）。述語は `E` と
        // 差分ツールの「取得できるリモート」と同じ（`X` と `E` で対象の範囲を食い違わせない）。
        // 直前でシェル能力を持つ FS は抜けているので、ここで効くのは Web 能力の有無だけ。
        if fs.as_web_openable().is_none() && Self::is_fetchable_remote(state, fs.as_ref()) {
            super::RemoteOpenController::start(state, fs, target, name);
            return;
        }
        let Some(web_fs) = fs.as_web_openable() else {
            Self::notify_error(window, &AppError::ExternalOpenUnavailable);
            return;
        };

        // Office URI かブラウザー URL かの振り分けは `.url` のリンク先を開く経路（#1063）と
        // 共有する（同じファイルが経路によって違う開き方をしないため）。
        let result =
            crate::application::web_open::web_open_uri(web_fs, &target, name).and_then(|uri| {
                crate::infrastructure::external_open::open_uri(&uri, Some(window.0 as isize))
            });

        if let Err(error) = result {
            Self::notify_error(window, &error);
        }
    }

    /// `[[open_rules]]`（#1358）で開けたか。`true` なら起動したか理由を知らせたので、
    /// 呼び出し側は従来経路へ進んではならない。
    ///
    /// 判定と副作用を分けてあり、判定は [`open_rule_action`](Self::open_rule_action) が持つ
    /// （プロセスを起こさずに表として検証できる形）。ここは設定の読み出しと起動・通知だけ。
    fn launch_by_open_rule(
        state: &mut WindowState,
        window: HWND,
        fs: &dyn crate::domain::FileSystem,
        target: &Path,
        name: &str,
    ) -> bool {
        use crate::presentation::components::toast_notification::ToastOptions;

        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        // 外部プロセスへ渡せるのは OS のファイルシステムパスだけ。クラウド／アーカイブ／
        // 疑似 FS／ごみ箱／シェル名前空間の項目には対応する実体が無いので、振り分けを
        // 引く前に落とす（`V` の `local_physical_source_ok` と同じ述語だが、見るのは
        // **ペインの FS ではなく行の出所の FS**——横断集約一覧の行はペインの疑似 FS では
        // 表せない, #1318）。
        let passable = crate::domain::file_system::is_same_shell_backend(
            fs,
            state.services.file_system.as_ref(),
        );
        let path = target.to_path_buf();

        match Self::open_rule_action(&config, passable, &path, name) {
            OpenRuleAction::Launch(command) => {
                if let Err(error) = crate::infrastructure::external_app_launch::open_in_external_app(
                    &command,
                    std::slice::from_ref(&path),
                ) {
                    Self::notify_error(window, &error);
                }
                true
            }
            OpenRuleAction::Choose(candidates) => {
                Self::request_open_with_menu(
                    window,
                    path,
                    candidates,
                    crate::presentation::windows::window_state::open_with_menu::OpenWithOrigin::Open,
                );
                true
            }
            OpenRuleAction::TooLong => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(crate::fl!(
                        "toast-open-rule-command-too-long"
                    )));
                }
                true
            }
            OpenRuleAction::Fallthrough => false,
        }
    }

    /// `[[open_rules]]` の判定本体（#1358）。プロセスは起動せず、何をすべきかだけを返す。
    ///
    /// `passable` は「この項目を外部プロセスへ OS のパスとして渡せるか」。渡せない項目に
    /// **振り分けを引かせない**のが要点で、引いてしまうと `V` の `NoRuleMatched` に相当する
    /// 「一致しない」判断がクラウドの項目にも出て、直す先がパターンだと誤って読める。
    ///
    /// 長さは**組み立てた結果**で測る（#1490 の規約）。`X` が渡すのは常に 1 件だが、前置きは
    /// 自由記述なのでここだけで上限に届きうる。
    fn open_rule_action(
        config: &crate::domain::config::AppConfig,
        passable: bool,
        path: &Path,
        name: &str,
    ) -> OpenRuleAction {
        if !passable {
            return OpenRuleAction::Fallthrough;
        }
        let rules = crate::application::launch_rules::LaunchRules::from_rules(config.open_rules());
        let Some(commands) = rules.resolve(name) else {
            return OpenRuleAction::Fallthrough;
        };
        // 2 件以上ある行は実行時に選ばせる（#1919）。長さの検査は候補ごとに違う結果になるので
        // 選択の後（`open_with_menu`）へ回す。
        let [command] = commands else {
            return OpenRuleAction::Choose(commands.to_vec());
        };
        if !crate::infrastructure::external_app_launch::fits_command_line(
            command,
            std::slice::from_ref(&path.to_path_buf()),
        ) {
            return OpenRuleAction::TooLong;
        }
        OpenRuleAction::Launch(command.clone())
    }

    /// 開くアプリの選択メニュー（#1919）を投函する。
    ///
    /// **同期で開けない。** ここへ来る合流点（[`open_directly`](Self::open_directly) /
    /// [`handle_view_file`](Self::handle_view_file)）は `&mut WindowState` を握ったまま呼ばれ、
    /// ポップアップのモーダルループ中に届く `AppMessage` が同じ窓から別の `&mut WindowState` を
    /// 作って再入する（#1725）。借用を閉じてから開けるよう、`PostMessageW` で自窓へ投げ直す。
    ///
    /// **候補はここで確定して載せる。** 受信側で設定を引き直させると、開いている隙に設定が
    /// 変わったときに選んだのと違う外部プロセスが起動する（#1440 / #1358 と同じ壊れ方）。
    fn request_open_with_menu(
        window: HWND,
        path: std::path::PathBuf,
        candidates: Vec<String>,
        origin: crate::presentation::windows::window_state::open_with_menu::OpenWithOrigin,
    ) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        use crate::presentation::windows::window_state::open_with_menu::OpenWithRequest;

        post_app_message(
            window,
            AppMessage::ShowOpenWithMenu(OpenWithRequest {
                path,
                candidates,
                origin,
            }),
        );
    }

    /// 項目を開くときに使う **FS と、その FS へ渡すパス**を決める（#1318）。
    ///
    /// 通常の一覧では「置き場所の FS」＝ペインの現在 FS で、パスは行のものをそのまま渡す。
    ///
    /// **横断集約一覧（`pinned://` / `tag://{id}`）だけが例外**（#1644 の `is_cross_fs_listing`）。
    /// 行は別々の場所の実体を指しており、ペインの現在 FS はその項目を読めない——タグの一覧は
    /// ローカルとクラウドが同居するので、そもそも 1 つの FS では表せない。能力アクセサ
    /// （`as_shell_actionable()` / `as_web_openable()`）は**引数にパスを取らない**ため
    /// 疑似 FS の側では項目ごとに答えようがなく、判断はここでする。
    ///
    /// **外部へ渡す動詞の合流点はここ 1 つ**にしてある（実行・ダブルクリック・右クリックの
    /// 「開く」・リンク解決の投入に加え、`E` の edit 動詞（#1886）も通る）。入口ごとに書くと、
    /// 増えた入口の数だけ取りこぼしが再発する——`E` は #857 のときここを通らなかったために、
    /// ローカル FS 固定のまま取り残されていた。
    ///
    /// パスも一緒に返すのが要点。項目のロケーション（`gdrive://{id}` 等）と、その FS が受け取る
    /// 形（末尾 id）は別物で、FS だけ差し替えてパスをそのまま渡すと 404 になる（#963）。
    pub(crate) fn open_target(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
    ) -> Option<(
        std::sync::Arc<dyn crate::domain::FileSystem>,
        std::path::PathBuf,
    )> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        if !crate::application::navigator::is_cross_fs_listing(pane.get_current_path()) {
            return Some((pane.get_current_fs(), path.to_path_buf()));
        }
        let vpath = crate::domain::virtual_path::VirtualPath::from_string(&path.to_string_lossy());
        let boundary = vpath.fs_boundary_path();
        let fs = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)?
            .active_tab_mut()
            .navigator
            .resolve_fs(&vpath)
            .map_err(|e| log::error!("合成一覧の項目 {:?} の FS を解決できない: {}", path, e))
            .ok()?;
        Some((fs, boundary))
    }

    /// リンク項目（`.lnk` / `.url`）なら参照先解決を背景ジョブへ投入し、`true`（＝実行を保留
    /// した）を返す。リンク項目でなければ何もせず `false` を返し、呼び出し側は従来経路を続ける。
    ///
    /// 対象拡張子の判定は [`link_kind`](crate::domain::shortcut::link_kind) が単一ソース
    /// （解決バックエンド側の振り分けと同じ集合を見る）。**表示名を優先して見る**のは、
    /// Google Drive / Box のようにパスが不透明 ID でファイル名を含まない FS があるため（#1062）。
    /// 判定した種類はそのままジョブへ渡し、解決側で拡張子を見直さない。
    ///
    /// **解決を UI スレッドで行わない理由**: `IShellLinkW::Resolve` の追跡も参照先の実体確認も
    /// `.url` の読み取りもネットワーク I/O を伴い、応答しない UNC 共有ではタイムアウトまで
    /// 戻らない。リモート FS 上のリンクファイルは実体のダウンロードも加わる。同期で呼ぶと
    /// 「開く」を押した瞬間にウィンドウが固まる。
    ///
    /// 直前の解決が未完了なら破棄する。応答しない参照先を開いた後に別のリンク項目を開いたとき、
    /// 古い結果が後から届いて意図しない遷移を起こすのを防ぐ。
    ///
    /// 待ちには**投入元ペイン**を併せて持たせる。別ペインの移動でこの解決が巻き込まれないように
    /// するため（#1106。キャンセル判定は `NavigationController::request_navigation`）。
    ///
    /// `JobManager` が無い場合（テスト・ヘッドレス）は投入できないので `false` を返し、
    /// 従来経路（リンク項目自体を開く）へ落とす。無反応にはしない。
    fn request_link_resolution(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
    ) -> bool {
        let Some(kind) = crate::domain::shortcut::link_kind(path, name) else {
            return false;
        };
        Self::submit_link_resolution(
            state,
            pane_index,
            path,
            name,
            crate::application::job_manager::LinkSubject::File(kind),
        )
    }

    /// 解決ジョブの投入本体（リンクファイルとシンボリックリンクで共有する、#2879）。待ちの差し替え・
    /// 投入元の識別子・行の出所の FS の選び方を 1 か所に保つ。
    fn submit_link_resolution(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
        subject: crate::application::job_manager::LinkSubject,
    ) -> bool {
        let Some(view_id) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.active_tab().view_id)
        else {
            return false;
        };
        // 解決に使う FS も**行の出所**で決める（#1318）。横断集約一覧に置かれた `.lnk` /
        // `.url` を、ペインの読み取り専用な疑似 FS で読もうとすると必ず失敗する。
        // 解決できなければ従来経路（`open_directly`）へ落とし、無反応にはしない（#1062）。
        let Some((source_fs, path)) = Self::open_target(state, pane_index, path) else {
            return false;
        };
        let Some(jm) = state.services.job_manager.as_ref() else {
            return false;
        };
        // 新規投入では**どのペインの分でも**破棄する。待ちは 1 個しか持てないので、残しても
        // 受信側で `JobId` 不一致として捨てられる分の往復が無駄になるだけ（#1087 と同じ扱い）。
        if let Some((_, old)) = state.ui.in_flight_shortcut.take() {
            jm.request_cancel(old);
        }
        let job_id = jm.request_resolve_shortcut(
            crate::application::job_manager::ShortcutResolveRequest {
                pane_index,
                view_id,
                link_path: path.to_path_buf(),
                link_name: name.to_string(),
                subject,
                source_fs,
            },
            state.services.shortcut_resolver.clone(),
            state.services.cloud_fs.clone(),
        );
        state.ui.in_flight_shortcut = Some((pane_index, job_id));
        true
    }

    /// 背景ジョブが解決したリンク項目の参照先を受け取り、行き先へ振り分ける（#1054 / #1055）。
    ///
    /// - ディレクトリ参照先 → ペイン内で遷移する（エクスプローラーを起動しない）。
    /// - クラウドのフォルダー（`.url`）→ 利用可能なら遷移、そうでなければ従来経路。
    /// - クラウドのファイル（`.url`、#1063）→ 利用可能なら解決済みの URI を外部で開く
    ///   （デスクトップ Office ／ブラウザー）。ペイン内で同じファイルを開いたときと同じ結果になる。
    /// - リンク切れ → シェルへ渡すと修復ダイアログが出るので、こちらでトースト通知する。
    /// - 参照先が読めない（リンクファイルでない／シェル名前空間項目／一般 Web URL）→ 従来経路
    ///   （リンク項目自体を置き場所の FS の能力どおりに開く）へフォールバック。無反応にはしない。
    ///
    /// ローカル上の `.lnk` のファイル参照先も**従来経路**（＝`.lnk` 自体をシェルで実行）。
    /// `.lnk` は引数・作業ディレクトリ・表示状態を保持しており、それらを効かせるには解決後の
    /// パスではなくショートカット自体を実行する必要がある。リモート FS 上の `.lnk`（#1062）は
    /// リンク項目自体をシェルへ渡せないため、解決側が参照先パス付きの
    /// [`ShortcutTarget::LocalFile`] を返し、そのパスをローカル FS で実行する。
    ///
    /// 陳腐化した結果は捨てる。判定は 2 段:
    ///
    /// 1. 投入時に保持した `JobId` と一致すること（一致しなければ**より新しい**要求が走って
    ///    いるので、その待ちを壊さないよう何も触らずに戻る）。
    /// 2. 投入元のタブが今もそのペインの active tab であること。タブ切替は `refresh_pane()`
    ///    ＝`NavKind::Replace` なのでナビゲーション側のキャンセル対象外で、これが無いと
    ///    解決の完了前に切り替えた／閉じた場合に別のタブへ結果を適用してしまう。
    pub fn handle_shortcut_resolved(
        state: &mut WindowState,
        window: HWND,
        payload: crate::application::job_manager::ShortcutResolvedPayload,
    ) {
        if state.ui.in_flight_shortcut.map(|(_, id)| id) != Some(payload.job_id) {
            return;
        }
        let current_view = state
            .ui
            .pane_manager
            .panes
            .get(payload.pane_index)
            .map(|pane| pane.active_tab().view_id);
        state.ui.in_flight_shortcut = None;
        if current_view != Some(payload.view_id) {
            return;
        }

        let open = Self::link_open_for(payload.target, &payload.link_name, |target| {
            Self::can_open_location(state, target)
        });
        match open {
            LinkOpen::Navigate(target) => {
                NavigationController::navigate_to_path(
                    state,
                    window,
                    payload.pane_index,
                    target,
                    Some(String::new()),
                );
            }
            LinkOpen::OpenUri(uri) => {
                if let Err(error) =
                    crate::infrastructure::external_open::open_uri(&uri, Some(window.0 as isize))
                {
                    Self::notify_error(window, &error);
                }
            }
            LinkOpen::ExecuteLocal(target) => {
                // 参照先がごみ箱の中なら実行しない（#1672）。`open_file_item` のガードは
                // **リンク項目自身**のパスを見るので、参照先だけが内部表現という組み合わせ
                // （ごみ箱の外に置かれた `.lnk` が `$R…` を指す）はここを通る。フォルダーを
                // 指す場合は `Navigate` 枝が `prepare_set_path` で止まるため、実行だけが残る。
                if crate::domain::virtual_path::is_recycle_bin_internal_path(&target) {
                    Self::notify_error(window, &AppError::RecycleBinItemNotOpenable);
                    return;
                }
                // 参照先は常にローカル物理パス（`.lnk` が保持できるのは `C:\…` / UNC のみ）
                // なので、リンク項目が置かれているペインの FS ではなくローカル FS で実行する。
                //
                // **振り分け（#1358）はここにも通す。** この枝が開くのは参照先のファイル**そのもの**
                // だから——照合する名前も渡すパスも参照先のもので、同じファイルを一覧から直接
                // 開いたときと違うアプリで開いては説明が付かない。
                //
                // **ローカル物理パス上の `.lnk` はここへ来ない。** そちらは
                // [`ShortcutTarget::File`] → [`LinkOpen::OpenDirectly`] で `.lnk` 自体をシェルへ
                // 渡す（`FileTargetMode::ExecuteLink`）ので、振り分けが照合するのは `.lnk` の名前に
                // なる。これは #1358 の取りこぼしではなく #1062 の設計そのもの——参照先を取り出して
                // 自前で起動すると、`.lnk` が持つ**引数・作業ディレクトリ・表示状態が失われる**
                // （`foo.exe --flag` を指すショートカットが、単なる `foo.exe` の起動に化ける）。
                // この枝はリモート FS 上の `.lnk` 専用で、そこでは `.lnk` 自体をシェルへ渡せない
                // ため引数はもとから失われている。
                let local_fs = state.services.file_system.clone();
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if Self::launch_by_open_rule(state, window, local_fs.as_ref(), &target, &name) {
                    return;
                }
                if let Some(shell_fs) = local_fs.as_shell_actionable() {
                    let _ = shell_fs.execute(&target, Some(window.0 as isize));
                }
            }
            LinkOpen::EnterLinkedDirectory => {
                // 行そのものをフォルダー行として流す（行き先の導出はフォルダー行と同じ 1 か所）。
                // 行はシンボリックリンクの解決なら必ず運ばれている。欠けていれば従来経路へ。
                let Some(mut item) = payload.symlink_item else {
                    // 起きないはずの組み合わせ。黙って落とすと #2879 の症状（ファイル扱い）へ戻るので記録する。
                    log::warn!(
                        "linked directory without the listing row: {:?}",
                        payload.link_path
                    );
                    Self::open_directly(
                        state,
                        payload.pane_index,
                        &payload.link_path,
                        &payload.link_name,
                        window,
                    );
                    return;
                };
                item.file_type = crate::domain::FileType::Directory;
                crate::presentation::windows::listview_notify_handler::open_directory_listing_item(
                    state,
                    window,
                    payload.pane_index,
                    &item,
                );
            }
            LinkOpen::Report(error) => Self::notify_error(window, &error),
            // シンボリックリンクがフォルダーでなかった（または種別を決められなかった）ときは、
            // 行を**ファイルの入口**へ戻す（#2879）。`open_directly` へ直行すると、リンク自体が
            // `.url` / `.lnk` という名前のときにリンクファイルの解決（中身を読んで参照先を開く）を
            // 飛ばしてしまう——`open_file_item` はその解決を前段に持ち、拡張子が無ければ
            // `open_directly` へ進む。
            LinkOpen::OpenDirectly => match payload.symlink_item {
                Some(item) => {
                    Self::open_file_item(state, payload.pane_index, &item.path, &item.name, window)
                }
                None => Self::open_directly(
                    state,
                    payload.pane_index,
                    &payload.link_path,
                    &payload.link_name,
                    window,
                ),
            },
        }
    }

    /// 解決結果を行き先へ写す。UI 状態に触れない純関数なので単体で検証できる。
    ///
    /// クラウドの場所（`.url`）だけは開けるかどうかが設定・認証状態に依存するため、その判定を
    /// `can_open_location` として外から受け取る（状態参照を呼び出し側に閉じ込め、ここは表として
    /// 検証できる形に保つ）。開けないときは従来経路＝`.url` をシェルへ渡してブラウザーで開く。
    fn link_open_for(
        target: ShortcutTarget,
        link_name: &str,
        can_open_location: impl Fn(&VirtualPath) -> bool,
    ) -> LinkOpen {
        match target {
            ShortcutTarget::Directory(target) => {
                LinkOpen::Navigate(VirtualPath::from_physical(target))
            }
            ShortcutTarget::Location(target) => {
                if can_open_location(&target) {
                    LinkOpen::Navigate(target)
                } else {
                    LinkOpen::OpenDirectly
                }
            }
            // クラウド上のファイル（#1063）。開ける条件はフォルダーと同じ（設定で有効かつ
            // ログイン済み）。満たさないときは `.url` をシェルへ渡し、ブラウザーで開かせる。
            ShortcutTarget::CloudFile { location, uri } => {
                if can_open_location(&location) {
                    LinkOpen::OpenUri(uri)
                } else {
                    LinkOpen::OpenDirectly
                }
            }
            // リモート FS 上の `.lnk` のファイル参照先（#1062）。リンク項目自体はシェルへ
            // 渡せないので、解決済みのローカルパスを実行する。
            ShortcutTarget::LocalFile(target) => LinkOpen::ExecuteLocal(target),
            // リモート FS 上の `.url` の一般 Web URL（#1062）。ローカルなら `.url` をシェルへ
            // 渡せば済むが、リモートでは解析済みの URL を直接ブラウザーへ渡すしかない。
            ShortcutTarget::WebUrl(uri) => LinkOpen::OpenUri(uri),
            ShortcutTarget::Broken(shown) => {
                LinkOpen::Report(AppError::ShortcutTargetNotFound(shown))
            }
            // シンボリックリンク（#2879）。参照先の文字列は読んでいないので、リンク自体の名前で知らせる。
            ShortcutTarget::LinkedDirectory => LinkOpen::EnterLinkedDirectory,
            ShortcutTarget::BrokenLink => {
                LinkOpen::Report(AppError::SymlinkTargetNotFound(link_name.to_string()))
            }
            ShortcutTarget::UnreadableLink => {
                LinkOpen::Report(AppError::SymlinkTargetUnreadable(link_name.to_string()))
            }
            ShortcutTarget::File | ShortcutTarget::Unresolved => LinkOpen::OpenDirectly,
        }
    }

    /// `.url` のリンク先クラウドへペイン内で遷移してよいか（#1055）。
    ///
    /// 「設定で有効」かつ「ログイン済み」の両方を満たすときだけ遷移する。どちらかを欠く状態で
    /// 遷移してもログイン確認ダイアログや列挙エラーになるだけで、ユーザーの目的（そのリンク先を
    /// 見る）は果たせない。ブラウザーへ落とせば少なくとも中身は見られる。
    fn can_open_location(state: &WindowState, target: &VirtualPath) -> bool {
        let Some(service) = target.service_type() else {
            return false;
        };
        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        if !crate::application::navigator::service_enabled(service, &config) {
            return false;
        }
        state
            .services
            .auth_services
            .get(service)
            .as_ref()
            .and_then(|auth| auth.is_authenticated().ok())
            .unwrap_or(false)
    }

    /// 起動系の失敗をこのコマンド群と同じ体裁で知らせる。
    ///
    /// `pub(crate)` なのは開くアプリの選択メニュー（#1919、`open_with_menu`）が同じ体裁で
    /// 返す必要があるため。あちらが自前の写しを持つと、同じ「外部アプリで開けませんでした」
    /// が経路によって別のタイトル・別の出し方になる。
    pub(crate) fn notify_error(window: HWND, error: &AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, error);
    }

    /// カレントフォルダーを作業ディレクトリにしてターミナルを開く（#877）。
    ///
    /// 対象は選択項目ではなく**アクティブペインのカレントフォルダー**なので、`..` にカーソルが
    /// あっても、何も選択していなくても同じ場所で開く。
    ///
    /// ローカルの実体フォルダー（UNC 共有を含む）でなければ開けない — ターミナルへ渡せるのは
    /// OS のファイルシステムパスだけで、クラウド／アーカイブ／疑似 FS には対応する実体が無い。
    /// コマンドはレジストリの `local_dest` で既にグレーアウトしているが、メニューを開いたあとに
    /// ペインが変わることもあるため、ここでも同じ判定をしてトーストで返す（#882 と同じ形）。
    pub fn open_terminal_here(state: &mut WindowState, window: HWND) {
        Self::open_current_folder_with(
            state,
            window,
            crate::fl!("toast-terminal-local-only"),
            crate::infrastructure::terminal_launch::open_terminal_at,
        );
    }

    /// カレントフォルダーを作業ディレクトリにして、**管理者として**ターミナルを開く（#1360）。
    ///
    /// 対象の決め方も有効条件も[通常版](Self::open_terminal_here)と同じで、違うのは
    /// `runas` verb で起こすことだけ。UAC の同意ダイアログは OS が出す。
    ///
    /// 同意しなかったときは `TerminalLaunch::Cancelled` が返るが、ここでは捨てる——
    /// 利用者が自分で断った操作に通知を出しても伝える情報が無い（Explorer も無言で終わる）。
    /// 「拒否のあと次の候補へ進まない」ことのほうが本質で、それは
    /// [`terminal_launch`](crate::infrastructure::terminal_launch) 側で固定してある。
    pub fn open_admin_terminal_here(state: &mut WindowState, window: HWND) {
        Self::open_current_folder_with(
            state,
            window,
            crate::fl!("toast-terminal-local-only"),
            |dir| crate::infrastructure::terminal_launch::open_admin_terminal_at(dir).map(|_| ()),
        );
    }

    /// カレントフォルダーを Windows のエクスプローラーで開く（#1360）。
    pub fn open_in_explorer_here(state: &mut WindowState, window: HWND) {
        Self::open_current_folder_with(
            state,
            window,
            crate::fl!("toast-explorer-local-only"),
            crate::infrastructure::explorer_launch::open_in_explorer,
        );
    }

    /// 「カレントフォルダーを外部で開く」3 コマンドの共通部（#877 / #1360）。
    ///
    /// 「対象を決める → 開けない場所ならトースト → 開く → 失敗を通知」の流れを 1 か所にする。
    /// ローカル限定の理由も判定も 3 つで同じで、違うのは**何で開くか**と**開けないときの
    /// 文言**だけ。分けて書くと、コマンドを足すたびに判定がずれて
    /// 「メニューには出るが押すと警告」が食い違って出る。
    fn open_current_folder_with(
        state: &mut WindowState,
        window: HWND,
        local_only_message: String,
        open: impl FnOnce(&std::path::Path) -> Result<(), AppError>,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_idx = state.ui.pane_manager.active_pane_index();
        let Some(dir) = Self::terminal_working_dir(state, active_idx) else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(local_only_message));
            }
            return;
        };

        // プロセス生成自体は速いので UI スレッドで呼ぶ（`.lnk` 解決と違い、応答しない
        // 共有を待つような読み取りは挟まらない）。
        //
        // **管理者版だけは例外で、UAC の同意を待つ間ここで止まる**（実測で 68 秒。
        // `ShellExecuteExW` は同意の結果が出るまで呼び出しスレッドで返らない）。既定の
        // Windows では同意ダイアログはセキュア デスクトップに出て、その間はどのアプリも
        // 操作できないため利用者からは止まって見えない。**「速いから」が管理者版にも
        // 当てはまるとは読まないこと**——ワーカーへ出す場合は COM の初期化ごと移す必要がある。
        if let Err(error) = open(&dir) {
            Self::notify_error(window, &error);
        }
    }

    /// ターミナルの作業ディレクトリにできるカレントフォルダー。できなければ `None`。
    ///
    /// 判定はコマンドの有効条件・コンテキストメニューへの掲載と同じ 1 か所
    /// （[`FileOperationController::local_physical_dest_ok`]）を共有する。分かれていると
    /// 「メニューには出るが押すと警告」がずれて出る。
    fn terminal_working_dir(state: &WindowState, pane_index: usize) -> Option<std::path::PathBuf> {
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        if !FileOperationController::local_physical_dest_ok(state, pane_index) {
            return None;
        }
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.get_current_path().fs_boundary_path())
    }

    /// `X`（[`menu::IDM_FILE_EXECUTE`](crate::presentation::components::menu::IDM_FILE_EXECUTE)）。
    /// フォルダーならその中へ移動し、それ以外は関連付け実行へ回す。
    ///
    /// **フォルダーの行き先は活性化（ダブルクリック / Enter）・`IDM_FILE_OPEN` と同じ 1 か所**
    /// （[`open_directory_listing_item`]）。以前はここに独自の導出（ピン留めだけ特別扱いし、
    /// Google Drive / Box を手書きし、残りは `from_physical`）があり、疑似ルートの合成
    /// リスティングでは行の実 URL を `Physical` に包むだけだったので `UnsupportedUrl` /
    /// `UnsupportedScheme` で止まっていた（#1718）。
    ///
    /// `..` は「開く場所」ではなく移動操作なので、活性化と同じ「上へ」へ流す（フィルター中でも
    /// 移動する #1442 の扱いまで揃う）。書庫（`Archive`）は `is_dir()` に含まれないため従来どおり
    /// 関連付け実行——`X` は「実行」であって、中へ入るのは活性化側の役目。
    ///
    /// [`open_directory_listing_item`]:
    ///     crate::presentation::windows::listview_notify_handler::open_directory_listing_item
    pub fn handle_execute_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        let Some(item) = NavigationController::get_focused_item(state, active_idx) else {
            return;
        };
        match item.file_type {
            crate::domain::FileType::Directory => {
                crate::presentation::windows::listview_notify_handler::open_directory_listing_item(
                    state, window, active_idx, &item,
                );
            }
            crate::domain::FileType::ParentDir => {
                NavigationController::navigate_go_up_ignoring_filter(state, window, active_idx);
            }
            _ => {
                Self::open_non_directory_item(state, active_idx, &item, window);
                LayoutController::restore_focus(state);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_observing_dialogs, create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;
    // 通知も確認も `AppMessage` の投函になった（#1957）ので、入口は配送まで回して観測する。
    use crate::tests::modal_pump::with_modal_pump;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    fn null_window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    /// 解決結果を固定し、解決を求められたパスを記録する `ShortcutResolver` の差し替え。
    struct StubShortcutResolver {
        target: ShortcutTarget,
        asked: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl crate::domain::shortcut::ShortcutResolver for StubShortcutResolver {
        fn resolve(&self, link_path: &Path) -> ShortcutTarget {
            self.asked.lock().unwrap().push(link_path.to_path_buf());
            self.target.clone()
        }

        /// リモート経路も同じ記録に載せる（どちらの入口を通ったかはジョブ側のテストで見る）。
        fn resolve_remote(
            &self,
            _fs: &dyn crate::domain::file_system::FileSystem,
            link_path: &Path,
            _kind: crate::domain::shortcut::LinkKind,
        ) -> ShortcutTarget {
            self.asked.lock().unwrap().push(link_path.to_path_buf());
            self.target.clone()
        }
    }

    /// `state` の解決バックエンドを差し替え、問い合わせ記録を覗く Arc を返す。
    fn stub_resolver(state: &mut WindowState, target: ShortcutTarget) -> Arc<Mutex<Vec<PathBuf>>> {
        let asked = Arc::new(Mutex::new(Vec::new()));
        state.services.shortcut_resolver = Arc::new(StubShortcutResolver {
            target,
            asked: asked.clone(),
        });
        asked
    }

    /// 解決完了メッセージを組み立てる。`job_id` / `view_id` は投入時のものと一致させる。
    fn resolved_payload(
        state: &WindowState,
        link: &Path,
        target: ShortcutTarget,
    ) -> crate::application::job_manager::ShortcutResolvedPayload {
        crate::application::job_manager::ShortcutResolvedPayload {
            job_id: state
                .ui
                .in_flight_shortcut
                .map(|(_, id)| id)
                .expect("解決ジョブが投入済みのはず"),
            pane_index: 0,
            view_id: state.ui.pane_manager.panes[0].active_tab().view_id,
            link_path: link.to_path_buf(),
            link_name: link
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            symlink_item: None,
            target,
        }
    }

    /// 列挙ジョブを実行する `JobManager` を据え、投入パスの受信口を返す（#977 の定型）。
    /// 実体は `pane_test_support` の共有版（#1715 で 2 か所の同一実装を 1 つへ寄せた）。
    fn attach_job_manager(state: &mut WindowState) -> mpsc::Receiver<VirtualPath> {
        crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(
            state,
        )
    }

    /// ターミナルの作業ディレクトリはアクティブペインのカレントで、選択項目には依らない（#877）。
    #[test]
    fn terminal_working_dir_is_the_current_folder_of_the_pane() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let state = create_test_state_with_fs(pane_fs);

        assert_eq!(
            FileExecuteController::terminal_working_dir(&state, 0),
            Some(PathBuf::from("C:\\"))
        );
    }

    /// ペインがローカル FS 以外（クラウド／アーカイブ／疑似 FS）を開いているときは開けない（#877）。
    ///
    /// 疑似ルート（`drives://` 等）もパスは `Physical` なので、パス種別だけでは弾けない。
    /// **ローカル FS の実体そのものか**まで見る `local_physical_dest_ok` を共有していることを、
    /// ペインの FS だけをアプリのローカル FS と別物にして確かめる。
    #[test]
    fn terminal_working_dir_is_none_outside_the_local_filesystem() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());

        assert_eq!(FileExecuteController::terminal_working_dir(&state, 0), None);
    }

    /// 実行の分岐は **アクティブペインの FS** で決まる（#857）。従来はペインに関わらず
    /// `services.file_system`（＝常にローカル FS）を使っており、クラウド上の項目でも
    /// ローカル FS の `ShellExecuteW` へ落ちていた。
    #[test]
    fn open_file_item_dispatches_to_active_pane_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let global_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = global_fs.clone();

        let path = PathBuf::from("C:\\a.txt");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.txt", w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Execute(path.clone())),
            "ペインの FS で実行されるべき: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            !global_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "グローバル FS は使われないべき: {:?}",
            global_fs.get_calls()
        );
    }

    /// ごみ箱の項目は実行しない（#1672）。ごみ箱の一覧が持つパスは
    /// `C:\$Recycle.Bin\{SID}\$R…` という内部表現で、素通しすると**削除済みファイルが関連付け
    /// アプリで開く**（実体は残っているので `ShellExecuteW` は成功してしまう）。フォルダー側の
    /// 遷移を止める `Navigator::prepare_set_path` と同じ述語で、同じ結論に揃える。
    ///
    /// ペインの FS はシェル能力ありにしてある——**能力が無いから開かない**のではなく、
    /// **開ける FS でも開かない**ことがここの主張。
    #[test]
    fn open_file_item_refuses_items_in_the_recycle_bin() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());

        let path = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA.txt");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "report.txt", w)
        });

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "削除済みファイルを実行してはいけない: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "無反応にせず理由を知らせるべき"
        );
    }

    /// **参照先**がごみ箱の中のショートカットも実行しない（#1672）。
    ///
    /// `open_file_item` のガードはリンク項目**自身**のパスを見るので、ごみ箱の外に置かれた
    /// `.lnk` が `$R…` を指す組み合わせはそこを素通りし、解決結果の到着という別の入口から
    /// 実行へ抜ける。実行はローカル FS（`services.file_system`）で行われる点にも注意。
    #[test]
    fn shortcut_resolved_refuses_a_target_inside_the_recycle_bin() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        state.services.file_system = local_fs.clone();
        let _requested_paths = attach_job_manager(&mut state);
        let target = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA.txt");
        let _asked = stub_resolver(&mut state, ShortcutTarget::LocalFile(target.clone()));

        // リンク項目自身はごみ箱の外（＝`open_file_item` のガードには当たらない）。
        let lnk = PathBuf::from(r"C:\work\deleted.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "deleted.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::LocalFile(target));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            !local_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "参照先がごみ箱の中なら実行してはいけない: {:?}",
            local_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "無反応にせず理由を知らせるべき"
        );
    }

    /// 利用者が作った同名フォルダーの中身は従来どおり開く（#1672 のガードが広すぎないこと。
    /// PR#1685 レビュー P2）。
    ///
    /// `$Recycle.Bin` は一般のディレクトリ名として作成できる。実体はボリュームのルート直下に
    /// しか無いので、深さを問わず照合すると `C:\work\$Recycle.Bin\notes.txt` が開けなくなる。
    #[test]
    fn open_file_item_still_opens_a_same_named_folder_that_is_not_at_a_volume_root() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());

        let path = PathBuf::from(r"C:\work\$Recycle.Bin\notes.txt");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "notes.txt", w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Execute(path.clone())),
            "ボリューム直下でなければ通常のフォルダー: {:?}",
            pane_fs.get_calls()
        );
    }

    /// シェル能力が無い FS（クラウド）は Web URL 能力へフォールバックする。
    ///
    /// Office 対象拡張子なのでまず `document_url()` を試し、取れなければ `browser_url()`
    /// へ落ちる（#858）。どちらも失敗したら無反応にせずエラーを通知する
    /// （トースト未設定時はダイアログ）。
    #[test]
    fn open_file_item_falls_back_to_web_openable_and_reports_failure() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());

        let path = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/a.xlsx");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.xlsx", w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::DocumentUrl(path.clone())),
            "Office 対象拡張子はまず直リンクを試すべき: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::BrowserUrl(path.clone())),
            "直リンクが取れなければブラウザー URL へ落ちるべき: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "失敗は無反応にせず通知するべき"
        );
    }

    /// Office 対象外の拡張子では直リンクを問い合わせず、ブラウザー経路へ直行する（#858）。
    ///
    /// `document_url()` は API 往復を伴う FS（個人用 OneDrive）があるため、結果を捨てると
    /// 分かっている呼び出しで UI スレッドを待たせてはいけない。
    #[test]
    fn open_file_item_skips_document_url_for_non_office_extension() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let (mut state, _dialog) = create_test_state_observing_dialogs(pane_fs.clone());

        let path = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/a.pdf");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.pdf", w)
        });

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::DocumentUrl(_))),
            "Office 対象外では直リンクを問い合わせないべき: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::BrowserUrl(path.clone())),
            "ブラウザー URL を使うべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// どちらの能力も持たない FS（SFTP / FTP / 書庫の中など）のファイルは、トーストで断らずに
    /// 一時フォルダーへ取得するジョブを投入する（#2880）。#858 までは「開く先が無い」通知で
    /// 終わっていた。起動は取得の完了通知の後なので、ここではまだ何も実行されない。
    #[test]
    fn open_file_item_fetches_a_file_on_a_filesystem_without_open_capability() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        // ペインの FS をアプリのローカル FS と別物にする（同一だと「ローカル実体」と判定される）。
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        state.services.file_system = local_fs.clone();
        attach_job_manager(&mut state);
        let temp = tempfile::tempdir().unwrap();
        state.ui.remote_opens.root = temp.path().to_path_buf();
        let since = state.services.job_manager.as_ref().unwrap().next_job_id();

        let path = PathBuf::from("archive://a.zip/a.xlsx");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.xlsx", w)
        });
        // ジョブは別スレッドで取得先のフォルダーを作る。終わる前に `temp` を捨てると、捨てた後に
        // 作り直されて実際の %TEMP% に残る（セルフレビュー指摘）。
        let jm = state.services.job_manager.as_ref().unwrap();
        crate::tests::wait::until(|| !jm.has_pending_since(since), "取得ジョブの終了");

        let pending = state.ui.remote_opens.pending_locals();
        assert_eq!(pending.len(), 1, "取得ジョブを投入するべき");
        assert!(
            pending[0].starts_with(temp.path()),
            "取得先は開く用の置き場所の下: {:?}",
            pending[0]
        );
        assert_eq!(
            pending[0].file_name().and_then(|n| n.to_str()),
            Some("a.xlsx"),
            "関連付けが効くよう名前と拡張子を保つ"
        );
        assert!(
            dialog.error_calls.lock().unwrap().is_empty(),
            "「開く先が無い」と通知してはならない: {:?}",
            dialog.error_calls.lock().unwrap()
        );
        for fs in [&pane_fs, &local_fs] {
            assert!(
                !fs.get_calls()
                    .iter()
                    .any(|c| matches!(c, CallLog::Execute(_))),
                "取得が済むまで実行してはならない: {:?}",
                fs.get_calls()
            );
        }
    }

    /// URL 解決の失敗は、能力を持たない FS と**同じ**「開く先が無い」通知にする（#858）。
    ///
    /// provider 固有エラー（`GoogleDriveError` 等）のまま通知すると `severity()` が
    /// `Blocking` になり、URL を引けなかっただけでモーダルダイアログが出てしまう
    /// （受け入れ条件は「トーストが出る」）。生のエラー文言を見せないことも併せて押さえる。
    #[test]
    fn open_file_item_normalizes_url_resolution_failure() {
        // URL 未登録の web_openable FS ＝ browser_url() が provider エラーで失敗する状況。
        let resolving_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let (mut state, resolving_dialog) =
            create_test_state_observing_dialogs(resolving_fs.clone());
        let path = PathBuf::from("gdrive://abc123");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.pdf", w)
        });

        // 「開く先が無い」通知そのものの文言。能力の無い FS は #2880 から取得して開くので、
        // 比較の基準は通知を直接出して作る。
        let no_capability_fs = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, no_capability_dialog) =
            create_test_state_observing_dialogs(no_capability_fs);
        with_modal_pump(&mut state, |_, w| {
            FileExecuteController::notify_error(w, &AppError::ExternalOpenUnavailable)
        });

        let resolving = resolving_dialog.error_calls.lock().unwrap();
        let no_capability = no_capability_dialog.error_calls.lock().unwrap();
        assert_eq!(resolving.len(), 1, "URL 解決失敗は通知するべき");
        assert_eq!(
            resolving[0].1, no_capability[0].1,
            "URL を解決できない場合も『開く先が無い』と同じ通知にするべき"
        );
        assert!(
            !resolving[0].1.contains("gdrive://abc123"),
            "provider 固有エラーの生文言を見せるべきではない: {}",
            resolving[0].1
        );
    }

    /// `.lnk` を開いたとき、解決は**その場で行わず**背景ジョブへ投げる（#1054）。
    ///
    /// 解決はネットワーク I/O を伴い、応答しない UNC 共有では戻らない。UI スレッドで
    /// 走らせると「開く」を押した瞬間にウィンドウが固まる。投入した時点でシェル実行は
    /// 保留され、結果待ちになる。
    #[test]
    fn open_file_item_defers_shortcut_resolution_to_background() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\folder.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "folder.lnk", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "解決ジョブを投入して待ちに入るべき"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "解決前にシェルへ渡すべきではない: {:?}",
            pane_fs.get_calls()
        );
        // 解決はワーカースレッドで走るので、問い合わせが届くまで待つ。
        crate::tests::wait::until(
            || !asked.lock().unwrap().is_empty(),
            "背景ジョブからの解決要求",
        );
        assert_eq!(
            *asked.lock().unwrap(),
            vec![lnk],
            "背景ジョブが `.lnk` の解決を要求するべき"
        );
    }

    /// `.url` も `.lnk` と同じく背景ジョブで解決する（#1055）。読み取り先がネットワーク共有の
    /// ことがあり、UI スレッドで読むと固まる。
    #[test]
    fn open_file_item_defers_url_shortcut_resolution_to_background() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let url = PathBuf::from("C:\\team.url");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &url, "team.url", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "`.url` も解決ジョブを投入して待ちに入るべき"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "解決前にブラウザーへ渡すべきではない: {:?}",
            pane_fs.get_calls()
        );
        crate::tests::wait::until(
            || !asked.lock().unwrap().is_empty(),
            "背景ジョブからの解決要求",
        );
        assert_eq!(
            *asked.lock().unwrap(),
            vec![url],
            "背景ジョブが `.url` の解決を要求するべき"
        );
    }

    /// `.lnk` 以外では解決を挟まず、その場でシェル実行する。無関係な拡張子で背景ジョブを
    /// 起こさない。
    #[test]
    fn open_file_item_skips_shortcut_resolution_for_other_extensions() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let path = PathBuf::from("C:\\a.txt");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.txt", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_none(),
            "`.lnk` 以外では解決ジョブを投入しないべき"
        );
        assert!(
            asked.lock().unwrap().is_empty(),
            "`.lnk` 以外では解決を呼ばないべき: {:?}",
            asked.lock().unwrap()
        );
        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(path)),
            "従来どおりその場でシェル実行されるべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// 拡張子の判定は大文字小文字を区別しない（`SHORTCUT.LNK` も対象）。
    #[test]
    fn open_file_item_resolves_shortcut_case_insensitively() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\SHORTCUT.LNK");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "SHORTCUT.LNK", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "大文字の `.LNK` も解決対象にするべき"
        );
    }

    /// `JobManager` が無い（ヘッドレス）ときは投入できないので、従来経路へ落として
    /// 無反応にしない。
    #[test]
    fn open_file_item_falls_back_to_shell_without_job_manager() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        assert!(state.services.job_manager.is_none());

        let lnk = PathBuf::from("C:\\app.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "app.lnk", w)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(lnk)),
            "投入できないなら `.lnk` をそのままシェルへ委ねるべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// フォルダー参照先の解決結果を受けたら、**シェルへ渡さず**アクティブペインを参照先へ
    /// 遷移させる（#1054）。シェルに丸投げするとエクスプローラーが別プロセスで起動する。
    #[test]
    fn shortcut_resolved_navigates_to_directory_target() {
        let target = PathBuf::from("C:\\link_target");
        let pane_fs =
            Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\link_target"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\folder.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "folder.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::Directory(target.clone()));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        let requested = requested_paths
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("参照先フォルダーへの列挙が投入されるべき");
        assert_eq!(
            requested,
            VirtualPath::from_physical(target),
            "解決した参照先へ遷移するべき"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "フォルダー参照先ではシェル実行に落ちないべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// SFTP 相当（シェル能力なし）の FS のシンボリックリンク行で `X` / Enter を押すと、ファイルとして
    /// 開く前に**参照先の種別の確認を背景ジョブへ投入**する（#2879）。以前は `Symlink` がそのまま
    /// ファイル経路へ落ち、フォルダーへのリンクで「URL を取得できません」の通知になっていた。
    #[test]
    fn symlink_row_on_non_shell_filesystem_defers_to_resolution() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]));
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let row = symlink_row("C:\\upload\\link");

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_non_directory_item(s, 0, &row, w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "シンボリックリンクは参照先の確認を待つべき"
        );
        assert!(
            !pane_fs.get_calls().iter().any(|c| matches!(
                c,
                CallLog::BrowserUrl(_) | CallLog::DocumentUrl(_) | CallLog::Execute(_)
            )),
            "確認前にファイルとして開かないべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// ローカル（シェル能力あり）の `Symlink` 行は従来どおりシェルへ渡す（#2879）。ローカルでは
    /// フォルダーへのリンクは `Directory` として列挙されるので、ここに来るのはファイルへのリンク。
    #[test]
    fn symlink_row_on_shell_filesystem_still_executes() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let row = symlink_row("C:\\work\\tool.exe");

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_non_directory_item(s, 0, &row, w)
        });

        assert!(state.ui.in_flight_shortcut.is_none());
        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Execute(row.path.clone())),
            "ローカルのシンボリックリンクはシェル実行のまま: {:?}",
            pane_fs.get_calls()
        );
    }

    /// 参照先がフォルダーと分かったら、**リンク行そのもの**をフォルダー行として開く（#2879）。
    /// 行き先はリンクのパスで、参照先のパスではない。ファイルとしても開かない。
    #[test]
    fn symlink_resolved_to_directory_enters_the_link_row() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let row = symlink_row("C:\\upload\\link");

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_non_directory_item(s, 0, &row, w)
        });
        let mut payload = resolved_payload(&state, &row.path, ShortcutTarget::LinkedDirectory);
        payload.symlink_item = Some(row.clone());
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        let requested = requested_paths
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("リンク行への列挙が投入されるべき");
        assert_eq!(requested, VirtualPath::from_physical(row.path.clone()));
        assert!(
            !pane_fs.get_calls().iter().any(|c| matches!(
                c,
                CallLog::BrowserUrl(_) | CallLog::DocumentUrl(_) | CallLog::Execute(_)
            )),
            "フォルダーへのリンクをファイルとして開かないべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// ファイルを指すシンボリックリンクの名前が `.url` / `.lnk` なら、たどった後で**リンクファイルの
    /// 解決へ続ける**（#2879 の PR レビュー P2）。以前はリンク越しに中身を読んで参照先を開けていた。
    /// `File`（SFTP のファイル）と `Unresolved`（たどれない FTP）のどちらでも同じ。
    #[test]
    fn symlink_to_a_file_named_like_a_shortcut_continues_to_link_resolution() {
        for target in [ShortcutTarget::File, ShortcutTarget::Unresolved] {
            let pane_fs = Arc::new(MockFileSystem::new(vec![]));
            let mut state = create_test_state_with_fs(pane_fs.clone());
            let _requested_paths = attach_job_manager(&mut state);
            let asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);
            let row = symlink_row("C:\\upload\\alias.url");

            with_modal_pump(&mut state, |s, w| {
                FileExecuteController::open_non_directory_item(s, 0, &row, w)
            });
            let mut payload = resolved_payload(&state, &row.path, target.clone());
            payload.symlink_item = Some(row.clone());
            let first = payload.job_id;
            with_modal_pump(&mut state, |s, w| {
                FileExecuteController::handle_shortcut_resolved(s, w, payload)
            });

            assert!(
                state
                    .ui
                    .in_flight_shortcut
                    .is_some_and(|(_, id)| id != first),
                "{target:?}: `.url` という名前のリンクはリンクファイルの解決を新たに投入するべき"
            );
            crate::tests::wait::until(
                || !asked.lock().unwrap().is_empty(),
                "背景ジョブからのリンクファイル解決の要求",
            );
            assert_eq!(*asked.lock().unwrap(), vec![row.path.clone()]);
        }
    }

    /// 参照先の無い／確かめられないシンボリックリンクは、**リンク自体の名前**を添えて知らせる（#2879）。
    #[test]
    fn broken_symlink_is_reported_with_the_link_name() {
        match FileExecuteController::link_open_for(
            ShortcutTarget::BrokenLink,
            "2879dangling",
            |_| true,
        ) {
            LinkOpen::Report(AppError::SymlinkTargetNotFound(name)) => {
                assert_eq!(name, "2879dangling")
            }
            other => panic!("リンク名つきの通知になるべき: {other:?}"),
        }
        match FileExecuteController::link_open_for(ShortcutTarget::UnreadableLink, "x", |_| true) {
            LinkOpen::Report(AppError::SymlinkTargetUnreadable(name)) => assert_eq!(name, "x"),
            other => panic!("リンク名つきの通知になるべき: {other:?}"),
        }
    }

    /// 一覧のシンボリックリンク行（SFTP の `readdir` と同じく種別は `Symlink`、サイズは参照先文字列長）。
    fn symlink_row(path: &str) -> crate::domain::FileItem {
        let path = PathBuf::from(path);
        crate::domain::FileItem::new(
            path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            crate::domain::FileType::Symlink,
            8,
            None,
            0,
        )
    }

    /// ファイル参照先はシェルへ委ねる。実行対象は解決後のパスではなく **`.lnk` 自体**
    /// （引数・作業ディレクトリ・表示状態を効かせるため）。
    #[test]
    fn shortcut_resolved_executes_shortcut_itself_for_file_target() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\app.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "app.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::File);
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(lnk)),
            "`.lnk` 自体が実行されるべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// 参照先を判定できない `.lnk`（シェル名前空間項目など）は従来経路へフォールバックする。
    /// 無反応にしてはいけない。
    #[test]
    fn shortcut_resolved_falls_back_when_unresolved() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\control-panel.lnk");
        FileExecuteController::open_file_item(
            &mut state,
            0,
            &lnk,
            "control-panel.lnk",
            null_window(),
        );
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::Unresolved);
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(lnk)),
            "解決できない `.lnk` はシェルへ委ねるべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// リンク切れの `.lnk` はシェルへ渡さない（渡すとシェルの修復ダイアログが出る）。
    /// 代わりに参照先パスつきで通知する。
    #[test]
    fn shortcut_resolved_reports_broken_without_shell_execute() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        // 参照先パスが文言へ差し込まれることを見るので i18n を実際に読み込む
        // （未初期化だとメッセージキーがそのまま返り、差し込みを検証できない）。
        crate::tests::i18n::init_i18n();

        let lnk = PathBuf::from("C:\\broken.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "broken.lnk", w)
        });
        let payload = resolved_payload(
            &state,
            &lnk,
            ShortcutTarget::Broken("C:\\gone\\target.txt".to_string()),
        );
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "リンク切れをシェルへ渡すべきではない: {:?}",
            pane_fs.get_calls()
        );
        let errors = dialog.error_calls.lock().unwrap();
        assert_eq!(errors.len(), 1, "リンク切れは無反応にせず通知するべき");
        assert!(
            errors[0].1.contains("C:\\gone\\target.txt"),
            "どの参照先が見つからないのかを示すべき: {}",
            errors[0].1
        );
    }

    /// 投入中の解決を上書きしたら、古い結果は捨てる（#1054）。
    ///
    /// 応答しない参照先を開いた後に別の `.lnk` を開くと、先の結果が後から届く。採用すると
    /// ユーザーが最後に指示していない場所へ勝手に遷移してしまう。
    #[test]
    fn shortcut_resolved_discards_stale_result() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\stale"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let first = PathBuf::from("C:\\slow.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &first, "slow.lnk", w)
        });
        let stale = resolved_payload(
            &state,
            &first,
            ShortcutTarget::Directory(PathBuf::from("C:\\stale")),
        );

        // 2 本目の解決要求で in-flight が差し替わる（1 本目はキャンセル済み）。
        let second = PathBuf::from("C:\\other.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &second, "other.lnk", w)
        });

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, stale)
        });

        assert!(
            requested_paths
                .recv_timeout(Duration::from_millis(300))
                .is_err(),
            "古い解決結果で遷移してはいけない"
        );
        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "新しい要求の待ちは残っているべき"
        );
    }

    /// [`LinkOpen`] の判別子。行き先そのものではなく「どの経路へ振り分けたか」を比べる。
    #[derive(Debug, PartialEq, Eq)]
    enum LinkOpenKind {
        Navigate,
        OpenUri,
        ExecuteLocal,
        OpenDirectly,
        EnterLinkedDirectory,
        Report,
    }

    fn kind_of(open: &LinkOpen) -> LinkOpenKind {
        match open {
            LinkOpen::Navigate(_) => LinkOpenKind::Navigate,
            LinkOpen::OpenUri(_) => LinkOpenKind::OpenUri,
            LinkOpen::ExecuteLocal(_) => LinkOpenKind::ExecuteLocal,
            LinkOpen::OpenDirectly => LinkOpenKind::OpenDirectly,
            LinkOpen::EnterLinkedDirectory => LinkOpenKind::EnterLinkedDirectory,
            LinkOpen::Report(_) => LinkOpenKind::Report,
        }
    }

    /// 解決結果 → 行き先の対応表（#1054 / #1055）。ここが崩れると「開く」の挙動が丸ごと変わる。
    #[test]
    fn link_open_for_maps_each_target_kind() {
        let cloud = VirtualPath::from_string("https://www.dropbox.com/home/Projects");
        // (説明, 解決結果, クラウドを開けるか, 期待する行き先)
        let cases: Vec<(&str, ShortcutTarget, bool, LinkOpenKind)> = vec![
            (
                "ローカルのフォルダー参照先はペイン内遷移",
                ShortcutTarget::Directory(PathBuf::from("C:\\link_target")),
                false,
                LinkOpenKind::Navigate,
            ),
            (
                "有効かつログイン済みのクラウドはペイン内遷移",
                ShortcutTarget::Location(cloud.clone()),
                true,
                LinkOpenKind::Navigate,
            ),
            (
                "無効／未ログインのクラウドは従来経路（＝ブラウザー）",
                ShortcutTarget::Location(cloud.clone()),
                false,
                LinkOpenKind::OpenDirectly,
            ),
            (
                "有効かつログイン済みのクラウド上のファイルは外部で開く（#1063）",
                ShortcutTarget::CloudFile {
                    location: cloud.clone(),
                    uri: "ms-excel:ofe|u|https://contoso.sharepoint.com/a.xlsx".to_string(),
                },
                true,
                LinkOpenKind::OpenUri,
            ),
            (
                "無効／未ログインのクラウド上のファイルは従来経路（＝ブラウザー）",
                ShortcutTarget::CloudFile {
                    location: cloud.clone(),
                    uri: "ms-excel:ofe|u|https://contoso.sharepoint.com/a.xlsx".to_string(),
                },
                false,
                LinkOpenKind::OpenDirectly,
            ),
            (
                "ローカル上の `.lnk` のファイル参照先は従来経路（＝`.lnk` 自体を実行）",
                ShortcutTarget::File,
                true,
                LinkOpenKind::OpenDirectly,
            ),
            (
                "リモート上の `.lnk` のファイル参照先は解決後のパスを実行（#1062）",
                ShortcutTarget::LocalFile(PathBuf::from("C:\\link_target\\app.exe")),
                true,
                LinkOpenKind::ExecuteLocal,
            ),
            (
                "リモート上の `.url` の一般 Web URL はそのままブラウザーへ（#1062）",
                ShortcutTarget::WebUrl("https://example.com/docs".to_string()),
                false,
                LinkOpenKind::OpenUri,
            ),
            (
                "判定できないリンクは従来経路",
                ShortcutTarget::Unresolved,
                true,
                LinkOpenKind::OpenDirectly,
            ),
            (
                "リンク切れは通知（シェルへ渡さない）",
                ShortcutTarget::Broken("C:\\gone\\target.txt".to_string()),
                true,
                LinkOpenKind::Report,
            ),
            (
                "フォルダーへのシンボリックリンクはリンク行をフォルダーとして開く（#2879）",
                ShortcutTarget::LinkedDirectory,
                false,
                LinkOpenKind::EnterLinkedDirectory,
            ),
            (
                "参照先の無いシンボリックリンクは通知（#2879）",
                ShortcutTarget::BrokenLink,
                true,
                LinkOpenKind::Report,
            ),
            (
                "参照先を確かめられないシンボリックリンクも通知（ファイル経路へ落とさない、#2879）",
                ShortcutTarget::UnreadableLink,
                true,
                LinkOpenKind::Report,
            ),
        ];

        for (desc, target, can_open, expected) in cases {
            let actual = FileExecuteController::link_open_for(target, "link", |_| can_open);
            assert_eq!(kind_of(&actual), expected, "{desc}: {actual:?}");
        }
    }

    /// 開けるクラウドの遷移先は**クラウドの `VirtualPath` そのまま**（#1055）。
    /// 物理パスへ落とすと `https://…` がローカルパス扱いになり、列挙先が消える。
    #[test]
    fn link_open_for_keeps_cloud_virtual_path() {
        let cloud = VirtualPath::from_string("https://www.dropbox.com/home/Projects");
        match FileExecuteController::link_open_for(
            ShortcutTarget::Location(cloud.clone()),
            "link",
            |_| true,
        ) {
            LinkOpen::Navigate(target) => assert_eq!(target, cloud),
            other => panic!("ペイン内遷移になるべき: {other:?}"),
        }
    }

    /// クラウド上のファイルは**背景ジョブが確定させた URI をそのまま**外部へ渡す（#1063）。
    /// UI 側で組み立て直すと、個人用 OneDrive の CID 往復が UI スレッドに戻ってしまう。
    #[test]
    fn link_open_for_keeps_resolved_uri() {
        let uri = "ms-excel:ofe|u|https://contoso.sharepoint.com/sites/T/Docs/a.xlsx";
        let target = ShortcutTarget::CloudFile {
            location: VirtualPath::from_string(
                "https://contoso.sharepoint.com/sites/T/Docs/a.xlsx",
            ),
            uri: uri.to_string(),
        };
        match FileExecuteController::link_open_for(target, "link", |_| true) {
            LinkOpen::OpenUri(actual) => assert_eq!(actual, uri),
            other => panic!("外部で開く経路になるべき: {other:?}"),
        }
    }

    /// 対象サービスが無効／未ログインのときは無反応にせず、`.url` 自体をシェルへ渡す（#1055）。
    /// テスト用 `WindowState` は設定も認証も未投入なので、この「利用不可」状態そのもの。
    #[test]
    fn shortcut_resolved_executes_url_file_when_cloud_unavailable() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let url = PathBuf::from("C:\\team.url");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &url, "team.url", w)
        });
        let payload = resolved_payload(
            &state,
            &url,
            ShortcutTarget::Location(VirtualPath::from_string(
                "https://www.dropbox.com/home/Projects",
            )),
        );
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(url)),
            "利用できないクラウドは `.url` 自体をシェルへ委ねるべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// **シェル能力を持たない FS**（クラウド／WebDAV／FTP／SFTP／アーカイブ）上の `.lnk` も
    /// 解決ジョブへ載せる（#1062）。
    ///
    /// 以前は解決の投入がシェル経路の内側にあったため、クラウド上の `.lnk` は素通りして
    /// `browser_url()` が開くだけ＝ショートカットとして機能しなかった。
    #[test]
    fn open_file_item_resolves_shortcuts_on_non_shell_filesystem() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/folder.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "folder.lnk", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "クラウド上の `.lnk` も解決ジョブを投入して待ちに入るべき"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::BrowserUrl(_) | CallLog::DocumentUrl(_))),
            "解決前にブラウザーへ渡すべきではない: {:?}",
            pane_fs.get_calls()
        );
        crate::tests::wait::until(
            || !asked.lock().unwrap().is_empty(),
            "背景ジョブからの解決要求",
        );
        assert_eq!(
            *asked.lock().unwrap(),
            vec![lnk],
            "背景ジョブがクラウド上の `.lnk` の解決を要求するべき"
        );
    }

    /// パスが不透明 ID の FS（Google Drive / Box）では**表示名**で `.lnk` を見分ける（#1062）。
    /// パスだけを見ると `gdrive://<id>` に拡張子が無く、解決が投入されない。
    #[test]
    fn open_file_item_detects_shortcut_by_display_name_on_opaque_path() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let path = PathBuf::from("gdrive://abc123");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "folder.lnk", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "表示名が `.lnk` なら解決対象にするべき"
        );
    }

    /// 解決できなかったクラウド上のリンク項目は、**従来経路**（＝ブラウザー URL）へ落とす
    /// （#1062）。従来経路をシェル実行に固定すると、シェル能力の無い FS では無反応になる。
    #[test]
    fn shortcut_resolved_falls_back_to_web_open_on_non_shell_filesystem() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/x.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "x.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::Unresolved);
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::BrowserUrl(lnk)),
            "解決できないクラウド上の `.lnk` はブラウザー URL へ落とすべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// リモート上の `.lnk` のファイル参照先は、**ローカル FS** のシェル経路で実行する（#1062）。
    ///
    /// 参照先は必ずローカル物理パスなので、リンク項目が置かれているペインの FS
    /// （シェル能力なし）では開けない。ここだけはグローバルのローカル FS を使う。
    #[test]
    fn shortcut_resolved_executes_local_file_target_via_local_filesystem() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = local_fs.clone();
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/app.lnk");
        let target = PathBuf::from("C:\\Program Files\\app.exe");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "app.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::LocalFile(target.clone()));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            local_fs.get_calls().contains(&CallLog::Execute(target)),
            "解決後のローカル参照先を実行するべき: {:?}",
            local_fs.get_calls()
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "リンク項目の置き場所の FS では実行できない: {:?}",
            pane_fs.get_calls()
        );
    }

    /// 解決後のローカル参照先にも `[[open_rules]]` が効く（#1358）。
    ///
    /// 照合するのは `.lnk` の名前（`app.lnk`）ではなく**参照先の名前**（`app.md`）。この枝が
    /// 開くのは参照先のファイルそのものなので、一覧から直接開いたときと違うアプリで開いては
    /// 説明が付かない。
    ///
    /// 上の `shortcut_resolved_executes_local_file_target_via_local_filesystem` は
    /// `config_repository` を据えていない＝振り分け 0 件なので、**この配線を消しても緑のまま**に
    /// なる。`open_directly` 側と同じ理由で、配線そのものを縛るテストを別に置く。
    #[test]
    fn an_open_rule_also_applies_to_a_resolved_local_link_target() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = local_fs.clone();
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);
        // 実在しない実行ファイルを指す（起動は失敗して通知へ落ちるが、**シェルへ渡さない**
        // ことがここの主張なのでそれでよい）。
        state.services.config_repository =
            Some(Arc::new(FixedConfigStore(open_rules_config(&[(
                "*.md",
                "nextfiler-test-no-such-app.exe",
            )]))));

        let lnk = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/app.lnk");
        let target = PathBuf::from(r"C:\docs\app.md");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "app.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::LocalFile(target.clone()));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            !local_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "参照先の名前が振り分けに一致したらシェルの関連付けは呼ばない: {:?}",
            local_fs.get_calls()
        );
    }

    /// 参照先の名前が一致しなければ、従来どおりシェルの関連付けで実行する（#1358）。
    ///
    /// 一致しない側も見ないと、上のテストは「振り分けを引いたから止まった」のか
    /// 「そもそも実行しなくなった」のかを区別できない。
    #[test]
    fn an_unmatched_link_target_still_goes_to_the_shell() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = local_fs.clone();
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);
        state.services.config_repository =
            Some(Arc::new(FixedConfigStore(open_rules_config(&[(
                "*.md", "md.exe",
            )]))));

        let lnk = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/app.lnk");
        let target = PathBuf::from(r"C:\Program Files\app.exe");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "app.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::LocalFile(target.clone()));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            local_fs.get_calls().contains(&CallLog::Execute(target)),
            "一致しない参照先は関連付けへ落ちるべき: {:?}",
            local_fs.get_calls()
        );
    }

    /// 陳腐化判定は非シェル FS でも効く（#1062）。`JobId` の照合は FS 能力に依らない。
    #[test]
    fn shortcut_resolved_discards_stale_result_on_non_shell_filesystem() {
        let pane_fs = Arc::new(
            MockFileSystem::new(vec!["https://contoso.sharepoint.com/sites/T/Docs"]).web_openable(),
        );
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let first = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/slow.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &first, "slow.lnk", w)
        });
        let stale = resolved_payload(
            &state,
            &first,
            ShortcutTarget::Directory(PathBuf::from("C:\\stale")),
        );

        // 2 本目の解決要求で in-flight が差し替わる（1 本目はキャンセル済み）。
        let second = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/other.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &second, "other.lnk", w)
        });

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, stale)
        });

        assert!(
            requested_paths
                .recv_timeout(Duration::from_millis(300))
                .is_err(),
            "古い解決結果で遷移してはいけない"
        );
        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "新しい要求の待ちは残っているべき"
        );
    }

    /// リンク切れの通知はトースト（Recoverable）で、モーダルにはしない。
    #[test]
    fn broken_shortcut_error_is_recoverable() {
        use crate::domain::error::ErrorSeverity;
        assert_eq!(
            AppError::ShortcutTargetNotFound("C:\\x".into()).severity(),
            ErrorSeverity::Recoverable
        );
    }

    /// 解決の途中でユーザーが別の場所へ移動したら、その解決は捨てる（#1054）。
    ///
    /// 応答しない参照先の解決は数秒かかる。その間に移動したユーザーを、後から届いた結果で
    /// 引き戻してはいけない。ナビゲーションの唯一の入口 `request_navigation` で捨てる。
    #[test]
    fn navigation_cancels_pending_shortcut_resolution() {
        let pane_fs =
            Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\elsewhere"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\slow.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "slow.lnk", w)
        });
        let pending = state
            .ui
            .in_flight_shortcut
            .map(|(_, id)| id)
            .expect("解決ジョブが投入済みのはず");

        // ユーザーが別の場所へ移動する。
        NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            0,
            VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );

        assert!(
            state.ui.in_flight_shortcut.is_none(),
            "移動したら解決待ちは捨てるべき"
        );

        // 遅れて届いた結果は採用しない（`job_id` が一致しない）。
        let stale = crate::application::job_manager::ShortcutResolvedPayload {
            job_id: pending,
            pane_index: 0,
            view_id: state.ui.pane_manager.panes[0].active_tab().view_id,
            link_path: lnk,
            link_name: "slow.lnk".to_string(),
            symlink_item: None,
            target: ShortcutTarget::Directory(PathBuf::from("C:\\link_target")),
        };
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, stale)
        });
        assert!(
            state.ui.in_flight_shortcut.is_none(),
            "捨てた解決で状態を書き換えないべき"
        );
    }

    /// 捨てるのは**投入元ペインの移動だけ**（#1106）。待ちは UI 全体で 1 個なので、ペインを
    /// 見ずに捨てると、ペイン 0 でリンクの解決を待っている間にペイン 1 を移動しただけで
    /// ペイン 0 の「開く」が無反応で終わる（解決を背景化した #1054 以降、その操作は現実に可能）。
    /// トーストもエラーも出ない無反応なので、実機では原因が分かりにくい。
    ///
    /// #1087 の `other_panes_navigation_keeps_pending_duplicate_resolution` と同型。
    #[test]
    fn other_panes_navigation_keeps_pending_shortcut_resolution() {
        let pane_fs =
            Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\elsewhere"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        push_second_pane(&mut state);
        let requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\slow.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "slow.lnk", w)
        });
        let pending = state
            .ui
            .in_flight_shortcut
            .expect("解決ジョブが投入済みのはず");
        assert_eq!(pending.0, 0, "投入元ペインを併せて保持するべき");

        // ペイン 1 が別フォルダーへ移動する（ペイン 0 のタブは動いていない）。
        NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            1,
            VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );
        // 移動が実際に `request_navigation` を通ったことを列挙要求で押さえる。これが無いと、
        // ナビゲーション自体が空振りしていても下の assert が通ってしまう。
        assert!(
            requested_paths
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .is_ok(),
            "ペイン 1 のナビゲーションが列挙まで到達しているべき"
        );
        assert_eq!(
            state.ui.in_flight_shortcut,
            Some(pending),
            "別ペインの移動で投入元ペインの解決待ちを捨ててはいけない"
        );

        // 投入元ペインが動いたときは捨てる。
        NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            0,
            VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );
        assert!(
            state.ui.in_flight_shortcut.is_none(),
            "投入元ペインが移動したら解決待ちは捨てるべき"
        );
    }

    /// 解決の完了前に同じペインの別タブへ切り替えたら、結果を適用しない（#1054）。
    ///
    /// タブ切替は `active_tab_index` を変えて `refresh_pane()` するだけで、その要求は
    /// `NavKind::Replace` なのでナビゲーション側のキャンセル対象外。`JobId` だけで照合すると
    /// タブ A で開いた `.lnk` の参照先へタブ B が飛ばされる。
    #[test]
    fn shortcut_resolved_discards_result_after_tab_switch() {
        let pane_fs =
            Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\link_target"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\slow.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "slow.lnk", w)
        });
        let payload = resolved_payload(
            &state,
            &lnk,
            ShortcutTarget::Directory(PathBuf::from("C:\\link_target")),
        );

        // 別タブへ切り替える（`view_id` が変わる。`JobId` は変わらない）。
        let switched = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\")));
        state.ui.pane_manager.panes[0].set_active_tab_index(switched);
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab().view_id,
            payload.view_id,
            "切替後は別タブを指しているべき"
        );

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            requested_paths
                .recv_timeout(Duration::from_millis(300))
                .is_err(),
            "投入元でないタブを参照先へ飛ばしてはいけない"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "切替後のタブの FS で実行してもいけない: {:?}",
            pane_fs.get_calls()
        );
    }

    // ===== 登録ビューアーで開く（#855、`V`）=====

    /// 固定の `AppConfig` を返す `ConfigStore`。ビューアーの登録有無だけを切り替えるために使う。
    struct FixedConfigStore(crate::domain::config::AppConfig);

    impl crate::domain::config::ConfigStore for FixedConfigStore {
        fn load(&self) -> crate::domain::config::AppConfig {
            self.0.clone()
        }
        fn save(
            &self,
            _config: &crate::domain::config::AppConfig,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// `state` のビューアー登録を差し替える。`None` は「セクションごと無い」旧 config 相当。
    fn set_viewer_command(state: &mut WindowState, command: Option<&str>) {
        set_viewer_config(state, command, &[]);
    }

    /// `state` のビューアー登録を、フォールバックと振り分け（#1384）ごと差し替える。
    ///
    /// `command` が `None` かつ `rules` が空なら「`[viewer]` セクションごと無い」旧 config。
    fn set_viewer_config(state: &mut WindowState, command: Option<&str>, rules: &[(&str, &str)]) {
        use crate::domain::config::{LaunchRuleConfig, ViewerConfig};

        let viewer = (command.is_some() || !rules.is_empty()).then(|| ViewerConfig {
            command: command.map(str::to_string),
            rules: (!rules.is_empty()).then(|| {
                rules
                    .iter()
                    .map(|(patterns, command)| LaunchRuleConfig {
                        patterns: Some((*patterns).to_string()),
                        command: Some((*command).to_string()),
                        commands: None,
                    })
                    .collect()
            }),
        });
        let config = crate::domain::config::AppConfig {
            viewer,
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
    }

    /// アクティブタブへ `MockListView` を差し込み、`item` にフォーカスを当てる。
    fn focus_item(state: &mut WindowState, item: crate::domain::FileItem) {
        let mock = crate::tests::mocks::MockListView::new();
        mock.model_items.lock().unwrap().push(item);
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    }

    fn local_state() -> WindowState {
        // ローカル判定（`local_physical_dest_ok` / `local_physical_source_ok`）はどちらも
        // 「ペインの FS がアプリのローカル FS と同一」まで見るので、同じ Arc を両方へ据える
        // （`create_test_state_with_fs` がそうしている）。
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        create_test_state_with_fs(fs)
    }

    fn file_item(name: &str) -> crate::domain::FileItem {
        crate::presentation::windows::window_state::pane_test_support::mk_item(name)
    }

    fn dir_item(name: &str) -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            crate::domain::FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// 登録済みのビューアーと、フォーカス中のローカルファイルが揃えば起動する（#855）。
    ///
    /// 前置きは加工せずそのまま渡す（引数付きの登録を通すため）。対象は**フォーカス行**で、
    /// コマンドラインの組み立ては `external_app_launch` 側の責務なのでここでは触らない。
    #[test]
    fn viewer_action_launches_for_a_focused_local_file() {
        let mut state = local_state();
        set_viewer_command(&mut state, Some(r#""C:\app\v.exe" -readonly"#));
        focus_item(&mut state, file_item("a.txt"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Launch {
                command: r#""C:\app\v.exe" -readonly"#.to_string(),
                path: PathBuf::from(r"C:\a.txt"),
            }
        );
    }

    /// 起動しない 3 条件は、どれも**理由の違うトースト**になる（#855 の受け入れ条件）。
    ///
    /// 無反応にすると「キーが効いていない」のか「そういう仕様」なのか区別が付かない。特に
    /// 未登録は設定を開かせないと解決しないので、他の理由に埋もれさせない。
    #[test]
    fn viewer_action_warns_with_a_distinct_reason_for_each_refusal() {
        // 未登録（セクションごと無い旧 config）。
        let mut state = local_state();
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotConfigured),
            "config に viewer セクションが無ければ未登録"
        );

        // 空文字列の登録も未登録（設定ダイアログで消した状態は `Some("")` で保存される）。
        let mut state = local_state();
        set_viewer_command(&mut state, Some("   "));
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotConfigured),
            "空白のみの登録は未登録として扱うべき"
        );

        // フォルダー。
        let mut state = local_state();
        set_viewer_command(&mut state, Some("notepad.exe"));
        focus_item(&mut state, dir_item("sub"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::IsDirectory)
        );

        // 非ローカル（クラウド／アーカイブ／疑似 FS）。外部プロセスへ渡せる実体が無い。
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_viewer_command(&mut state, Some("notepad.exe"));
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotLocal)
        );
    }

    // ===== 拡張子別の振り分け（#1384）=====

    /// カーソル行の**名前**で行が決まり、先頭から最初に一致した行が勝つ（#1384）。
    ///
    /// 並びが評価順であること自体が設定 UI の「上へ／下へ」の意味なので、後ろの行が
    /// 勝つようになったらここで落ちる。
    #[test]
    fn viewer_action_launches_the_first_rule_that_matches_the_focused_name() {
        let rules = [("*.log", "tail.exe"), ("*.log;*.txt", "editor.exe")];

        for (name, expected) in [("app.log", "tail.exe"), ("readme.txt", "editor.exe")] {
            let mut state = local_state();
            set_viewer_config(&mut state, Some("fallback.exe"), &rules);
            focus_item(&mut state, file_item(name));

            assert_eq!(
                FileExecuteController::viewer_action(&state, 0),
                ViewerAction::Launch {
                    command: expected.to_string(),
                    path: PathBuf::from(format!(r"C:\{name}")),
                },
                "{name} は {expected} で開くべき"
            );
        }
    }

    /// `[[viewer.rules]]` の行が 2 つ以上の前置きを持つなら、`V` も**選ばせる**（#1919）。
    ///
    /// `X` / Enter 側（`OpenRuleAction::Choose`）と同じ意味であることをここで押さえる。器が
    /// 違っても行の読み方は 1 つ、という共有型の前提が崩れると、同じ編集ダイアログで足した
    /// 2 件目が `V` でだけ黙って無視される。
    #[test]
    fn viewer_action_asks_which_one_to_use_when_the_rule_carries_several_commands() {
        use crate::domain::config::{LaunchRuleConfig, ViewerConfig};

        let mut state = local_state();
        let config = crate::domain::config::AppConfig {
            viewer: Some(ViewerConfig {
                command: Some("fallback.exe".to_string()),
                rules: Some(vec![LaunchRuleConfig {
                    patterns: Some("*.log".to_string()),
                    command: Some("tail.exe".to_string()),
                    commands: Some(vec!["hex.exe".to_string()]),
                }]),
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        focus_item(&mut state, file_item("app.log"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Choose {
                candidates: vec!["tail.exe".to_string(), "hex.exe".to_string()],
                path: PathBuf::from(r"C:\app.log"),
            }
        );
    }

    /// どの行にも一致しなければ `[viewer] command` へ落ちる（#855 の登録がそのまま生きる）。
    #[test]
    fn viewer_action_falls_back_to_the_single_command_when_no_rule_matches() {
        let mut state = local_state();
        set_viewer_config(&mut state, Some("fallback.exe"), &[("*.log", "tail.exe")]);
        focus_item(&mut state, file_item("photo.png"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Launch {
                command: "fallback.exe".to_string(),
                path: PathBuf::from(r"C:\photo.png"),
            }
        );
    }

    /// 振り分けはあるが一致せず、フォールバックも無い場合は**未登録とは別の理由**で断る。
    ///
    /// `NotConfigured` へ畳むと、振り分けを登録している利用者に「ビューアーが登録されて
    /// いません」という事実と違う案内が出る（直しに行く先も変わる）。
    #[test]
    fn viewer_action_distinguishes_no_matching_rule_from_no_registration_at_all() {
        let mut state = local_state();
        set_viewer_config(&mut state, None, &[("*.log", "tail.exe")]);
        focus_item(&mut state, file_item("photo.png"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NoRuleMatched)
        );

        // 振り分けもフォールバックも無ければ、従来どおり「未登録」。
        let mut state = local_state();
        focus_item(&mut state, file_item("photo.png"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotConfigured)
        );
    }

    /// フォルダーと非ローカルは、振り分けを登録していても**それぞれの理由**のまま。
    ///
    /// 解決を拒否条件より先に行うと、一致する行が無いだけで「一致するビューアーがありません」
    /// になり、直す先がパターンだと誤って読める。
    #[test]
    fn viewer_action_reports_the_refusal_reason_before_resolving_a_rule() {
        // フォルダー名はどの行にも一致しない。
        let mut state = local_state();
        set_viewer_config(&mut state, None, &[("*.log", "tail.exe")]);
        focus_item(&mut state, dir_item("sub"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::IsDirectory)
        );

        // 非ローカルの項目は、名前が行に一致していても渡せる実体が無い。
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_viewer_config(&mut state, None, &[("*.log", "tail.exe")]);
        focus_item(&mut state, file_item("app.log"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotLocal)
        );
    }

    /// 組み立てたコマンドラインが上限を超えるなら、**起動を試みずに**専用の理由で断る（#1490）。
    ///
    /// 試みると `CreateProcessW` が失敗し、`ExternalOpenFailed` の「対応するアプリが
    /// インストールされているか確認してください」という**原因の違う案内**が出る。
    #[test]
    fn viewer_action_refuses_a_command_line_that_would_exceed_the_limit() {
        use crate::infrastructure::external_app_launch::MAX_COMMAND_LINE;

        // 前置きだけで上限に届く登録（設定の入力欄は自由記述なので到達しうる）。
        let too_long = "x".repeat(MAX_COMMAND_LINE);
        let mut state = local_state();
        set_viewer_config(&mut state, Some(&too_long), &[]);
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::TooLong)
        );

        // 収まる長さなら起動する（判定が常に真になっていないことの裏取り）。
        // `x`*n + 空白 + `"C:\a.txt"` + 終端 NUL が上限ちょうどになる長さ。
        let quoted_path_len = r#""C:\a.txt""#.len();
        let fits = "x".repeat(MAX_COMMAND_LINE - quoted_path_len - 2);
        let mut state = local_state();
        set_viewer_config(&mut state, Some(&fits), &[]);
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Launch {
                command: fits,
                path: PathBuf::from(r"C:\a.txt"),
            }
        );
    }

    /// 検索結果（`search://`, #482）のペインを模した状態を作る（#1278）。
    ///
    /// ペインの FS は**実物の `SearchFileSystem`** を据える。`as_shell_actionable` の
    /// 基底への委譲こそが「項目は OS のパスを持つ」根拠なので、そこをスタブで模すと
    /// 委譲が壊れても緑のままになる。カレントも本番同様 `VirtualPath::Search` へ進める
    /// （実体を持たないカレントで判定が落ちないことが要件そのもの）。
    fn search_state(base_fs: Arc<MockFileSystem>, app_fs: Arc<MockFileSystem>) -> WindowState {
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::domain::virtual_path::SearchQuery;
        use crate::infrastructure::search_filesystem::SearchFileSystem;

        let mut state = create_test_state_with_fs(app_fs);
        let query = SearchQuery::new("a");
        let search_fs = Arc::new(SearchFileSystem::new(
            base_fs,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            query.clone(),
        ));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::Search {
                    base: Box::new(VirtualPath::from_physical(PathBuf::from("C:\\"))),
                    query: Box::new(query),
                },
                fs: search_fs,
                kind: NavKind::Push,
                target_name: None,
            });
        state
    }

    /// 検索結果のヒット行。base 直下とは限らないので、実体の絶対パスをそのまま持つ。
    fn found_item(path: &str) -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            std::path::Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            PathBuf::from(path),
            crate::domain::FileType::File,
            0,
            None,
            0,
        )
    }

    /// 検索結果（`search://`）のヒット行でもビューアーは起動する（#1278）。
    ///
    /// カレントは実体を持たない検索ロケーションだが、項目は実ローカルファイル。宛先判定
    /// （`local_physical_dest_ok`）を対象に流用していた頃はここで「ローカルのみ」の
    /// トーストになり、兄弟の `E`（編集）とだけ挙動が食い違っていた。
    ///
    /// 渡すパスは**項目が持つ実体の絶対パス**で、base 直下への読み替えはしない。
    #[test]
    fn viewer_action_launches_for_a_search_result_backed_by_the_local_filesystem() {
        let local = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = search_state(local.clone(), local);
        set_viewer_command(&mut state, Some("notepad.exe"));
        focus_item(&mut state, found_item(r"C:\docs\deep\a.txt"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Launch {
                command: "notepad.exe".to_string(),
                path: PathBuf::from(r"C:\docs\deep\a.txt"),
            }
        );
    }

    /// 基底がクラウドの検索（#652 想定）は従来どおり弾く（#1278）。
    ///
    /// 「カレントが `search://` なら通す」という直しでは基底を見ないので、クラウドを
    /// 基底にした検索まで通ってしまう。ここを落とせることが、**基底が何か**まで見て
    /// いることの対照になる（`search://` という見た目で通しているのではない）。
    #[test]
    fn viewer_action_still_refuses_a_search_over_a_non_local_filesystem() {
        let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let app_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = search_state(cloud, app_fs);
        set_viewer_command(&mut state, Some("notepad.exe"));
        focus_item(&mut state, found_item(r"C:\docs\a.txt"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotLocal)
        );
    }

    /// ごみ箱のようにシェル能力を持つ**別の** FS は弾いたまま（#1278）。
    ///
    /// `ShellFileSystem` も `as_shell_actionable` を返すが、項目のパスはシェルの解析名で
    /// 外部プロセスへ渡せない。能力の有無だけで判定すると、ここが素通りする。
    #[test]
    fn viewer_action_refuses_another_shell_backend_such_as_the_recycle_bin() {
        let shell_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(shell_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_viewer_command(&mut state, Some("notepad.exe"));
        focus_item(&mut state, file_item("a.txt"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotLocal)
        );
    }

    /// 未登録の判定はフォルダー判定より**先**（#855）。
    ///
    /// 逆順だと、フォルダーにカーソルがある状態で押した利用者は「フォルダーは開けません」→
    /// ファイルへ移動 → 「ビューアーが未登録です」と 2 段でしか設定へ辿り着けない。
    #[test]
    fn viewer_action_reports_missing_registration_before_the_directory_check() {
        let mut state = local_state();
        focus_item(&mut state, dir_item("sub"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotConfigured)
        );
    }

    /// フォーカス行が無ければ何もしない（トーストも出さない）。
    ///
    /// コマンドは `needs_target` で無効化済みなので、ここへ来るのは一覧が空のときだけ。
    /// 空の一覧で `V` を押すたびに警告が出るのはノイズにしかならない。
    #[test]
    fn viewer_action_is_silent_without_a_focused_item() {
        let mut state = local_state();
        set_viewer_command(&mut state, Some("notepad.exe"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Nothing
        );
    }

    // ===== `E`（edit 動詞）— #1886 =====

    /// 判定を**拒否の理由だけ**へ畳む。[`EditAction::Launch`] は FS を運ぶので
    /// `PartialEq` / `Debug` を持てず、enum 全体を `assert_eq!` に載せられない。
    /// 起動する側は「どの FS へ届いたか」を `CallLog` で見るほうが強い主張になる。
    fn refusal(state: &mut WindowState) -> Option<EditBlocked> {
        match FileExecuteController::edit_action(state, 0) {
            EditAction::Warn(reason) => Some(reason),
            _ => None,
        }
    }

    /// `edit_action` が組んだ計画から「起動 1 回ぶんのパス群」の並びを取り出す。
    ///
    /// `edit` 動詞・明示指定のどちらの経路でも同じ形に落とすので、**開き方が切り替わったか**
    /// （1 回に何件渡すか）と**どのパスを開くか**を 1 つの assert で見られる。
    fn launches(state: &mut WindowState) -> Vec<Vec<PathBuf>> {
        match FileExecuteController::edit_action(state, 0) {
            EditAction::Launch(plan) => match plan.method {
                EditLaunch::Editor { launches, .. } => launches,
                EditLaunch::Verb { targets } => {
                    targets.into_iter().map(|(_, path)| vec![path]).collect()
                }
            },
            EditAction::Warn(reason) => panic!("起動すべき: {reason:?}"),
            EditAction::Remote(request) => {
                panic!("起動すべき: リモート編集と判定された（{:?}）", request.path)
            }
            EditAction::Nothing => panic!("起動すべき: 対象なしと判定された"),
        }
    }

    /// `..` の行。`is_dir()` は `Directory | ParentDir` の両方を含む。
    fn parent_dir_item() -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\"),
            crate::domain::FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// ごみ箱の一覧が持つ行（内部表現、#1672）。実体は残っているので**ローカルパスとしては
    /// 実在する**——だからこそ素通しすると `edit` 動詞が成功してしまう。
    fn recycle_bin_item() -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            "report.txt".to_string(),
            PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA.txt"),
            crate::domain::FileType::File,
            0,
            None,
            0,
        )
    }

    /// カレントを横断集約一覧（`pinned://`）にしたペインを作る（#1318 / #1644）。
    ///
    /// ペインの現在 FS には**シェル能力を持たない**モックを据える。行の FS を項目ごとに
    /// 解決しているかどうかは、ここが分かれていないと区別できない——ペインの FS をそのまま
    /// 使う実装なら「シェルへ渡せない」で止まり、`open_target` を通る実装だけが
    /// ローカルの実体へ届く。
    fn pinned_state(local: Arc<MockFileSystem>) -> WindowState {
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;

        let mut state = create_test_state_with_fs(local);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
                fs: Arc::new(MockFileSystem::new(vec![])),
                kind: NavKind::Push,
                target_name: None,
            });
        state
    }

    /// フォーカス中のローカルファイルなら、ペインの FS へ edit 動詞を投げる（#1886）。
    #[test]
    fn edit_action_launches_for_a_focused_local_file() {
        let mut state = local_state();
        focus_item(&mut state, file_item("a.txt"));

        assert_eq!(launches(&mut state), vec![vec![PathBuf::from(r"C:\a.txt")]]);
    }

    /// 開けない 3 条件は、どれも**理由の違う通知**になる（#1886 の受け入れ条件）。
    ///
    /// 無反応にすると「キーが効いていない」のか「そういう仕様」なのか区別が付かない。
    /// 兄弟の `V` が同じ条件をトーストで返しているのに、`E` だけが黙って戻っていた。
    #[test]
    fn edit_action_warns_with_a_distinct_reason_for_each_refusal() {
        // フォルダー。
        let mut state = local_state();
        focus_item(&mut state, dir_item("sub"));
        assert_eq!(refusal(&mut state), Some(EditBlocked::IsDirectory));

        // `..`（`is_dir()` に含まれる。フォルダーと同じ扱いにする）。
        let mut state = local_state();
        focus_item(&mut state, parent_dir_item());
        assert_eq!(
            refusal(&mut state),
            Some(EditBlocked::IsDirectory),
            "`..` もフォルダーとして扱うべき"
        );

        // ごみ箱の項目（#1672）。ペインの FS は**シェル能力あり**にしてある——能力が無いから
        // 開かないのではなく、開ける FS でも開かないことがここの主張。
        let mut state = local_state();
        focus_item(&mut state, recycle_bin_item());
        assert_eq!(refusal(&mut state), Some(EditBlocked::InRecycleBin));

        // ローカル実体でない OS シェルの名前空間を、明示指定のエディターへ渡そうとした。
        // クラウド／接続型／書庫は #1458 で取得して編集する側へ回るので、この理由に残るのは
        // シェル能力を持つ別の FS（`shell:` の名前空間など）だけ。
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_editor(&mut state, Some("code.exe"), None, None);
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            refusal(&mut state),
            Some(EditBlocked::NotShellActionable),
            "アプリのローカル FS がシェル能力を持っていても、ペインの FS で決めるべき"
        );
    }

    /// ペインを `fs` の置かれた非ローカルのフォルダー（`sftp://host/dir`）へ移す（#1458）。
    fn remote_state(fs: Arc<dyn crate::domain::FileSystem>) -> WindowState {
        remote_state_at(fs, VirtualPath::from_string("sftp://host/dir"))
    }

    /// ペインを `fs` の置かれた非ローカルのフォルダー `path` へ移す（#1458）。
    fn remote_state_at(fs: Arc<dyn crate::domain::FileSystem>, path: VirtualPath) -> WindowState {
        use crate::application::navigator::{NavCommit, NavKind};

        let mut state = local_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path,
                fs,
                kind: NavKind::Push,
                target_name: None,
            });
        state
    }

    /// ID で項目を指す FS（Google Drive）の項目は、パスに親を含まない（`gdrive://{fileId}`）。
    /// 書き戻し先は**その ID そのもの**（名前で引き直すと同名の別ファイルへ書く）で、確認に
    /// 出す場所は表示中のフォルダー——項目のパスから逆算すると「クラウドドライブ」
    /// セクション（`cloud://`）になる。
    #[test]
    fn remote_edit_writes_to_the_item_itself_for_an_id_based_fs() {
        use crate::presentation::windows::window_state::pane_test_support::gd_path;

        let folder = gd_path(&[("root", "My Drive"), ("FOLDER", "Work")]);
        let mut state = remote_state_at(Arc::new(MockFileSystem::new(vec![])), folder.clone());
        focus_item(
            &mut state,
            crate::domain::FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("gdrive://FILEID"),
                crate::domain::FileType::File,
                1,
                None,
                0,
            ),
        );

        match FileExecuteController::edit_action(&mut state, 0) {
            EditAction::Remote(request) => {
                assert_eq!(request.path, PathBuf::from("gdrive://FILEID"));
                assert_eq!(request.location, Some(folder));
            }
            EditAction::Warn(reason) => panic!("リモート編集にすべき: {reason:?}"),
            _ => panic!("リモート編集にすべき"),
        }
    }

    /// クラウド（Google Drive）の検索結果の行は単一区間のパス（`gdrive://{id}`）で、項目の
    /// パスからは親が出ない。断ったら落ちる（書き戻し先は項目そのもので、場所は表示にしか
    /// 使わない）。場所は行が運ぶ所在から引く——基点直下なら検索の基点（PR#2568 レビュー P2）。
    #[test]
    fn remote_edit_accepts_a_cloud_search_hit_and_shows_its_parent() {
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::domain::virtual_path::SearchQuery;
        use crate::presentation::windows::window_state::pane_test_support::gd_path;

        let base = gd_path(&[("root", "My Drive"), ("FOLDER", "Work")]);
        let mut state = local_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::Search {
                    base: Box::new(base.clone()),
                    query: Box::new(SearchQuery::new("a")),
                },
                fs: Arc::new(MockFileSystem::new(vec![])),
                kind: NavKind::Push,
                target_name: None,
            });
        focus_item(
            &mut state,
            crate::domain::FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("gdrive://FILEID"),
                crate::domain::FileType::File,
                1,
                None,
                0,
            ),
        );

        match FileExecuteController::edit_action(&mut state, 0) {
            EditAction::Remote(request) => {
                assert_eq!(request.path, PathBuf::from("gdrive://FILEID"));
                assert_eq!(request.location, Some(base));
            }
            EditAction::Warn(reason) => panic!("リモート編集にすべき: {reason:?}"),
            _ => panic!("リモート編集にすべき"),
        }
    }

    /// バイト列の実体を持たない項目（Google ネイティブ形式）は取得を始めずに断る。始めると、
    /// 書き出した docx を元の文書の位置へ上書きで書き戻すことになる。
    #[test]
    fn edit_action_refuses_a_google_native_document() {
        let mut state = remote_state(Arc::new(MockFileSystem::new(vec![])));
        let mut item = remote_item("memo");
        item.subkind = Some(crate::domain::file_system::ItemSubkind::GoogleNative(
            crate::domain::google_export::GoogleNativeKind::Document,
        ));
        focus_item(&mut state, item);
        assert_eq!(refusal(&mut state), Some(EditBlocked::NotWritable));
    }

    fn remote_item(name: &str) -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            name.to_string(),
            PathBuf::from(format!("sftp://host/dir/{name}")),
            crate::domain::FileType::File,
            42,
            None,
            0,
        )
    }

    /// 書き込める非ローカルの 1 件は、取得して編集する計画になる（#1458）。書き戻し先は
    /// 項目の親で、明示指定のエディターも運ぶ。従来どおり「ローカルファイルだけです」で
    /// 断ったら、リモート編集の入口が塞がっている。
    #[test]
    fn edit_action_plans_remote_for_writable_connection_fs() {
        let mut state = remote_state(Arc::new(MockFileSystem::new(vec![])));
        set_editor(&mut state, Some("code.exe"), None, None);
        focus_item(&mut state, remote_item("a.txt"));

        match FileExecuteController::edit_action(&mut state, 0) {
            EditAction::Remote(request) => {
                assert_eq!(request.path, PathBuf::from("sftp://host/dir/a.txt"));
                assert_eq!(request.name, "a.txt");
                assert_eq!(request.size, 42);
                assert_eq!(
                    request.location,
                    Some(VirtualPath::from_string("sftp://host/dir"))
                );
                assert_eq!(request.command.as_deref(), Some("code.exe"));
            }
            EditAction::Warn(reason) => panic!("リモート編集にすべき: {reason:?}"),
            _ => panic!("リモート編集にすべき"),
        }
    }

    /// 書き戻せない置き場所（書庫など）は取得を始めずに断る（#1458）。始めると、編集した
    /// 内容の行き先が無いまま利用者に保存させることになる。
    #[test]
    fn edit_action_refuses_archive_as_not_writable() {
        let mut state = remote_state(Arc::new(
            crate::tests::mocks::file_system_mock::MockReadOnlyFs(MockFileSystem::new(vec![])),
        ));
        focus_item(&mut state, remote_item("a.txt"));
        assert_eq!(refusal(&mut state), Some(EditBlocked::NotWritable));
    }

    /// リモートを含む複数選択は 1 件も始めない（#1458）。セッションごとに確認が出るので、
    /// まとめて始めるとどの確認がどのファイルのものか取り違えさせる。
    #[test]
    fn edit_action_refuses_multi_with_remote() {
        let mut state = remote_state(Arc::new(MockFileSystem::new(vec![])));
        set_editor(&mut state, None, Some("together"), None);
        check_items(&mut state, vec![remote_item("a.txt"), remote_item("b.txt")]);
        assert_eq!(refusal(&mut state), Some(EditBlocked::RemoteMultiple));
    }

    /// フォーカス行が無ければ何もしない（トーストも出さない）。
    ///
    /// コマンドは `needs_target` で無効化済みなので、ここへ来るのは一覧が空のときだけ。
    #[test]
    fn edit_action_is_silent_without_a_focused_item() {
        let mut state = local_state();

        assert!(matches!(
            FileExecuteController::edit_action(&mut state, 0),
            EditAction::Nothing
        ));
    }

    /// **`E` の分岐もアクティブペインの FS で決まる**（#1886）。
    ///
    /// `X` は #857 でここを直したが、`E` は `services.file_system`（＝アプリ全体で 1 つの
    /// `LocalFileSystem`）へ投げたまま取り残されていた。`open_file_item` 側の対になるテスト
    /// （`open_file_item_dispatches_to_active_pane_fs`）と同じ形にしてある。
    #[test]
    fn handle_edit_file_dispatches_to_active_pane_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let global_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = global_fs.clone();
        focus_item(&mut state, file_item("a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Edit(PathBuf::from(r"C:\a.txt"))),
            "ペインの FS で編集されるべき: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            !global_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Edit(_))),
            "グローバル FS は使われないべき: {:?}",
            global_fs.get_calls()
        );
    }

    /// 横断集約一覧（`pinned://` / `tag://{id}`）では**行ごとに** FS を解決する（#1318）。
    ///
    /// ペインの現在 FS は読み取り専用の疑似 FS で、そこにはシェル能力が無い。ペインの FS を
    /// そのまま見る実装だと「シェルへ渡せない」で止まり、ローカルのピンが編集できなくなる。
    #[test]
    fn edit_action_resolves_the_item_fs_in_a_cross_fs_listing() {
        let local = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = pinned_state(local.clone());

        // 前提: ペインの現在 FS にはシェル能力が無い（あると食い違いが生じない）。
        assert!(
            state.ui.pane_manager.panes[0]
                .get_current_fs()
                .as_shell_actionable()
                .is_none(),
            "前提: pinned:// のペイン FS はシェルへ渡せない"
        );

        focus_item(&mut state, file_item("a.txt"));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            local
                .get_calls()
                .contains(&CallLog::Edit(PathBuf::from(r"C:\a.txt"))),
            "行の出所 FS（ローカル）で編集されるべき: {:?}",
            local.get_calls()
        );
    }

    /// 出所を解決できない行は、**「ローカルファイルだけです」とは別の理由**で返す（#1886）。
    ///
    /// サインアウトしたクラウドや未対応スキームのピンがこれにあたる。同じ warn へ畳むと、
    /// 解決できなかっただけの行に対して原因の違う案内をすることになる。
    #[test]
    fn edit_action_separates_an_unresolvable_row_from_a_non_shell_filesystem() {
        let local = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = pinned_state(local);
        // FS を解決できないピン（`operations.rs` の `UNRESOLVABLE_PIN` と同じ形）。
        focus_item(
            &mut state,
            crate::domain::FileItem::new(
                "docs".to_string(),
                PathBuf::from("gdrive://abc123:docs"),
                crate::domain::FileType::File,
                0,
                None,
                0,
            ),
        );

        assert_eq!(refusal(&mut state), Some(EditBlocked::Unresolvable));
    }

    /// 検索結果（`search://`）のヒット行でも編集は起動する（#1278）。
    ///
    /// カレントは実体を持たない検索ロケーションだが、`SearchFileSystem` はシェル能力を
    /// 基底へ委譲するので、基底がローカルなら渡せる。
    #[test]
    fn edit_action_launches_for_a_search_result_backed_by_the_local_filesystem() {
        let local = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = search_state(local.clone(), local);
        focus_item(&mut state, found_item(r"C:\docs\deep\a.txt"));

        assert_eq!(
            launches(&mut state),
            vec![vec![PathBuf::from(r"C:\docs\deep\a.txt")]],
            "検索結果でも起動すべき"
        );
    }

    /// 基底がクラウドの検索は、ローカルとしては開かず取得して編集する（#1458）。
    ///
    /// `SearchFileSystem` は読み出し・書き込み・シェル能力をすべて基底へ委譲するので、基底が
    /// 非ローカルなら検索結果も「リモート」で、書き戻しも基底へ届く。#1278 の観点（基底で
    /// 決める）はそのままで、行き先がローカル起動からリモート編集へ変わった。
    #[test]
    fn edit_action_plans_remote_for_a_search_over_a_non_local_filesystem() {
        let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let app = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = search_state(cloud, app);
        focus_item(&mut state, found_item(r"C:\docs\a.txt"));

        assert!(
            matches!(
                FileExecuteController::edit_action(&mut state, 0),
                EditAction::Remote(_)
            ),
            "基底が非ローカルの検索結果はリモート編集にすべき"
        );
    }

    /// ごみ箱の項目は編集しない（#1672 / #1886）。
    ///
    /// 行のパス `C:\$Recycle.Bin\{SID}\$R….txt` は**実在するローカルパス**なので、
    /// ガードが無いと `edit` 動詞は素直に成功し、削除済みファイルがエディターで開く。
    /// `X` では止まるのに `E` では開ける、という食い違いを作らない。
    #[test]
    fn handle_edit_file_refuses_items_in_the_recycle_bin() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        focus_item(&mut state, recycle_bin_item());

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Edit(_))),
            "削除済みファイルを編集で開いてはいけない: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "無反応にせず理由を知らせるべき"
        );
    }

    /// 起動の失敗も利用者へ返す（#1886）。
    ///
    /// 従来は `let _ =` で戻り値を捨てていたので、`edit` 動詞に応えるアプリが無い拡張子
    /// （本番では `SE_ERR_NOASSOC`）でも無反応だった。
    #[test]
    fn handle_edit_file_reports_a_failed_launch() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        pane_fs.set_error(PathBuf::from(r"C:\a.txt"), "no association".to_string());
        focus_item(&mut state, file_item("a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Edit(PathBuf::from(r"C:\a.txt"))),
            "起動は試みるべき: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "失敗を握り潰してはいけない"
        );
    }

    // ===== エディターの明示指定と複数選択（#1490）=====

    /// `state` の `[editor]` を差し替える。`None` は「セクションごと無い」旧 config 相当。
    fn set_editor(
        state: &mut WindowState,
        command: Option<&str>,
        multiple: Option<&str>,
        confirm_threshold: Option<i64>,
    ) {
        let config = crate::domain::config::AppConfig {
            editor: Some(crate::domain::config::EditorConfig {
                command: command.map(str::to_string),
                multiple: multiple.map(str::to_string),
                confirm_threshold,
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
    }

    /// アクティブタブへ `MockListView` を差し込み、全件にチェックを付けたうえで
    /// カーソルを先頭へ置く。
    ///
    /// カーソルも一緒に置くのは、**チェックを見ているのかカーソルを見ているのか**を
    /// 区別できるようにするため。チェックが 2 件以上あるのにカーソル行 1 件しか出て
    /// こなければ、それは `Focused` の経路である。
    fn check_items(state: &mut WindowState, items: Vec<crate::domain::FileItem>) {
        let mock = crate::tests::mocks::MockListView::new();
        // `get_selected_file_items` はチェックを **`get_item_count()` の範囲で**走査する。
        // 件数を入れ忘れると走査が 0 回で回り、チェックがあってもフォーカス行 1 件へ
        // フォールバックする——複数選択のテストが全部「1 件」で緑になる形なので、
        // モデルと件数は必ず一緒に入れる。
        *mock.item_count.lock().unwrap() = items.len() as i32;
        *mock.checked_indices.lock().unwrap() = (0..items.len() as i32).collect();
        *mock.model_items.lock().unwrap() = items;
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    }

    /// `[editor]` を触っていない環境では、チェックが何件あってもカーソル行 1 件のまま。
    ///
    /// これが本 Issue の**既定の受け入れ条件**。`E` は #1886 まで一貫して 1 件だったので、
    /// 既定を変えると設定を触っていない利用者の手元で挙動が黙って変わる。
    #[test]
    fn edit_action_still_opens_only_the_cursor_row_by_default() {
        let mut state = local_state();
        check_items(
            &mut state,
            vec![file_item("a.txt"), file_item("b.txt"), file_item("c.txt")],
        );

        assert_eq!(launches(&mut state), vec![vec![PathBuf::from(r"C:\a.txt")]]);
    }

    /// `multiple = "together"` ＋ 明示指定のエディターなら、**1 回の起動**へ全件を渡す。
    #[test]
    fn edit_action_passes_every_checked_file_in_one_launch_when_together() {
        let mut state = local_state();
        set_editor(&mut state, Some("code.exe -n"), Some("together"), None);
        check_items(&mut state, vec![file_item("a.txt"), file_item("b.txt")]);

        assert_eq!(
            launches(&mut state),
            vec![vec![PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\b.txt")]]
        );
    }

    /// `multiple = "separate"` は 1 件につき 1 回起動する。
    #[test]
    fn edit_action_launches_once_per_file_when_separate() {
        let mut state = local_state();
        set_editor(&mut state, Some("code.exe"), Some("separate"), None);
        check_items(&mut state, vec![file_item("a.txt"), file_item("b.txt")]);

        assert_eq!(
            launches(&mut state),
            vec![
                vec![PathBuf::from(r"C:\a.txt")],
                vec![PathBuf::from(r"C:\b.txt")]
            ]
        );
    }

    /// 明示指定が無ければ `"together"` は `"separate"` と同じ動作になる。
    ///
    /// `edit` 動詞（`ShellExecuteW`）は 1 回に 1 ファイルしか受け取らないので、まとめて渡す
    /// 相手が居ない。**設定はそのまま保つ**（畳むのは起動の判定だけ）ので、エディターを
    /// 指定し直せば `"together"` がそのまま効く。
    #[test]
    fn together_falls_back_to_one_launch_per_file_without_an_explicit_editor() {
        let mut state = local_state();
        set_editor(&mut state, None, Some("together"), None);
        check_items(&mut state, vec![file_item("a.txt"), file_item("b.txt")]);

        assert_eq!(
            launches(&mut state),
            vec![
                vec![PathBuf::from(r"C:\a.txt")],
                vec![PathBuf::from(r"C:\b.txt")]
            ]
        );
    }

    /// 明示指定があるときは `edit` 動詞へ回さない（＝FS の `edit` を呼ばない）。
    ///
    /// `launches` は両経路を同じ形へ畳んでしまうので、**どちらを通ったか**はここで別に見る。
    /// 畳んだ形だけを見ていると、明示指定を無視して従来どおり関連付けで開く実装でも緑になる。
    #[test]
    fn an_explicit_editor_bypasses_the_edit_verb() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        set_editor(&mut state, Some("code.exe"), None, None);
        focus_item(&mut state, file_item("a.txt"));

        match FileExecuteController::edit_action(&mut state, 0) {
            EditAction::Launch(plan) => assert!(
                matches!(plan.method, EditLaunch::Editor { .. }),
                "明示指定があるなら edit 動詞ではなくエディターを起動すべき"
            ),
            other => panic!("起動すべき: {:?}", refusal_of(other)),
        }
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Edit(_))),
            "判定の段階では FS を呼ばない: {:?}",
            pane_fs.get_calls()
        );
    }

    /// `EditAction` を（テストの `panic!` 文言のために）拒否理由へ落とす。
    fn refusal_of(action: EditAction) -> Option<EditBlocked> {
        match action {
            EditAction::Warn(reason) => Some(reason),
            _ => None,
        }
    }

    /// 複数選択にフォルダーが混ざっていたら、フォルダーだけ落として残りを開く。
    ///
    /// ビュー全体を選んでから `E` を押す使い方は普通にあり、そこで 1 件も開かないのは
    /// 意図から遠い。ごみ箱や非ローカルと違って、フォルダーが混ざっていること自体は
    /// **利用者の誤りではない**。
    #[test]
    fn folders_are_dropped_from_a_multi_selection_instead_of_blocking_it() {
        let mut state = local_state();
        set_editor(&mut state, Some("code.exe"), Some("together"), None);
        check_items(
            &mut state,
            vec![file_item("a.txt"), dir_item("sub"), file_item("b.txt")],
        );

        assert_eq!(
            launches(&mut state),
            vec![vec![PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\b.txt")]]
        );
    }

    /// フォルダーしか選ばれていなければ、1 件のときと同じ「ファイルだけ」を返す。
    #[test]
    fn a_selection_of_only_folders_warns_that_edit_takes_files() {
        let mut state = local_state();
        set_editor(&mut state, Some("code.exe"), Some("together"), None);
        check_items(&mut state, vec![dir_item("sub"), dir_item("other")]);

        assert_eq!(refusal(&mut state), Some(EditBlocked::IsDirectory));
    }

    /// 開けない行が 1 件でも混ざっていたら、**1 件も起動しない**。
    ///
    /// 部分的に開くと「押したのに一部だけ開いた」になり、どれが開かなかったかを返す手段が
    /// 無い（トーストは 1 本で、N 件の理由を運べない）。全部止めれば理由は 1 つに定まる。
    /// ここでごみ箱の行を混ぜるのは、**素通しすると削除済みファイルが実際に開く**からで、
    /// 取りこぼしがそのまま実害になる唯一の条件だから（#1672）。
    #[test]
    fn one_blocked_row_stops_the_whole_multi_selection() {
        let mut state = local_state();
        set_editor(&mut state, Some("code.exe"), Some("together"), None);
        check_items(
            &mut state,
            vec![file_item("a.txt"), recycle_bin_item(), file_item("b.txt")],
        );

        assert_eq!(refusal(&mut state), Some(EditBlocked::InRecycleBin));
    }

    /// 明示指定のエディターは「ローカル実体 FS か」まで見る（#1490）。
    ///
    /// `edit` 動詞は**FS 自身が実行する**ので `as_shell_actionable()` で足りるが、こちらは
    /// 外部プロセスへ OS のパスを直接渡すので、シェル名前空間の項目のように「シェルへは
    /// 渡せるがファイルシステムパスとは限らない」ものを通してはいけない。
    ///
    /// 述語を `as_shell_actionable().is_none()`（＝`edit` 動詞側の判定）へ**戻す変異で
    /// 実際に落ちる**ことを確認してある——ペインの FS は `shell_actionable` なので、
    /// 弱い述語では通ってしまう。
    #[test]
    fn an_explicit_editor_requires_a_local_physical_filesystem() {
        // ペインはシェル能力を持つが、アプリのローカル FS とは別物（＝シェル名前空間相当）。
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let app_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = app_fs;
        set_editor(&mut state, Some("code.exe"), None, None);
        focus_item(&mut state, file_item("a.txt"));

        assert_eq!(refusal(&mut state), Some(EditBlocked::NotShellActionable));
    }

    /// 件数の関門は「対象がこの件数**以上**」で発火する（#1490 / #1371）。
    ///
    /// 境界の 1 件下では出ないことまで見る。`>=` を `>` に取り違えても、閾値ちょうどでしか
    /// 差が出ない。
    #[test]
    fn the_confirmation_fires_at_the_threshold_not_above_it() {
        // (説明, 閾値, 対象件数, 確認するか)
        let cases: [(&str, Option<i64>, usize, bool); 5] = [
            ("閾値ちょうどで出る", Some(3), 3, true),
            ("閾値を超えても出る", Some(3), 4, true),
            ("閾値の 1 件下では出ない", Some(3), 2, false),
            ("0 は確認しない", Some(0), 50, false),
            ("既定（10 件）に満たなければ出ない", None, 9, false),
        ];

        for (desc, threshold, count, expected) in cases {
            let mut state = local_state();
            set_editor(&mut state, Some("code.exe"), Some("separate"), threshold);
            check_items(
                &mut state,
                (0..count)
                    .map(|i| file_item(&format!("f{i}.txt")))
                    .collect(),
            );

            let needs = match FileExecuteController::edit_action(&mut state, 0) {
                EditAction::Launch(plan) => {
                    assert_eq!(plan.target_count(), count, "{desc}: 対象件数");
                    plan.needs_confirm()
                }
                other => panic!("{desc}: 起動すべき: {:?}", refusal_of(other)),
            };
            assert_eq!(needs, expected, "{desc}");
        }
    }

    /// 確認で「いいえ」を選んだら**1 件も開かない**（#1490 / #1371）。
    ///
    /// 経路は `edit` 動詞側で見る——モックの FS が呼び出しを記録するので、実際にプロセスを
    /// 起こさずに「起動したか」を観測できる。関門を通したあとで別の理由で止まっていないかは、
    /// 「はい」の側の件数で裏を取る。
    #[test]
    fn declining_the_confirmation_launches_nothing() {
        for (answer, expected) in [(false, 0), (true, 3)] {
            let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
            let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
            set_editor(&mut state, None, Some("separate"), Some(3));
            check_items(
                &mut state,
                vec![file_item("a.txt"), file_item("b.txt"), file_item("c.txt")],
            );
            dialog.confirm_results.lock().unwrap().push_back(answer);

            with_modal_pump(&mut state, |s, w| {
                FileExecuteController::handle_edit_file(s, 0, w)
            });

            let edits = pane_fs
                .get_calls()
                .iter()
                .filter(|c| matches!(c, CallLog::Edit(_)))
                .count();
            assert_eq!(edits, expected, "確認の答えが {answer} のときの起動回数");
        }
    }

    /// `CreateProcessW` の長さ制限を超える並びは、**起動を試みずに**専用の理由で断る
    /// （PR #1902 レビュー P2）。
    ///
    /// 実機で確認した壊れ方は「1 件も開かないうえ、トーストが『外部アプリで開けませんでした
    /// （pwsh.exe …』——つまり**登録したエディターが悪い**と読める案内」だった。長さが原因だと
    /// 分かる術が利用者に無い。
    ///
    /// **対照は「同じ件数で短いパス」**にする。件数を減らして通ることを見ても、落ちた原因が
    /// 件数なのか長さなのか区別が付かない——実機でもこの対照で初めて長さだと確定した。
    #[test]
    fn a_command_line_over_the_limit_is_refused_before_launching() {
        use crate::infrastructure::external_app_launch::MAX_COMMAND_LINE;

        let command = "code.exe";
        // 1 本で上限の 1/4 ほどを占める長さにして、4 本で確実に超えるようにする。
        let long = "x".repeat(MAX_COMMAND_LINE / 4);
        let long_items: Vec<_> = (0..4)
            .map(|i| {
                crate::domain::FileItem::new(
                    format!("{i}{long}.txt"),
                    PathBuf::from(format!(r"C:\{i}{long}.txt")),
                    crate::domain::FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();

        let mut state = local_state();
        set_editor(&mut state, Some(command), Some("together"), None);
        check_items(&mut state, long_items.clone());
        assert_eq!(refusal(&mut state), Some(EditBlocked::CommandLineTooLong));

        // 対照: 件数も操作も同じで、パスだけが短ければ通る。
        let mut state = local_state();
        set_editor(&mut state, Some(command), Some("together"), None);
        check_items(
            &mut state,
            vec![
                file_item("a.txt"),
                file_item("b.txt"),
                file_item("c.txt"),
                file_item("d.txt"),
            ],
        );
        assert_eq!(launches(&mut state).len(), 1, "短ければ 1 回で開ける");
    }

    /// 長さの検査は**起動 1 回ぶんごと**に効くので、`"separate"` なら同じ並びでも通る
    /// （PR #1902 レビュー P2）。
    ///
    /// 合計で見る実装だと、1 件ずつ開けば収まる並びまで断ってしまう。利用者への助言
    /// （「選択を減らす」「1 件ずつ開く」）が成立する根拠がこれ。
    #[test]
    fn the_limit_applies_per_launch_not_to_the_whole_selection() {
        use crate::infrastructure::external_app_launch::MAX_COMMAND_LINE;

        let long = "x".repeat(MAX_COMMAND_LINE / 4);
        let items: Vec<_> = (0..4)
            .map(|i| {
                crate::domain::FileItem::new(
                    format!("{i}{long}.txt"),
                    PathBuf::from(format!(r"C:\{i}{long}.txt")),
                    crate::domain::FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();

        let mut state = local_state();
        set_editor(&mut state, Some("code.exe"), Some("separate"), None);
        check_items(&mut state, items);

        assert_eq!(
            launches(&mut state).len(),
            4,
            "1 件ずつなら 1 回ぶんは収まるので開ける"
        );
    }

    /// 1 件が失敗しても残りは開き、通知は 1 本だけ出す（#1490）。
    ///
    /// 諦める判断はこちらのものではない——利用者が求めたのは「この並びを開くこと」である。
    /// 一方でトーストを N 本積むと画面が埋まり、最初の理由が読めなくなる。
    #[test]
    fn a_failure_partway_through_does_not_stop_the_rest() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        pane_fs.set_error(PathBuf::from(r"C:\a.txt"), "no association".to_string());
        set_editor(&mut state, None, Some("separate"), Some(0));
        check_items(
            &mut state,
            vec![file_item("a.txt"), file_item("b.txt"), file_item("c.txt")],
        );

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Edit(PathBuf::from(r"C:\c.txt"))),
            "先頭が失敗しても残りは開くべき: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "通知は 1 本にまとめるべき"
        );
    }

    // ===== `X` / Enter の開くアプリ振り分け（#1358、`[[open_rules]]`）=====

    /// `[[open_rules]]` を差し替えた `AppConfig`。
    fn open_rules_config(rules: &[(&str, &str)]) -> crate::domain::config::AppConfig {
        crate::domain::config::AppConfig {
            open_rules: (!rules.is_empty()).then(|| {
                rules
                    .iter()
                    .map(
                        |(patterns, command)| crate::domain::config::LaunchRuleConfig {
                            patterns: Some((*patterns).to_string()),
                            command: Some((*command).to_string()),
                            commands: None,
                        },
                    )
                    .collect()
            }),
            ..Default::default()
        }
    }

    /// 振り分けが無い設定では何も変わらない（#1358 以前とまったく同じ経路へ落ちる）。
    #[test]
    fn without_open_rules_everything_falls_through() {
        let config = open_rules_config(&[]);

        assert_eq!(
            FileExecuteController::open_rule_action(&config, true, Path::new(r"C:\a.txt"), "a.txt"),
            OpenRuleAction::Fallthrough
        );
    }

    /// 一致した行の前置きで起動する。一致しない名前は関連付けへ落ちる。
    #[test]
    fn a_matching_open_rule_decides_the_command() {
        let config = open_rules_config(&[("*.md", "md.exe"), ("*.log;*.txt", "tail.exe")]);

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\readme.md"),
                "readme.md"
            ),
            OpenRuleAction::Launch("md.exe".to_string())
        );
        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\app.log"),
                "app.log"
            ),
            OpenRuleAction::Launch("tail.exe".to_string())
        );
        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\photo.png"),
                "photo.png"
            ),
            OpenRuleAction::Fallthrough,
            "一致しなければ Windows の関連付けへ落ちる"
        );
    }

    /// 外部プロセスへ渡せない項目（クラウド / 書庫 / 疑似 FS / ごみ箱）は**振り分けを引かない**。
    ///
    /// 引いてしまうと、パターンには当たるのにパスを渡せない、という起動できない組み合わせが
    /// できる。ここで落とすことで、そういう項目は #1358 以前と同じ経路
    /// （Office URI / ブラウザー / 「開く先がありません」）のまま残る。
    #[test]
    fn an_item_that_cannot_be_passed_to_a_process_never_consults_the_open_rules() {
        let config = open_rules_config(&[("*.md", "md.exe")]);

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                false,
                Path::new("gdrive://abc123"),
                "readme.md"
            ),
            OpenRuleAction::Fallthrough
        );
    }

    /// 組み立てたコマンドラインが上限を超えるなら、**関連付けへ落とさず**理由を知らせる。
    ///
    /// 落とすと「振り分けを書いたのに既定のアプリで開いた」になり、設定が効いていないのと
    /// 区別が付かない（#1490 / #1384 と同じ規約）。
    #[test]
    fn an_open_rule_over_the_command_line_limit_warns_instead_of_falling_through() {
        let long = "x".repeat(crate::infrastructure::external_app_launch::MAX_COMMAND_LINE);
        let config = open_rules_config(&[("*.md", &long)]);

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\readme.md"),
                "readme.md"
            ),
            OpenRuleAction::TooLong
        );
    }

    /// 一致したら**シェルの関連付け実行は呼ばれない**。
    ///
    /// 判定だけを表で見ていると、配線を忘れても（あるいは判定を通さない枝が残っても）緑の
    /// ままになる。ここが見ているのは `open_file_item` の経路にその判定が挟まっていること。
    #[test]
    fn a_matching_open_rule_replaces_the_shell_association() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, _dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        // 実在しない実行ファイルを指す（起動は失敗して通知へ落ちるが、**シェルへ渡さない**
        // ことがここの主張なのでそれでよい）。
        state.services.config_repository =
            Some(Arc::new(FixedConfigStore(open_rules_config(&[(
                "*.md",
                "nextfiler-test-no-such-app.exe",
            )]))));

        let path = PathBuf::from(r"C:\readme.md");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "readme.md", w)
        });

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "振り分けが効いたらシェルの関連付けは呼ばない: {:?}",
            pane_fs.get_calls()
        );
    }

    /// 一致しなければ従来どおりシェルの関連付けで開く。
    #[test]
    fn an_unmatched_name_still_goes_to_the_shell() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, _dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        state.services.config_repository =
            Some(Arc::new(FixedConfigStore(open_rules_config(&[(
                "*.md", "md.exe",
            )]))));

        let path = PathBuf::from(r"C:\photo.png");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "photo.png", w)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(path)),
            "一致しない名前は関連付けへ落ちるべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// 1 行に 2 つ以上書いた行に当たったら、起動せず**選ばせる**（#1919）。
    ///
    /// 並びは登録順そのまま（`command` が先頭、`commands` がその後ろ）で、これがメニューの
    /// 並びになる。ここが入れ替わると、利用者が「1 つ目」と思って書いたものが 2 番目に出る。
    #[test]
    fn an_open_rule_with_several_commands_asks_which_one_to_use() {
        let config = crate::domain::config::AppConfig {
            open_rules: Some(vec![crate::domain::config::LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some("md.exe".to_string()),
                commands: Some(vec!["code.exe".to_string(), "notepad.exe".to_string()]),
            }]),
            ..Default::default()
        };

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\readme.md"),
                "readme.md"
            ),
            OpenRuleAction::Choose(vec![
                "md.exe".to_string(),
                "code.exe".to_string(),
                "notepad.exe".to_string(),
            ])
        );
    }

    /// 候補が 2 つ以上あるときは、**長さ超過でも選択メニューを先に出す**（#1919）。
    ///
    /// 長さは候補ごとに違う結果になるので、並べる前に判定してしまうと「1 つが長い」という
    /// 理由で残りの候補ごと断ることになる。判定は選択の後（`open_with_menu`）。
    #[test]
    fn an_overlong_candidate_does_not_stop_the_menu_from_appearing() {
        let long = "x".repeat(crate::infrastructure::external_app_launch::MAX_COMMAND_LINE);
        let config = crate::domain::config::AppConfig {
            open_rules: Some(vec![crate::domain::config::LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some(long.clone()),
                commands: Some(vec!["code.exe".to_string()]),
            }]),
            ..Default::default()
        };

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\readme.md"),
                "readme.md"
            ),
            OpenRuleAction::Choose(vec![long, "code.exe".to_string()])
        );
    }

    /// 外部プロセスへ渡せない項目では、複数候補の行でも**メニューを出さない**（#1919）。
    ///
    /// 引かない条件は候補の数に依らない。ここが漏れると、クラウド上のファイルで選択肢が
    /// 出たのに何を選んでも起動できない、という行き止まりができる。
    #[test]
    fn an_unpassable_item_never_opens_the_choice_menu() {
        let config = crate::domain::config::AppConfig {
            open_rules: Some(vec![crate::domain::config::LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some("md.exe".to_string()),
                commands: Some(vec!["code.exe".to_string()]),
            }]),
            ..Default::default()
        };

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                false,
                Path::new("gdrive://abc123"),
                "readme.md"
            ),
            OpenRuleAction::Fallthrough
        );
    }
}
