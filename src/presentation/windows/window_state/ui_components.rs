use crate::application::roles_updater::ViewId;
use crate::presentation::components::breadcrumb_bar::BreadcrumbBar;
use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
use crate::presentation::components::omnibar::OmnibarMode;
use crate::presentation::components::pane::PaneId;
use crate::presentation::components::preview_host::PreviewHost;
use crate::presentation::components::specs::{
    AddressBarOperation, FolderBarOperation, ToolbarOperation,
};
use crate::presentation::components::status_bar::StatusBar;

#[derive(Default)]
pub struct UIComponents {
    /// Omnibar 本体（#644）。パス入力/フィルター等を単一 COMBOBOX で扱う。実装は
    /// [`AddressBar`](crate::presentation::components::address_bar::AddressBar)、
    /// テストでは `MockAddressBar`。`toolbar` と同じ理由で trait object にする
    /// （具象型のままだと HWND を必要とする本物しか置けず、`refresh_address_drive_bar` の
    /// アドレスバー／ドライブバー同期を回帰テストで固定できない #983）。
    pub address_bar: Option<Box<dyn AddressBarOperation>>,
    /// `refresh_address_drive_bar` が COMBOBOX へ書いた文字と、それが指す場所（#2420）。
    ///
    /// 表示名（Shell の「デスクトップ」・セクションのローカライズ名・OneDrive 等）は
    /// `VirtualPath::from_string` では元の場所へ戻らないので、文字を変えない Enter はこちらで
    /// 場所へ戻す。他の `set_path`（照合語・履歴 nav・空）が書いた文字は、控えと食い違えば
    /// `from_string` へ落ち、一致する場合（履歴 nav の `C:\foo` など）は同じ場所を指す。
    pub address_text_origin: Option<(String, crate::domain::virtual_path::VirtualPath)>,
    /// パンくずバー（#676）。`address_bar` と同じ矩形に重なり、
    /// [`OmnibarMode::Breadcrumb`] のときだけ可視になる（編集時は COMBOBOX と入れ替わる）。
    pub breadcrumb_bar: Option<BreadcrumbBar>,
    /// Omnibar の現在モード（#644）。`address_bar` の意味・通知・背景更新可否を切り替える。
    pub omnibar_mode: OmnibarMode,
    /// 一時的な入力モード（Filter / Search / Mark）を**どの一覧で始めたか**（#644 / #2216）。
    ///
    /// モードは窓に 1 つで、[`omnibar_mode`](Self::omnibar_mode) が Filter / Search / Mark の間だけ
    /// `Some`。照合語の適用・解除・確定・再構築後の維持判定はすべてこの起点の一覧に対して行う
    /// （そのときのアクティブペインではない）。ペインを移ってから `Esc` を押しても、絞り込みが
    /// 掛かっている起点側が解除される。Command / Tabs はペインに結びつかないので起点を持たない。
    pub omnibar_origin: Option<OmnibarOrigin>,
    /// 即時フィルター中の「上へ」でまずフィルターを解除するか（#1442）。`config.toml` の
    /// `[filter] clear_on_go_up` を起動時と `SettingsChanged` で写した実行時の値。
    ///
    /// 打鍵のたびに `ConfigRepository::load`（TOML の読み込みと解析）を通さないためにここへ
    /// 持つ（`services.jump_list_recent_enabled` と同型のキャッシュ）。既定は `false`。
    pub filter_clear_on_go_up: bool,
    /// グループ非表示の一覧で左ペインの ← / 右ペインの → が親フォルダーへ移動するか（#1482）。
    /// `[navigation] side_arrow_go_up` を起動時と `SettingsChanged` で写した実行時の値
    /// （`filter_clear_on_go_up` と同型のキャッシュ）。既定は `false`。
    pub side_arrow_go_up: bool,
    /// 親が無い場所で Backspace が `drives://` へ移動するか（#1482）。
    /// `[navigation] root_backspace_drives` を写した実行時の値（同型のキャッシュ）。既定は `false`。
    pub root_backspace_drives: bool,
    /// 直前に確定したマークパターン（#860）。`mark-pattern-toggle`（トグル）が対象を決めるのに
    /// 使い、`G` でモードへ入るときは入力欄へ復元する（記憶を入力欄という見える場所に置き、
    /// 「今トグルを実行したら何が起きるか」を確認できるようにするため）。
    ///
    /// フォルダーを移動しても捨てない。トグルは「記憶したパターンを今のリストへ適用する」
    /// 意味なので、別フォルダーで同じマスクを使い回せた方が有用で、陳腐化もしない。
    pub omnibar_mark_pattern: Option<String>,
    /// 直前に選んだフォルダー比較の条件（#861）。次に `compare-mark` を実行したときのチェック
    /// ボックス初期値に使う。`None`（まだ一度も使っていない）なら
    /// [`CompareCriteria::default`] で開く。
    ///
    /// `omnibar_mark_pattern` と同じく、フォルダーを移動しても捨てない（同じ条件で別フォルダーを
    /// 比較していくのが主用途のため）。config へは永続化せず、セッション内でのみ覚える。
    ///
    /// [`CompareCriteria::default`]: crate::application::folder_compare::CompareCriteria::default
    pub compare_criteria: Option<crate::application::folder_compare::CompareCriteria>,
    /// 直前に重複検索のオプションで確定した探し方と絞り込み文字列（#1466）。次回ダイアログの
    /// 初期値に使う。`compare_criteria` と同じ扱いで、セッション内のみ・config へは永続化しない。
    /// `None`（まだ一度も使っていない）なら全重複・絞り込みなしで開く。
    pub duplicate_options: Option<(crate::application::duplicate_finder::DuplicateMode, String)>,
    /// 直前にプレビューで選んだ同期モード（#940）。次回プレビューを開いたときの初期選択に使う。
    ///
    /// `compare_criteria` と同じ扱いで、フォルダーを移動しても捨てず、config へは永続化しない。
    /// `None`（まだ一度も使っていない）なら削除を伴わない
    /// [`SyncMode::default`](crate::application::folder_sync::SyncMode::default) で開く。
    pub sync_mode: Option<crate::application::folder_sync::SyncMode>,
    /// 直前にプレビューで選んだ同期の判定オプション（#1383）。`compare_content` は次回の
    /// **走査**に、`ignore_date` は次回プレビューの初期値に使う。`sync_mode` と同じ扱い
    /// （セッション内のみ）。`None` なら日付で比べ、内容は読まない。
    pub sync_options: Option<crate::application::folder_sync::SyncOptions>,
    /// 取得待ちのパンくずフライアウト（#825）。シェブロンを押してから子一覧が届くまでの間だけ
    /// `Some`。到着した結果がこの要求のものかを照合し、古い結果を捨てるために持つ。
    pub breadcrumb_flyout: Option<BreadcrumbFlyoutPending>,
    /// パス編集中のサブフォルダー補完（#1377）。打ちかけのセグメントの親を列挙している間と、
    /// 列挙済みの子で候補を出している間だけ `Some`。`Edit` モードを抜けると
    /// `OmnibarController::set_mode` が捨てる。
    pub path_completion: Option<PathCompletionState>,
    /// 移動先・宛先ダイアログのサブフォルダー補完（#2317）で、取得中の列挙 1 本。
    ///
    /// 補完する入力欄はモーダル中のダイアログにあり、主窓の状態を持たない。列挙の投入と完了の
    /// 受け取りは主窓の役目なので、完了をどのダイアログへ・どの親の綴りとして転送するかを
    /// ここに控える。モーダルは同時に 1 枚なので 1 本で足りる。
    pub dialog_path_completion: Option<DialogPathCompletionSlot>,
    /// カスケード宛先メニュー（#1359）を出している間の控え。子フォルダーの列挙はポップアップの
    /// モーダルループの外（主窓）で投入・受け取りするので、どのメニューのどのノード宛てかを
    /// ここに持つ。メニューは同時に 1 枚なので 1 本。
    pub cascade_dest: Option<super::cascade_dest_menu::CascadeDestSlot>,
    /// コマンドパレット（#42）で現在ドロップダウンに並んでいる実行対象の列（表示順）。
    /// COMBOBOX のリスト位置（`CB_GETCURSEL`）から実行対象を引くために保持する。
    /// itemdata ポインタの再解釈を避けるため、対応はこの並列 Vec で行う。
    ///
    /// ユーザー定義コマンド（#1344）はエイリアスで持つ——並び順 index で持つと、候補を出して
    /// から選ぶまでのあいだに config が外部編集されたとき、画面で選んだのと違う登録が起動する。
    pub omnibar_command_results: Vec<crate::presentation::command_registry::PaletteTarget>,
    /// コマンドパレット（#42）が候補に混ぜる、名指しできるユーザー定義コマンド（#1344）。
    ///
    /// **パレットを開いたときに 1 度だけ**設定から解決して置く。1 打鍵ごとに解決し直すと、
    /// `ConfigRepository::load` がそのたびに config.toml を読んで TOML を解析する
    /// （キャッシュを持たない）——UI スレッドでのファイル I/O を打鍵ごとに走らせることになる。
    /// スナップショットで持つのはランチャーのポップアップと同じ作法で、開いている最中に
    /// 設定が変わっても並びが動かない利点もある。
    pub omnibar_user_commands: Vec<crate::presentation::command_registry::user_entries::UserEntry>,
    /// タブ一覧モード（#1392）で現在ドロップダウンに並んでいる行の指す先（表示順）。
    /// `omnibar_command_results` と同じく COMBOBOX のリスト位置から引く並列 Vec。
    ///
    /// 開いている間に届く `AppMessage`（#1991 の自動クローズ等）でタブが消えても別のタブへ
    /// 跳ばないよう、行は index でなく同一性（`PaneId` / `ViewId`）で持つ。
    pub omnibar_tab_results: Vec<crate::presentation::windows::window_state::tab_list::TabTarget>,
    /// タブ一覧モード（#1392）を**開いた時点**の全行。打鍵ごとの絞り込みはこの列に掛ける。
    ///
    /// 打鍵ごとに組み立て直さないのは、行の名前が `Tab::get_name` → FS の表示名解決
    /// （シェル FS は COM 呼び出し）を通るため——コマンドパレットがユーザー定義コマンドを
    /// 開いたときに 1 度だけ解決する（`omnibar_user_commands`）のと同じ作法。行は同一性で
    /// 持ち確定時に引き直すので、開いている間にタブが増減しても別のタブへは跳ばない。
    pub omnibar_tab_rows: Vec<crate::presentation::windows::window_state::tab_list::TabRow>,
    /// 場所へ移動モード（#1425）で現在ドロップダウンに並んでいる行の指す先（表示順）。
    /// `omnibar_tab_results` と同じく COMBOBOX のリスト位置から引く並列 Vec。
    pub omnibar_go_results: Vec<crate::presentation::windows::window_state::goto_list::GotoTarget>,
    /// 場所へ移動モード（#1425）を**開いた時点**の全行。打鍵ごとの絞り込みはこの列に掛ける。
    ///
    /// 打鍵ごとに組み立て直さないのは、候補源の収集が既知フォルダーの解決やドライブの列挙を
    /// 伴うため（`omnibar_tab_rows` と同じ作法）。
    pub omnibar_go_rows: Vec<crate::presentation::windows::window_state::goto_list::GotoRow>,
    /// コマンドバー（#677）。ツリー/リストと同じく trait object で持つ。実装は
    /// [`Toolbar`](crate::presentation::components::toolbar::Toolbar)、テストでは `MockToolbar`。
    /// 具象型のままだと、HWND を必要とする本物しか置けず、フォーカス遷移でボタン可否が
    /// 追随することを回帰テストで固定できない。
    pub toolbar: Option<Box<dyn ToolbarOperation>>,
    /// 登録フォルダー常設バー（#1431）。ヘッダー帯のコマンドバー行の下。`toolbar` と同じ理由で
    /// trait object（テストでは `MockFolderBar`）。中身は `FolderBarController::sync` が張り替える。
    pub folder_bar: Option<Box<dyn FolderBarOperation>>,
    pub status_bar: Option<StatusBar>,
    pub cloud_status_icons: Option<CloudStatusIcons>,
    /// フローティングプレビューウィンドウ（#1443）。`preview_host` を中へ付け替えて出す器で、
    /// 出ている間だけ `Some`。**ホストより先に drop する**（フィールドの宣言順。drop で窓が
    /// 壊れるとき `WM_DESTROY` がホストを主窓へ戻すので、ホストが先に壊れていると戻す相手が
    /// 無い）。
    pub preview_window: Option<crate::presentation::components::preview_window::PreviewWindow>,
    /// プレビュー描画ホスト（#795）。`preview_visible` が ON のとき生成され、選択ファイルの
    /// 内容を右ペインへ描画する。`Default` では `None`（初回トグル時に遅延生成）。
    pub preview_host: Option<PreviewHost>,
}

/// 取得中のパンくずフライアウト要求（#825）。
///
/// 子一覧は FS への I/O なので、押してから届くまでにユーザーは別の場所へ移れる。届いた結果を
/// そのまま出すと「押した覚えのない場所の一覧」が開くため、**投入したジョブ・投入元のタブ・
/// 投入時点の対象**を覚えて照合する。3 つとも要る:
///
/// - `job_id` … どの要求の結果かの識別。
/// - `view_id` … 押した**タブ**の同定。パンくずは常にアクティブタブを映す 1 本の帯なので、
///   列挙待ちの間にタブやペインを切り替えられる。
/// - `target` … 同じセグメント番号が別のフォルダーを指すようになる場合の検出。
///
/// `target` だけでは足りない。`C:\Users\A` で `C:\Users` のシェブロンを押し、完了前に
/// `C:\Users\B` の別タブ／別ペインへ切り替えると、同じ添字が同じ祖先を指したまま照合が通り、
/// 切り替えた先で突然フライアウトが開いて選択もそちらへ適用されてしまう。
pub struct BreadcrumbFlyoutPending {
    /// 投入した列挙ジョブ。到着した完了通知がこの要求のものかを識別する。
    pub job_id: crate::application::job_manager::JobId,
    /// 投入元のタブ（`Tab::view_id` はタブ生成時に発行される一意な ID なので、ペインとタブの
    /// 両方をこれ 1 つで同定できる）。
    pub view_id: crate::application::roles_updater::ViewId,
    /// 子を出す対象セグメントの絶対インデックス。
    pub segment_index: usize,
    /// 投入時点の対象パス。届いた時点で同じセグメントが別の場所を指していたら捨てる。
    pub target: crate::domain::virtual_path::VirtualPath,
    /// メニューを開くスクリーン座標（押されたシェブロンの左下）。
    pub anchor: (i32, i32),
}

impl BreadcrumbFlyoutPending {
    /// 押したときと同じタブ・同じ場所のままか（`job_id` の一致を確認した後に使う）。
    ///
    /// 引数はどちらも**現在**の値で、`None`（アクティブタブが取れない／セグメントが消えた）は
    /// 不一致として扱う。
    pub fn still_targets(
        &self,
        view_id: Option<crate::application::roles_updater::ViewId>,
        segment_target: Option<&crate::domain::virtual_path::VirtualPath>,
    ) -> bool {
        view_id == Some(self.view_id) && segment_target == Some(&self.target)
    }
}

/// パス編集中の入力補完の状態。サブフォルダー補完（#1377）とスキームの入力補助（#1493）が
/// 同じドロップダウン・同じキーの意味を共有する。
///
/// 子の一覧は**親の綴りごとに 1 度だけ**取り、同じ親への打鍵はこの一覧を絞り直すだけにする
/// （打鍵のたびに列挙すると、遅い共有やクラウドでは結果が入力に追いつかない）。
pub struct PathCompletionState {
    /// 列挙している親の綴り（利用者が打ったまま。最後の区切りを含む）。届いた結果を今の入力と
    /// 照合し、候補の文字列を組む元にもなる。スキームの候補（[`PathListing::Schemes`]）は親を
    /// 持たないので空。
    pub parent_text: String,
    /// 候補の出どころと取得状況。
    pub listing: PathListing,
    /// いまドロップダウンに並べている候補（表示順）。空なら候補を出していない
    /// （ドロップダウンの中身は履歴・登録フォルダーのまま）。
    pub shown: Vec<CompletionRow>,
}

/// ドロップダウンに並べた補完候補 1 行。
///
/// 行の文字列と確定で書く文字列を分けて持つ。COMBOBOX の行は矢印で選ぶとそのまま EDIT へ写る
/// ので、スキームの行（`sftp://  —  説明`）は写った文字列のままでは開けない（#1493）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionRow {
    /// ドロップダウンの行の文字列（＝矢印で選んだとき EDIT へ写る文字列）。
    pub row: String,
    /// 確定（`Tab`・クリック、スキームの行なら `Enter` も）で EDIT へ書く文字列。
    pub accept: String,
}

/// [`UIComponents::dialog_path_completion`] の控え（#2317）。
pub struct DialogPathCompletionSlot {
    /// 結果を転送するダイアログ。
    pub dialog: windows::Win32::Foundation::HWND,
    /// 列挙している親の綴り（ダイアログが打ったまま）。ダイアログ側は今の入力と照合する。
    pub parent_text: String,
    /// 投入した列挙ジョブ。完了の照合と取り消しに使う。
    pub job_id: crate::application::job_manager::JobId,
}

/// [`PathCompletionState::listing`] の取得状況。
pub enum PathListing {
    /// 列挙ジョブの完了待ち。
    Pending(crate::application::job_manager::JobId),
    /// 取得済みの子フォルダー名。列挙に失敗した親も空で持つ（同じ親を打鍵のたびに列挙し直さない）。
    Ready(Vec<String>),
    /// スキームの入力補助（#1493）。表（`REMOTE_SCHEMES`）から打鍵ごとに同期で絞るので、取得は無い。
    Schemes,
}

/// 一時的な入力モードの起点（#2216）。
///
/// 「同一ディレクトリの refresh（ファイル操作完了・監視）では維持し、別ディレクトリへの
/// ナビゲーションで畳む」（#644）の基準に、**どのペインのどのタブか**を足したもの。ペイン番号や
/// タブ番号は同一性にならない（左ペインを畳むと右が 0 へ昇格する。[`PaneId`] のドキュメント）ので
/// `PaneId` / `ViewId` で持ち、今の `(pane_index, tab_index)` は
/// [`tab_list::resolve_open`](super::tab_list::resolve_open) で引き直す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmnibarOrigin {
    /// モードを始めたペイン。
    pub pane_id: PaneId,
    /// モードを始めたときそのペインが表示していたタブ。一覧（`list_view`）はタブが持つので、
    /// 照合語が掛かる先はこのタブの一覧。
    pub view_id: ViewId,
    /// 始めたときのディレクトリ（canonical URL）。起点のタブがこれと違う場所を開いたら
    /// ナビゲーションと見なして畳む。
    pub canonical: String,
}

impl UIComponents {
    /// カーソル移動の 3 トグル（#1482, `[navigation]`）を実行時の値へ写す。起動時
    /// （`WindowState` の初期化）と `SettingsChanged` の両方がここを通る——写し込みの経路を
    /// 1 本にしておかないと、片方だけ書き足し忘れても型は通り、「再起動しないと効かない」
    /// 「起動直後は効かない」になる。
    ///
    /// 端ループはビュー（`ItemListView`、config を持たない）が打鍵のたびに読むプロセス全体の
    /// フラグ、残り 2 つは窓ごとのキャッシュ（`filter_clear_on_go_up` と同型）。
    pub fn apply_cursor_navigation(&mut self, config: &crate::domain::config::AppConfig) {
        crate::presentation::itemviews::item_list_view::set_cursor_wrap(config.wrap_cursor());
        self.side_arrow_go_up = config.side_arrow_goes_up();
        self.root_backspace_drives = config.root_backspace_opens_drives();
    }
}

#[cfg(test)]
mod tests {
    use super::BreadcrumbFlyoutPending;
    use crate::application::job_manager::JobId;
    use crate::application::roles_updater::ViewId;
    use crate::domain::virtual_path::VirtualPath;

    fn users() -> VirtualPath {
        VirtualPath::from_string(r"C:\Users")
    }

    /// `C:\Users\A` のタブで `C:\Users` のシェブロンを押した状態。
    fn pending() -> BreadcrumbFlyoutPending {
        BreadcrumbFlyoutPending {
            job_id: JobId::from_raw(7),
            view_id: ViewId(1),
            segment_index: 2,
            target: users(),
            anchor: (10, 20),
        }
    }

    /// 3 トグル（#1482）が config の値どおりに写る（on → off の往復で、どれか 1 つでも
    /// 写し忘れれば落ちる）。
    #[test]
    fn apply_cursor_navigation_mirrors_the_three_toggles() {
        use super::UIComponents;
        use crate::domain::config::{AppConfig, NavigationConfig};
        use crate::presentation::itemviews::item_list_view::{
            CursorWrapGuard, cursor_wrap_enabled,
        };

        let _guard = CursorWrapGuard::set(false);
        let on = AppConfig {
            navigation: Some(NavigationConfig {
                wrap_cursor: Some(true),
                side_arrow_go_up: Some(true),
                root_backspace_drives: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut ui = UIComponents::default();
        ui.apply_cursor_navigation(&on);
        assert!(cursor_wrap_enabled());
        assert!(ui.side_arrow_go_up);
        assert!(ui.root_backspace_drives);

        ui.apply_cursor_navigation(&AppConfig::default());
        assert!(!cursor_wrap_enabled());
        assert!(!ui.side_arrow_go_up);
        assert!(!ui.root_backspace_drives);
    }

    #[test]
    fn the_same_tab_at_the_same_place_is_accepted() {
        assert!(pending().still_targets(Some(ViewId(1)), Some(&users())));
    }

    #[test]
    fn switching_to_a_tab_that_shares_the_ancestor_is_rejected() {
        // `C:\Users\A` で押し、完了前に `C:\Users\B` の別タブ／別ペインへ切り替えた場合。
        // 同じ添字が同じ祖先（`C:\Users`）を指したままなので**パスの照合だけでは通ってしまう**。
        // 通すと、切り替えた先で押した覚えのないフライアウトが開き、選択もそちらへ適用される。
        assert!(!pending().still_targets(Some(ViewId(2)), Some(&users())));
    }

    #[test]
    fn navigating_the_same_tab_elsewhere_is_rejected() {
        // 同じタブのまま別階層へ移り、その添字が別の場所を指すようになった場合。
        let other = VirtualPath::from_string(r"C:\Windows");
        assert!(!pending().still_targets(Some(ViewId(1)), Some(&other)));
    }

    #[test]
    fn a_missing_tab_or_segment_is_rejected() {
        // アクティブタブが取れない／セグメントが溢れて消えたときは採用しない。
        assert!(!pending().still_targets(None, Some(&users())));
        assert!(!pending().still_targets(Some(ViewId(1)), None));
    }
}
