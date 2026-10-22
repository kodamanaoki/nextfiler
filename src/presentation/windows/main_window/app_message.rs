//! 全 WM_APP カスタムメッセージを単一の型付き enum + 単一ディスパッチへ集約する基盤 (#685)。
//!
//! UI スレッド ⇄ バックグラウンドスレッド間の通知は、従来オフセット定数・別名 `pub const`・
//! 受信関数内のローカル変数に分散した個別の `WM_APP + offset` メッセージで行っていた。本モジュールは
//! それらを [`AppMessage`] の各バリアントへ内包し、[`WM_APP_DISPATCH`] 1 本で搬送する。
//!
//! 搬送規約: `WM_APP_DISPATCH` の `LPARAM` は常に `Box::into_raw(Box<AppMessage>)` の生ポインタ、
//! `WPARAM` は未使用 (`0`)。送信は [`post_app_message`]（`PostMessageW`・非同期）または
//! [`send_app_message`]（`SendMessageW`・同期）で行い、受信側 `app_messages::handle` が
//! [`from_lparam`] で所有権をちょうど 1 回だけ回収する。搬送物が単一型 `Box<AppMessage>` に
//! 揃うため、送信失敗時の自己回収が monomorphic な 1 本で済み、キャスト型消去の危険が消える。

use crate::application::job_manager::{
    DuplicateNameResolvedPayload, FolderSizeUpdate, InfoMetadataPayload, JobId, ListDirCompletion,
    ListDirPartial, MetadataScanCompletion, PreviewReadyPayload, RoleResolvedPayload,
    ShortcutResolvedPayload, SortDoneCompletion, TreeExpansionCompletion,
};
use crate::domain::auth::ServiceType;
use crate::domain::error::AppError;
use crate::presentation::itemviews::virtual_data_object::VirtualMoveDeletePayload;
use crate::presentation::keyboard::handlers::KeyboardStateProvider;
use crate::presentation::windows::file_operation_notifier::{CompletePayload, ProgressPayload};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SendMessageW, WM_APP};

/// 集約後の唯一のカスタムメッセージ ID。旧オフセット 1〜44 は全廃し、この 1 本へ集約する。
/// `WM_APP + 0` は旧定義（オフセットは 1 以上）と衝突せず、`AuthWaitDialog` 専用の
/// `WM_APP + 99` とも無衝突。
pub const WM_APP_DISPATCH: u32 = WM_APP;

/// UI スレッドが処理する全アプリケーションメッセージ。1 バリアント = 1 通知種別で、
/// ペイロードをバリアントに内包する。追加は本 enum へのバリアント追加のみで済み、
/// `app_messages::handle` の `match` 網羅性チェックが処理漏れをコンパイルエラー化する。
pub enum AppMessage {
    // --- ジョブ / 通知（背景ワーカー → UI, PostMessageW, ペイロード内包）---
    // 箱に入れるのは他のバリアントとの大きさの差を詰めるため（#2531 で `TransferUndoInfo` が
    // 配下の着地を持ち、`clippy::large_enum_variant` の閾値を超えた）。
    FileOpComplete(Box<CompletePayload>),
    FileOpProgress(ProgressPayload),
    FileOpCancel {
        job_id: JobId,
    },
    ListDirComplete(ListDirCompletion),
    ListDirPartial(ListDirPartial),
    RoleResolved(RoleResolvedPayload),
    SortDone(SortDoneCompletion),
    /// メタデータ全件走査（#1385）の完了。完了時に 1 回だけ届く。`Tab.metadata_scan` の JobId と
    /// 一致しないもの（移動・タブ閉鎖・モデル差し替え後）は捨てる。
    MetadataScanned(MetadataScanCompletion),
    /// 選択ファイルのプレビュー生成完了（#795）。`target` の世代が現在の選択と一致するときだけ採用する。
    PreviewReady(PreviewReadyPayload),
    /// 詳細タブの選択項目メタデータの読み取り完了（#1507）。`target` の世代が現在と一致するときだけ採用する。
    InfoMetadataReady(InfoMetadataPayload),
    /// リンクファイル（`.lnk` / `.url`）の参照先解決完了（#1054 / #1055 / #1062）。フォルダーと
    /// クラウドの場所はペイン内で遷移し、リンク切れは通知する。ファイル参照先の扱いは種別で
    /// 分かれ、`.lnk` は引数・作業ディレクトリを保つためリンク自体をシェルへ渡す（リモート FS
    /// 上ならシェルへ渡せないので、解決済みローカルパスを実行する, #1062）。`.url` はクラウド上の
    /// ファイルなら Office URI（#1063）、一般 Web URL ならブラウザーへ渡す。
    /// 解決中に移動していれば結果は捨てる。
    ShortcutResolved(ShortcutResolvedPayload),
    /// 複製の一意名解決完了（#1087）。受け取ってから複製の入力ダイアログを開く。解決中に
    /// 移動していれば結果は捨てる（今いる場所と無関係なダイアログを開かない）。
    DuplicateNameResolved(DuplicateNameResolvedPayload),
    /// フォルダーサイズ計算（#39）の途中経過・完了・中断。走査は数十秒かかりうるので、
    /// 完了だけでなく途中経過も同じバリアントで届く（`phase` で区別する）。in-flight の
    /// `JobId` と一致しないものは古い要求の残りなので捨てる。
    FolderSizeUpdate(FolderSizeUpdate),
    /// フォルダーサイズキャッシュ（#1415）の陳腐化確認（#2327）で、直接 stat した mtime が記録と
    /// 食い違った行。stat は SMB で数十秒ブロックしうるので背景で取り、ここで UI へ戻す。
    /// 投入元のタブが移動していてもキャッシュの無効化は行う（表示だけ照合で絞る）。
    FolderSizeCacheChecked(
        crate::presentation::windows::window_state::folder_size_controller::FolderSizeCheckResult,
    ),
    /// 別の窓の陳腐化確認（#2327）が無効化した位置のキー（`location_match_key`）。この窓で同じ
    /// 記録を `≈` で出している行の表示と比較キーを外す（キャッシュはプロセス内で共有）。
    FolderSizeCacheDiscarded(Vec<String>),
    TreeExpandComplete(TreeExpansionCompletion),
    VirtualMoveDelete(VirtualMoveDeletePayload),

    /// 仮想エントリ（外部 D&D / クリップボードコピー）の収集が失敗した（#1521）。
    ///
    /// 収集は背景スレッドで走るため、失敗を見られるのはそこだけになる。同期実装では呼び出し側が
    /// その場で `Err` を見て警告トーストを出していたので、代わりにこのメッセージで戻して同じ
    /// 警告を出す。キャンセル（ドロップされずに終わったドラッグなど）では飛ばさない。
    VirtualEntriesFailed,

    /// アイテム状態オーバーレイ（#479）の走査完了。`dir_key` は走査したフォルダー
    /// （[`dir_key`](crate::presentation::itemviews::overlay_badges::dir_key)）で、走査中に
    /// 移動していれば結果は捨てる（今どのタブも表示していないフォルダーの状態は誰も見ない）。
    ///
    /// 中身は `Box` で運ぶ。1 フォルダーぶんの状態表は他バリアントより大きくなりうるため
    /// （enum 全体のサイズが引きずられる）。
    OverlayStatesScanned {
        dir_key: String,
        states: Box<crate::application::overlay_provider::OverlayStates>,
    },

    /// ステータスバーのディスク空き容量の問い合わせ完了（#1192）。`GetDiskFreeSpaceExW` は
    /// コールドなマップネットワークドライブで実測 5.8 秒かかるため背景スレッドで走らせ、
    /// 結果をここで受け取る。`query` は問い合わせ先のパスで、受信時の現在パスと一致するときだけ
    /// 採用する（問い合わせ中に移動していれば捨てる）。取得できなければ `value` は `None`。
    DiskSpaceProbed {
        query: std::path::PathBuf,
        value: Option<(u64, u64)>,
    },

    /// ホーム画面（#681）の中身の収集完了。ドライブ列挙・ピンの表示名解決・Recent の `.lnk`
    /// 解決・アイコン解決・容量取得はいずれもブロックしうるため背景スレッドで集め、結果を
    /// ここで受け取る。受信時にそのペインがホームを表示していなければ捨てる（移動先と
    /// 無関係な中身を裏で差し替えない）。
    ///
    /// 中身は `Box` で運ぶ。カード数十枚ぶんの文字列を含み、[`AppMessage`] の他バリアントより
    /// 大きくなるため（enum 全体のサイズが引きずられる）。
    HomeContentLoaded {
        pane_index: usize,
        content: Box<crate::presentation::components::home_view::HomeContent>,
    },

    /// 表示中フォルダーの存在確認（#552）の完了（#1198 / #1310）。背景スレッドで走らせ、結果を
    /// ここで受け取る。`path` は確認した場所で、受信時にそのペインがまだ同じ場所を表示している
    /// ときだけ採用する（確認中に移動していれば捨てる）。
    ///
    /// 起こし方は監視の有無で 2 通りある。ローカルは 1 秒周期のタイマー、監視を持たない FS
    /// （クラウド・接続型・アーカイブ）は列挙が終わった直後に 1 回だけ（#1310）。判定と祖先探索は
    /// どちらも同じ経路を通り、このメッセージで戻る。
    ///
    /// `fallback` が `Some` なのは「確かに消えていて、遡れる祖先が見つかった」ときだけで、その
    /// 場合のみ祖先へフォールバックする。健在・判定不能（ネットワーク断など）・祖先も全滅、は
    /// いずれも `None`＝何もしない。
    FolderExistenceProbed {
        pane_index: usize,
        path: crate::domain::virtual_path::VirtualPath,
        fallback: Option<crate::domain::virtual_path::VirtualPath>,
    },

    // --- ローカルフォルダー監視（infra → UI, PostMessageW）---
    FsChanged {
        pane_index: usize,
    },
    TreeFsChanged,

    /// 全監視を今の方針へ張り直す（#1495）。取り外し中のドライブ配下を外す／戻すとき、
    /// 要求した窓以外の窓へ配る。受け側は `DirWatcherController::reapply_watch_policy`。
    /// `resync` が真なら、監視を止めていた間の変更も取り込み直す（取り外し失敗で除外を戻すとき）。
    ReapplyWatchPolicy {
        resync: bool,
    },

    /// ドライブバー・ツリーから、**押した対象のドライブ**の安全な取り外しを要求する（#1495）。
    /// `drive` は `E:\` 形式のルート。受け側は `EjectController::start`。`WM_COMMAND` は id しか
    /// 運べずアクティブペインの現在ドライブを対象にしてしまうため、対象を運ぶこちらを使う。
    EjectDriveRequested {
        drive: std::path::PathBuf,
    },

    /// フォルダーをドライブ文字へマウントする（`subst` 相当, #1414）。マウントの唯一の入口
    /// （受け側は `DriveMountController::mount`）。コマンドのポップアップの選択も、一覧の
    /// 右クリックも、`WM_COMMAND` では対象のフォルダーを運べないのでこれへ合流する。
    MountFolderRequested {
        folder: std::path::PathBuf,
        letter: char,
    },

    /// `letter:` のマウントを解除する（#1414）。解除の唯一の入口（受け側は
    /// `DriveMountController::unmount`）。ドライブバー・ツリーは押した対象の文字を運ぶ。
    UnmountDriveRequested {
        letter: char,
    },

    /// `letter:` のネットワークドライブ（OS のネットワーク接続）を切断する（#1378）。切断の
    /// 唯一の入口（受け側は `NetworkDriveController::disconnect`）。コマンドも、強制切断の
    /// 確認（`force = true`）も、ドライブバー・ツリーの右クリックもこれへ合流する。
    DisconnectNetworkDriveRequested {
        letter: char,
        /// 開いているファイルがあっても切る（確認を経たときだけ真）。
        force: bool,
        /// 利用者が確認した接続先（強制切断の確認を経たときだけ `Some`）。今の接続先が
        /// これと違えば切らない——確認を出している間に同じ文字が別の共有へ割り当て直されると、
        /// 承諾していない共有を強制で切ってしまう。
        expected: Option<String>,
    },

    /// ネットワークドライブの切断（#1378）の結果。背景スレッド（`nf-net-disconnect`）から
    /// 要求元の窓（閉じていれば生存窓）へ戻す。`remote` は切断前に控えた共有名。
    NetworkDriveDisconnectFinished {
        letter: char,
        remote: String,
        force: bool,
        result: Result<(), crate::infrastructure::network_drive::DisconnectError>,
    },

    /// ドライブの増減を、ツリー・ドライブバー・ホームへ再同期する（#1414）。`subst` を
    /// 張った/外した窓から他の窓へ配る。受け側は `main_window::lifecycle::refresh_drive_views`
    /// （`WM_DEVICECHANGE` と同じ関数）。
    DrivesChanged,

    /// `letter:` の `subst` を外した（#1414）。外した窓から他の窓へ配る。受け側は
    /// [`DrivesChanged`](Self::DrivesChanged) と同じ再同期に加え、そのドライブを開いていた
    /// タブを実体のフォルダー `target` 側の同じ場所へ据え直す（`FsInvalidation::UnmountedDrive`）。
    DriveUnmounted {
        letter: char,
        target: std::path::PathBuf,
    },

    /// マウント先の空き文字を選ぶポップアップを開く（#1414）。`folder` はマウントするフォルダー。
    ///
    /// [`ShowPopupMenu`](Self::ShowPopupMenu) と**同じ理由**で投函する（コマンドの経路は
    /// `&mut WindowState` を握っている）。`PopupMenuKind` は `Copy` でフォルダーを運べないので
    /// 別のバリアントにしてある（`ShowOpenWithMenu` と同じ）。
    ShowMountLetterMenu {
        folder: std::path::PathBuf,
    },

    /// ドライブの取り外し要求（#1495）の結果。背景スレッド（`nf-eject`）から要求元の窓
    /// （閉じていれば生存窓）へ戻す。`drive` は `E:\` 形式のルート。
    DriveEjectFinished {
        drive: std::path::PathBuf,
        /// 開始時に取り外し中にした文字（同じデバイスの全文字）。失敗時にこれを外す。
        letters: Vec<char>,
        result: Result<(), crate::infrastructure::device_eject::EjectError>,
    },

    /// 一覧へ差分適用する監視イベント（#548）の per-item stat 完了（#1206）。`get_item` は
    /// ネットワークドライブで実測 12〜20 秒ブロックするため背景スレッドでまとめて取り、判定
    /// ロジックだけを UI スレッドで回す。
    ///
    /// stat 中にペインが移動・タブが切り替わっていれば結果ごと捨てる（今いる場所と無関係な差分を
    /// 当てない）。ペイロードが運ぶ引換券は「このペインの stat が進行中」の印そのもので、
    /// **受信側が差分適用を終えてから落とす**。ワーカー側で落とすと、落としてから投函するまでの
    /// 隙間に次のバッチの stat が始まり、そちらが先に完了するとイベント順序が入れ替わる。
    FsEventsStatted(crate::presentation::windows::window_state::fs_event_stat::ListStatResult),

    /// 検索結果一覧（`search://`）の追従 (#2250) の背景再照合完了。`get_item` の代わりに
    /// [`LiveSearchFileSystem::rematch`](crate::domain::live_search::LiveSearchFileSystem::rematch)
    /// を背景スレッドで回し、判定ロジック（当ててよいか・全体再列挙が要るか）だけを UI スレッドで
    /// 回す（[`FsEventsStatted`](Self::FsEventsStatted) と同じ形）。
    SearchEventsRematched(
        crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult,
    ),

    /// ツリーへ差分適用する監視イベント（#549）の per-item stat 完了（#1206）。
    /// [`AppMessage::FsEventsStatted`] のツリー版で、`batches` は親ディレクトリごとのイベント列。
    ///
    /// 適用側は親ノードの在否・展開/ロード済みを毎回引き直すので、stat 中にツリーが動いていれば
    /// 該当バッチが自然に no-op になる（一覧のような明示の照合は要らない）。
    TreeFsEventsStatted(crate::presentation::windows::window_state::fs_event_stat::TreeStatResult),

    // --- 認証（背景 → UI, PostMessageW）。サービス種別 `ServiceType` をペイロードに内包し、
    //     ログイン成功/失敗・トークン更新成功/失敗の 4 系統を 1 バリアントずつで扱う (#687)。
    //     従来はサービスごとに個別バリアント（計 22 個）へコピー展開していた。---
    LoginSuccess(ServiceType),
    LoginError(ServiceType, AppError),
    TokenRefreshed(ServiceType),
    TokenRefreshFailed(ServiceType, AppError),

    // --- 同期メッセージ（SendMessageW）---
    KeyEvent {
        vkey: u16,
    },
    CloseTab {
        pane_index: usize,
        tab_index: usize,
    },
    TabSelected {
        pane_index: usize,
        tab_index: usize,
    },
    /// タブの右クリックメニュー（#1734）で選ばれた、**押したタブを対象に取る**操作。
    ///
    /// `WM_COMMAND` へ流さないのは id しか運べないため——受信側は対象を自分で決めるしかなく、
    /// [`tab_ops`] の既存の入口はどれも「アクティブタブ」を基準に取る。押したタブが
    /// アクティブとは限らないので、それでは利用者が指していないタブの隣が閉じる（#1440 の
    /// ユーザーコマンドで塞いだのと同型の穴）。基準はここで運ぶ。
    ///
    /// メニューの「新しいタブ」「タブを閉じる」は [`NewTab`](Self::NewTab) /
    /// [`CloseTab`](Self::CloseTab) が既に同じ対象を運ぶのでそちらへ合流する。
    ///
    /// [`tab_ops`]: crate::presentation::keyboard::tab_ops
    TabMenuCommand {
        pane_index: usize,
        tab_index: usize,
        action: TabMenuAction,
    },
    /// タブバー右端の新規タブ(+)ボタンが押された（#679）。開く場所は押されたバーのペインの
    /// カレントパスで、`Ctrl+Insert`（[`tab_ops::open_new_tab`]）と同じ経路へ合流する。
    ///
    /// [`tab_ops::open_new_tab`]: crate::presentation::keyboard::tab_ops::open_new_tab
    NewTab {
        pane_index: usize,
    },
    /// タブバーの右クリックメニューで「閉じたタブを開き直す」が選ばれた（#1343）。
    /// [`NewTab`](Self::NewTab) と同じく**押したタブに依らずペインだけを運ぶ**——非アクティブ側の
    /// 帯（余白を含む）を押したときに、アクティブペインへ戻っては困る。受信側は
    /// [`tab_ops::reopen_closed_tab`] へ流す（コマンド `reopen-closed-tab` はアクティブペイン版の
    /// [`tab_ops::reopen_closed_tab_in_active_pane`] で同じ関数へ合流する）。
    ///
    /// [`tab_ops::reopen_closed_tab`]: crate::presentation::keyboard::tab_ops::reopen_closed_tab
    /// [`tab_ops::reopen_closed_tab_in_active_pane`]:
    ///     crate::presentation::keyboard::tab_ops::reopen_closed_tab_in_active_pane
    ReopenClosedTab {
        pane_index: usize,
    },
    /// ファイルドラッグがタブの上で滞留した（#1498）。そのタブへ切り替えて、ドラッグしたまま
    /// 切替先のフォルダーへ落とせるようにする。
    ///
    /// **アクティブペインは動かさない。** 選択由来ソースのドラッグ（#597 / 手動内部 D&D）は
    /// ドロップ時にアクティブペインの選択をソースとして読むため、ここで切り替えると別ペインの
    /// 選択を転送してしまう（一覧のスプリング遷移 #902 と同じ理由）。受信側は切替の前に
    /// ドラッグソースを凍結する。
    TabDragHoverSwitch {
        pane_index: usize,
        tab_index: usize,
    },
    /// タブがドラッグで並べ替えられた（#901）。バーは落とし先を伝えるだけで、順序の実体
    /// （`Pane::tabs`）とバーの並びは受け取った側が一度に入れ替える。
    ///
    /// `to_index` は **`from_index` を取り除いたあとの列**に対する挿入位置。
    TabReordered {
        pane_index: usize,
        from_index: usize,
        to_index: usize,
    },
    /// タブバーのタブが**反対ペインの帯**の上で離された（#1417）。
    ///
    /// `target` は相手の帯が自分の当たり判定から答えた落とし先で、+ ボタンなら複製、
    /// スロットならそこへの移動。実体は [`tab_ops::transfer_tab`] が行う。
    ///
    /// [`tab_ops::transfer_tab`]: crate::presentation::keyboard::tab_ops::transfer_tab
    TabDroppedOnPane {
        from_pane: usize,
        tab_index: usize,
        to_pane: usize,
        target: crate::presentation::components::tab_control::TabDropTarget,
    },
    /// タブバーのタブが帯の外（一覧の上）を運ばれている（#1497）。`screen_pt` はスクリーン座標。
    ///
    /// 2 ペイン化の落とし先（単一ペインで、一覧の右端 1/4）なら親は新しいペインの範囲に目印
    /// （`split_drop_overlay`）を出して `LRESULT(1)` を返し、そうでなければ目印を消して
    /// `LRESULT(0)` を返す。判定は [`tab_ops::split_drop_preview`] の 1 か所。
    ///
    /// [`tab_ops::split_drop_preview`]: crate::presentation::keyboard::tab_ops::split_drop_preview
    TabSplitHover {
        screen_pt: windows::Win32::Foundation::POINT,
    },
    /// タブバーのタブが一覧の右端（2 ペイン化の落とし先）で離された（#1497）。
    ///
    /// 親は `screen_pt` で落とし先を判定し直し、当たっていれば
    /// [`tab_ops::split_tab_to_new_pane`] で 2 ペイン目を作ってそこへ運ぶ。
    ///
    /// [`tab_ops::split_tab_to_new_pane`]:
    ///     crate::presentation::keyboard::tab_ops::split_tab_to_new_pane
    TabDroppedToSplit {
        from_pane: usize,
        tab_index: usize,
        screen_pt: windows::Win32::Foundation::POINT,
    },
    /// コマンドバーの「…」が押された（#677）。`(x, y)` はメニューを出す画面座標。
    /// メニューの構築には i18n とコマンド可否が要るため、バーではなく親側で組み立てる。
    ShowCommandOverflow {
        x: i32,
        y: i32,
    },
    /// コマンド（`WM_COMMAND`）から要求されたポップアップを開く（#1725）。
    ///
    /// **コマンドのディスパッチ経路から直に開けない**ため、いったん投函して借用を切る。
    /// `command_chain!` / `dispatch_commands!` は `&mut WindowState` を各ハンドラーへ渡すので、
    /// ハンドラーの中でポップアップのモーダルループを回すと、再入した `wnd_proc` が同じ
    /// `GWLP_USERDATA` から作る `&mut WindowState` と重なる。投函すればコマンドの処理が
    /// 終わってから開くので、そのときは借用が 1 つも生きていない。
    ShowPopupMenu(PopupMenuKind),
    /// `WindowState` を借用している最中に要求されたモーダルダイアログを開く（#1940）。
    ///
    /// [`ShowPopupMenu`](Self::ShowPopupMenu) と**同じ理由**で投函する。ダイアログの
    /// `run_modal_loop` もポップアップと同じく自分が消費しないメッセージを配送するので、
    /// `dispatch_commands!` やコントローラーが持つ `&mut WindowState` を握ったまま開くと、
    /// 再入した `wnd_proc` が `GWLP_USERDATA` から作る `&mut WindowState` と重なる。
    /// **中身を値へ写しても外側の可変参照は生きたまま**なので、写しでは閉じない。
    ShowModalDialog(ModalDialogKind),
    /// `WindowState` を借用している最中に出したくなった通知（#1957）。
    ///
    /// [`ShowModalDialog`](Self::ShowModalDialog) と**同じ理由**で投函する。`MessageBoxW` は
    /// 自前の `run_modal_loop` ではないが、OS の中で**投函済みの `AppMessage` を同じスレッドの
    /// `wnd_proc` へ配送する**ので、借用の重なり方は変わらない。
    ///
    /// **戻り値を使わない側だけ**がここへ来る（確認は答えが続きを駆動するので
    /// [`ModalDialogKind`] の各バリアントが受け持つ）。呼び出し元は答えを待たなくてよいので、
    /// #1942 のような制御フローの作り直しにはならない——代わりに**通知が 1 メッセージ遅れて
    /// 出る**。通知の直後に `return` するか関数末尾の口だけを移してあるので、順序が意味を
    /// 持つ処理を跨がない。
    NotifyUser(UserNotification),
    /// 同じ名前に複数の「開くアプリ」を割り当てた行に一致したので、どれで開くか選ばせる
    /// （#1919）。`X` / Enter / ダブルクリックと `V` の両方から届く。
    ///
    /// **候補は活性化した瞬間に確定させてここへ載せる。** 受信側で設定を引き直すと、
    /// ポップアップを開いている隙に設定が変わったときに選んだのと違うものが起動する。
    /// [`ShowPopupMenu`](Self::ShowPopupMenu) と別のバリアントなのはそのため——あちらは
    /// 種別だけを運び、中身は開く側がその場で組み直す。
    ShowOpenWithMenu(crate::presentation::windows::window_state::open_with_menu::OpenWithRequest),
    /// パターンマークの名前付きプリセットを選ぶポップアップを開く（#1487）。
    ///
    /// [`ShowOpenWithMenu`](Self::ShowOpenWithMenu) と同じ理由で候補を値で運ぶ（受信側で設定を
    /// 引き直すと、開いている隙に設定が変わったときに選んだのと違うパターンでマークが走る）。
    /// 投函を挟むのは、起動元（`FileOpsHandler`）が `&mut WindowState` を握ったまま呼ばれる
    /// ため（#1725）。
    ShowMarkPresetMenu(
        crate::presentation::windows::window_state::mark_preset_menu::MarkPresetRequest,
    ),
    /// パンくずのセグメントがクリックされた（#676）。`segment_index` は
    /// `BreadcrumbBarOperation::segment_target` へ渡して移動先を引く。
    BreadcrumbSegmentClicked {
        segment_index: usize,
    },
    /// パンくずの空白部がクリックされた（#676）。編集モード（COMBOBOX）へ切り替える。
    BreadcrumbEditRequested,
    /// 移動先・宛先ダイアログの入力欄からの、サブフォルダー補完の列挙要求と取り消し（#2317）。
    ///
    /// ダイアログはモーダル中（開く側は借用ゼロの区間 2）で、主窓の状態を持たない。FS の解決と
    /// 列挙の投入はアドレスバーの補完（#1377）と同じ関数で主窓が行い、結果は
    /// [`WM_NF_PATH_COMPLETION_LISTING`] でダイアログへ転送する。同期送信（[`send_app_message`]）で
    /// 届く。
    DialogPathCompletion(DialogPathCompletionRequest),
    /// カスケード宛先メニュー（#1359）のサブメニュー `key` の子フォルダーを列挙する要求。
    ///
    /// 投函するのはポップアップの受け箱（`cascade_dest_menu::CascadeInbox`）で、ポップアップの
    /// モーダルループが主窓へ配る。主窓は FS を解決して列挙を投入し、完了を受け箱へ入れる。
    CascadeDestListing {
        key: usize,
    },
    /// パンくずのシェブロン（または「…」）が押された（#825）。その階層の子フォルダーを
    /// フライアウトで出す。
    ///
    /// `segment_index` が `Some(i)` ならセグメント `i` 直後のシェブロン（`i` 配下の子を出す。
    /// 末尾なら現在フォルダーの子、その 1 つ前なら現在フォルダーの兄弟）、`None` なら幅不足で
    /// 畳まれた祖先の「…」。`(x, y)` はメニューを出す画面座標。
    ///
    /// 子一覧の取得は FS への I/O を伴うため親側が非同期ジョブへ投げる（バーは押された場所だけ
    /// 知らせる）。メニューの構築に i18n・アイコン・FS 解決が要るのも `ShowCommandOverflow` と
    /// 同じ理由。
    BreadcrumbFlyoutRequested {
        segment_index: Option<usize>,
        x: i32,
        y: i32,
    },
    /// パンくずのセグメントが**右クリック**された（#1714）。そのセグメントが指すフォルダーを
    /// 対象にしたコンテキストメニュー（新しいタブ / もう一方のペイン）を出す。
    ///
    /// `segment_index` は `BreadcrumbBarOperation::segment_target` へ渡して対象を引く
    /// （`BreadcrumbSegmentClicked` と同じ引き方）。`(x, y)` はクリック位置の画面座標で、
    /// メニューはそこから開く。
    ///
    /// `BreadcrumbFlyoutRequested` と同じく**投函**する。`TrackPopupMenu` は閉じるまで戻らない
    /// モーダルループなので、同期送信するとバーの `wnd_proc` の内側で開くことになる。
    BreadcrumbContextMenuRequested {
        segment_index: usize,
        x: i32,
        y: i32,
    },

    /// フォルダーバー（#1431）のボタンが押された。登録 `index` を開く（`new_tab` なら新しい
    /// タブ）。`generation` は index を数えたときの登録フォルダーの世代で、食い違えば捨てる
    /// （`FolderBarController::resolve`）。バーの `wnd_proc` の外で動かすため**投函**する。
    FolderBarActivated {
        index: usize,
        generation: u64,
        new_tab: bool,
    },
    /// フォルダーバーのボタンが右クリックされた（#1431）。`(x, y)` は画面座標。投函する
    /// （`BreadcrumbContextMenuRequested` と同じ理由）。
    FolderBarContextMenuRequested {
        index: usize,
        generation: u64,
        x: i32,
        y: i32,
    },
    /// フォルダーバーの「»」が押された（#1431）。入りきらなかった登録フォルダーの一覧を
    /// `(x, y)`（画面座標）から開く。投函する。
    FolderBarOverflowRequested {
        generation: u64,
        x: i32,
        y: i32,
    },
    /// 登録フォルダーの一覧が変わった（#1431）。変更した側が全窓へ broadcast し、各窓は
    /// フォルダーバーを世代で照合して張り替える（`FolderBarController::sync`）。
    RegisteredFoldersChanged,

    /// 新しいリリースが見つかった（#803）。起動時の更新チェックを行った背景スレッドが
    /// `post_app_message` で載せる。UI 側はクリックでリリースページを開くトーストを出す。
    UpdateAvailable(crate::domain::update_check::ReleaseInfo),

    /// リモート編集（#1458）の一時コピーが保存された。監視スレッドが内容のハッシュを取って
    /// 投函する（大きなファイルのハッシュを UI スレッドで取らない）。
    RemoteEditSaved {
        id: crate::presentation::windows::window_state::remote_edit_controller::RemoteEditId,
        hash: crate::application::remote_edit::ContentHash,
    },
    /// リモート編集（#1458）のエディターのプロセスが終わった。`hash` は終了時点の一時コピーの
    /// 内容（読めなければ `None`）——終了の直前の保存は、まとめ待ちのある保存の通知より先に
    /// 届きうるので、終了の側でも内容を運ぶ。
    RemoteEditProcessExited {
        id: crate::presentation::windows::window_state::remote_edit_controller::RemoteEditId,
        hash: Option<crate::application::remote_edit::ContentHash>,
    },

    /// 実体が見つからないタグ付与の走査が終わった（#1319）。中身は**落としてよいキー**。
    ///
    /// 走査（`FileSystem::exists`）を背景スレッドへ出すのは、到達できない NAS で 1 件が数十秒
    /// ブロックしうるため（#881 / #1192）。UI スレッドで回すと、掃除を選んだだけでウィンドウが
    /// 固まる。件数を出して確認するのは受け取ってから。
    TagSweepFinished(Vec<String>),

    /// 設定ファイルを読めず、設定**全体**が既定へ落ちた（#1290）。`main` が起動時の
    /// 読み込み結果から載せる（トーストを出す `ToastManager` はウィンドウ生成時に
    /// 初期化済みなので、`ApplyTheme` と同じくメッセージループ開始前に積んでよい）。
    ///
    /// `backup_dir` は退避した `config.toml.invalid` を置いたフォルダー。クリックで開く先に
    /// 使う。退避できなかったときは `None`（クリックは閉じるだけになる）。
    ConfigLoadFailed {
        failure: crate::domain::config::ConfigLoadFailure,
        backup_dir: Option<String>,
    },

    /// 起動時の常駐運用の反映（`resident::apply`、#1441）で反映できなかった項目。
    /// `main` がメッセージループ開始前に積む（`ConfigLoadFailed` と同じ流儀）。設定変更時の
    /// 失敗は `on_settings_changed` が同じ関数でトーストにするので、この変種は起動時専用。
    ResidentApplyFailed(Vec<crate::presentation::windows::resident::ApplyFailure>),

    /// 主窓が画面へ戻った（#2200 / #2206）。`ToastManager` が画面に無い間に保留した通知を
    /// 出す合図。
    ///
    /// 主窓の `WM_SHOWWINDOW(wParam != 0)`（非表示からの復帰）と
    /// `WM_SIZE(SIZE_RESTORED | SIZE_MAXIMIZED)`（最小化からの復帰。`WS_VISIBLE` が変わらない
    /// ので `WM_SHOWWINDOW` は来ない）の 2 か所から**投函**する。受ける腕は 1 つ。
    /// `WM_SHOWWINDOW` が投函するのは、`ShowWindow` の中で同期に届き、その `ShowWindow` を呼ぶ
    /// `resident::bring_to_front` の呼び手（IPC の 4 腕）が `&mut WindowState` を握っている
    /// ので、そこで `state_ptr` から借り直すと借用が重なる（#1940 の族）ため。`WM_SIZE` の腕は
    /// 既に `&mut *state_ptr` を作っている（#1896）ので、そちらは受け口を揃えるための投函。
    ToastsFlushRequested,

    /// 主窓をトレイへ格納する要求（#2192）。グローバルホットキーを主窓が前面のときに押した
    /// （`resident::on_hotkey` → `hide_all`）。
    ///
    /// **投函**するのは、ホスト窓（`resident::host`）の wnd_proc が主窓の `WindowState` を持たず、
    /// `WM_HOTKEY` がポップアップメニューのモーダルループ中に届くこともあるため——同期に主窓へ
    /// 送ると、そのループを回している腕が握る `&mut WindowState` と重なる（#1940 の族。
    /// `resident::quit_all` が `WM_CLOSE` を投函するのと同じ理由）。
    ///
    /// 受け側は `CloseDisposition::current()` を**引き直してから** `hide_to_tray` を呼び、
    /// `Hide` でなければ何もしない。投函から配達の間にアイコンが消えていた（`TaskbarCreated` で
    /// 出し直せなかった等）ときに隠すと、戻す手段の無い窓を作る。`WM_CLOSE` の投函で代用しないのは、
    /// 同じ隙で `Destroy` へ倒れると**全窓が壊れてプロセスが終わる**から。
    HideToTrayRequested,

    /// ジョブ一覧（#2019）を開く。
    ///
    /// 一覧は**モードレス**（`job_list_dialog` のモジュールコメント）なので開くだけなら
    /// 借用は重ならないが、**投函するのは開く経路をここ 1 本に揃えるため**。
    /// `dispatch_commands!` の腕は `&mut WindowState` を握ったままなので、そこから直に開くと
    /// 「窓を作る副作用」が借用の中へ入り、後から何かを足したときに #1940 の族へ戻る。
    ShowJobList,
    /// ジョブ一覧の行を組み直して押し込む（#2019）。
    ///
    /// 投函するのは**一覧の窓自身**（`WM_TIMER`）で、UI スレッドの中で閉じている。
    /// `Queued → Running` の遷移はワーカースレッドで起きて UI へ通知されないため、
    /// 一覧が開いている間だけ一定間隔で自分から取りに来る形にしてある。
    RefreshJobList,

    // --- 単発 ---
    SyncTree,
    ApplyTheme,
    /// 起動直後にタスクバーのジャンプリストを 1 度公開する（#799）。
    ///
    /// 前回終了時の履歴とピン一覧は `WindowState::new` で復元済みなので、最初のナビゲーション
    /// を待たずに載せられる。ウィンドウ生成中（`WM_CREATE`）ではなくメッセージループ開始後に
    /// 処理させるため、`ApplyTheme` と同じくキューへ積む。
    PublishJumpList,
    /// プレビューの IPreviewHandler の生成が決着した（表示・失敗・応答なし、#1363）。
    ///
    /// 生成はワーカースレッドで進み、`set_content` は待たずに「読み込み中」で戻るので、
    /// `handle_preview_ready` の時点ではまだ何も映っていない。実際の内容が映ったこの時点から
    /// スライドショーの間隔を数え直す。投函するのはプレビューホスト（`WindowState` を持たない）。
    PreviewHandlerSettled,
    /// 詳細ペイン（サイドペインのタブ帯・詳細タブ）での操作（#1507）。投函するのはプレビュー
    /// ホスト（`WindowState` を持たない）で、実処理はメインウィンドウが `PreviewController` で行う。
    InfoPaneAction(InfoPaneAction),
    /// フローティングプレビューウィンドウ（#1443）からの知らせ。投函するのは別窓
    /// （`WindowState` を持たない）で、実処理は主窓が `PreviewController` で行う。
    PreviewWindow(PreviewWindowEvent),
    SettingsChanged,
    /// マウスジェスチャ・ダブルクリックから、`[keybindings]` 系で名指しされたユーザー定義コマンド
    /// を実行する（#1344 / #1409）。
    ///
    /// 名指し帯の id（slot）ではなく**投函した時点で解決したエイリアス**を運ぶ。ジェスチャは実行を
    /// 投函で後回しにするので、id で運ぶと受け取るまでの間に別の窓で設定の OK が表を作り直したとき、
    /// 同じ slot が別のエイリアスを指して**別の外部プロセスが起動する**（PR#2370 レビュー P2）。
    RunUserCommandAlias {
        alias: String,
    },
    /// 内蔵コマンドの列（#1536）を見直す。今のステップが落ち着いていれば次へ進め、
    /// まだなら何もしない。
    ///
    /// 次のステップを**その場で呼ばずに投函する**のは、落ち着いたと分かる地点（ジョブの
    /// 完了処理・モーダルの配送の出口）がどれも別の処理の途中だから。そこで次のコマンドを
    /// 走らせると、完了処理の残り（再列挙の投入など）より先に次のステップが動く。
    /// 判定と実行は [`CommandSequenceController`] が持つ。
    ///
    /// [`CommandSequenceController`]: crate::presentation::windows::window_state::CommandSequenceController
    AdvanceCommandSequence,
    /// 全窓のジョブが落ち着いたので、完了時アクション（#1460）の予約を見直す。
    ///
    /// 落ち着いたと分かる地点（完了処理・列の終わり）はどれも別の処理の途中なので、そこでは
    /// 判定せずに投函する。配送先でもう一度確かめ、予約があり全窓が落ち着いていれば
    /// カウントダウンの窓を開く。判定は [`finish_action`] が持つ。
    ///
    /// [`finish_action`]: crate::presentation::windows::finish_action
    CheckFinishAction,
    /// 注意喚起（#2669）。設定に従ってタスクバーを点滅させ、最小化から戻す。投函元は
    /// 窓が落ち着いた遷移（UI スレッド）とジョブの入力待ち（ワーカースレッド）。判定と適用は
    /// [`attention`] が持つ。
    ///
    /// [`attention`]: crate::presentation::windows::attention
    RequestAttention(crate::presentation::windows::attention::AttentionReason),
    /// 完了時アクション（#1460）について知らせる（実行の失敗・予約の取り消し）。本文を
    /// トーストで出す。
    FinishActionNotice {
        message: String,
    },
    /// 設定一式を外から読み込んだ（#1504）。
    ///
    /// [`SettingsChanged`](Self::SettingsChanged) と違い、**設定ファイルが丸ごと別物へ
    /// 差し替わっている**。`LayoutController::save_config` がメモリ側の値で書き戻す履歴・
    /// 登録フォルダー・ピン留め・タグを読み直してから、`SettingsChanged` と同じ反映処理を
    /// 通す（読み直さないと、次の保存で読み込んだ内容が元へ戻る）。
    SettingsImported,
    /// タブの色分け・カスタム名（#1437）が別の窓で変わった。
    ///
    /// 装飾（`TabDecorationManager`）は `SharedServices` の 1 つを全窓で共有するので、変えた窓
    /// 以外にも同じ場所を開いたタブがありうる。受けた窓は `keys`（正規 URL）に一致するタブ
    /// だけを作り直す（`tab_ops::apply_decorations_here`）。`text_changed` が偽なら色だけ。
    TabDecorationsChanged {
        keys: Vec<String>,
        text_changed: bool,
    },
    AuthDialogClosed,

    /// migemo 辞書の読み込みが終わった（#864）。読み込みスレッドが `post_app_message` で載せる。
    ///
    /// 検索中なら、その場でクエリを migemo で評価し直してジャンプする。読み込みは数百 ms
    /// （ネットワーク上の辞書ならそれ以上）かかることがあり、その間に打ち終えた利用者は
    /// 何もせず待っている——ここで拾わないと、次にキーを押すまで結果が出ない。
    MigemoDictionaryLoaded,

    /// 外部アプリ / コマンドライン / 二重起動からの要求（#487）。IPC 受信スレッド（背景）が
    /// `post_app_message` で載せるほか、第 1 インスタンス自身の起動引数もこの経路で処理する。
    IpcCommand(crate::infrastructure::single_instance::IpcCommand),

    /// 新しいトップレベルウィンドウを建てる（#798）。「新しいウィンドウ」コマンドと IPC の
    /// `--new-window` が投函する。**投函で受けるのは借用のため**——`CreateWindowExW` は新しい
    /// 窓の `WM_CREATE` の中でフォーカスを動かし、元の窓の子コントロールへ `WM_KILLFOCUS` →
    /// `WM_NOTIFY` が同期で届く。`&mut WindowState` を握ったコマンドハンドラーから直に
    /// 建てると、その配送で作られる `&mut WindowState` と重なる（`popup_host` と同じ族）。
    /// 受信側は共有サービス群の `Arc` を値で取り出して借用を閉じてから建てる。
    OpenWindow(crate::presentation::windows::window_state::WindowOpen),
}

impl AppMessage {
    /// 配送先がモーダルループ（ダイアログ・ポップアップメニュー・`MessageBoxW`）を回すか（#1536）。
    ///
    /// 内蔵コマンドの列は、ステップが投函したこれらが**閉じるまで**次へ進まない
    /// （[`CommandSequenceController`]）。閉じたことを返す手段は配送先に無いので、投函と配送の
    /// 数を突き合わせて測る。
    ///
    /// **網羅 `match` にしてある。** バリアントを足したときに、ここで「開くか」を決めないと
    /// コンパイルが通らない——`_ => false` にすると、新しいダイアログを開くバリアントが黙って
    /// 「開かない」側へ落ち、列がダイアログの返事を待たずに次のステップ（削除など）へ進む。
    ///
    /// [`CommandSequenceController`]: crate::presentation::windows::window_state::CommandSequenceController
    pub fn opens_modal_loop(&self) -> bool {
        match self {
            AppMessage::ShowMountLetterMenu { .. }
            | AppMessage::ShowCommandOverflow { .. }
            | AppMessage::ShowPopupMenu { .. }
            | AppMessage::ShowModalDialog { .. }
            | AppMessage::NotifyUser { .. }
            | AppMessage::ShowOpenWithMenu { .. }
            | AppMessage::ShowMarkPresetMenu { .. }
            | AppMessage::BreadcrumbFlyoutRequested { .. }
            | AppMessage::BreadcrumbContextMenuRequested { .. }
            | AppMessage::FolderBarContextMenuRequested { .. }
            | AppMessage::FolderBarOverflowRequested { .. } => true,
            AppMessage::FileOpComplete { .. }
            | AppMessage::FileOpProgress { .. }
            | AppMessage::FileOpCancel { .. }
            | AppMessage::ListDirComplete { .. }
            | AppMessage::ListDirPartial { .. }
            | AppMessage::RoleResolved { .. }
            | AppMessage::SortDone { .. }
            | AppMessage::MetadataScanned { .. }
            | AppMessage::PreviewReady { .. }
            | AppMessage::InfoMetadataReady { .. }
            | AppMessage::ShortcutResolved { .. }
            | AppMessage::DuplicateNameResolved { .. }
            | AppMessage::FolderSizeUpdate { .. }
            | AppMessage::FolderSizeCacheChecked { .. }
            | AppMessage::FolderSizeCacheDiscarded { .. }
            | AppMessage::TreeExpandComplete { .. }
            | AppMessage::VirtualMoveDelete { .. }
            | AppMessage::VirtualEntriesFailed
            | AppMessage::OverlayStatesScanned { .. }
            | AppMessage::DiskSpaceProbed { .. }
            | AppMessage::HomeContentLoaded { .. }
            | AppMessage::FolderExistenceProbed { .. }
            | AppMessage::FsChanged { .. }
            | AppMessage::TreeFsChanged
            | AppMessage::ReapplyWatchPolicy { .. }
            | AppMessage::EjectDriveRequested { .. }
            | AppMessage::MountFolderRequested { .. }
            | AppMessage::UnmountDriveRequested { .. }
            | AppMessage::DisconnectNetworkDriveRequested { .. }
            | AppMessage::NetworkDriveDisconnectFinished { .. }
            | AppMessage::DrivesChanged
            | AppMessage::DriveUnmounted { .. }
            | AppMessage::DriveEjectFinished { .. }
            | AppMessage::FsEventsStatted { .. }
            | AppMessage::SearchEventsRematched { .. }
            | AppMessage::TreeFsEventsStatted { .. }
            | AppMessage::LoginSuccess { .. }
            | AppMessage::LoginError { .. }
            | AppMessage::TokenRefreshed { .. }
            | AppMessage::TokenRefreshFailed { .. }
            | AppMessage::KeyEvent { .. }
            | AppMessage::CloseTab { .. }
            | AppMessage::TabSelected { .. }
            | AppMessage::TabMenuCommand { .. }
            | AppMessage::NewTab { .. }
            | AppMessage::ReopenClosedTab { .. }
            | AppMessage::TabDragHoverSwitch { .. }
            | AppMessage::TabReordered { .. }
            | AppMessage::TabDroppedOnPane { .. }
            // タブのドラッグ中の目印とドロップ（#1497）。メニューもダイアログも開かない。
            | AppMessage::TabSplitHover { .. }
            | AppMessage::TabDroppedToSplit { .. }
            | AppMessage::BreadcrumbSegmentClicked { .. }
            | AppMessage::BreadcrumbEditRequested
            // フォルダーバー（#1431）の移動と一覧の張り替え。メニューは開かない。
            | AppMessage::FolderBarActivated { .. }
            | AppMessage::RegisteredFoldersChanged
            | AppMessage::DialogPathCompletion { .. }
            | AppMessage::CascadeDestListing { .. }
            | AppMessage::UpdateAvailable { .. }
            | AppMessage::RemoteEditSaved { .. }
            | AppMessage::RemoteEditProcessExited { .. }
            | AppMessage::TagSweepFinished { .. }
            | AppMessage::ConfigLoadFailed { .. }
            | AppMessage::ResidentApplyFailed { .. }
            | AppMessage::ToastsFlushRequested
            | AppMessage::HideToTrayRequested
            // ジョブ一覧はモードレスの窓（開いたまま他の操作ができる）。
            | AppMessage::ShowJobList
            | AppMessage::RefreshJobList
            | AppMessage::SyncTree
            | AppMessage::ApplyTheme
            | AppMessage::PublishJumpList
            | AppMessage::PreviewHandlerSettled
            | AppMessage::InfoPaneAction { .. }
            | AppMessage::PreviewWindow(_)
            | AppMessage::SettingsChanged
            | AppMessage::RunUserCommandAlias { .. }
            | AppMessage::AdvanceCommandSequence
            // カウントダウンはモードレスの窓（#1460）。
            | AppMessage::CheckFinishAction
            // 点滅と最小化からの復帰だけで、窓は開かない（#2669）。
            | AppMessage::RequestAttention(_)
            | AppMessage::FinishActionNotice { .. }
            | AppMessage::SettingsImported
            | AppMessage::TabDecorationsChanged { .. }
            | AppMessage::AuthDialogClosed
            | AppMessage::MigemoDictionaryLoaded
            | AppMessage::IpcCommand { .. }
            | AppMessage::OpenWindow { .. } => false,
        }
    }
}

/// [`ModalDialogKind::CloudLoginConfirm`] が運ぶ要求（#1957）。
///
/// ツリー展開・アドレスバー・履歴・コマンドの 4 経路に散っていた「未認証 → 確認 → 印を
/// 立てて `run_login`」の写しを 1 つの形へ寄せてある。**違うのは印だけ**なので、それを
/// [`PendingAfterLogin`] で運び、確認と認証の起こし方は配送先の 1 か所に置く。
pub struct CloudLoginRequest {
    /// `AuthService` を引く鍵。投函前に引いた `Arc` を運ばない——モーダル中も `AppMessage` は
    /// 配送されるので、閉じるまでに差し替わりうる。
    pub auth_service: ServiceType,
    /// [`AuthenticationOrchestrator::run_login`] へ渡す種別（＝結果通知の宛先）。
    ///
    /// [`auth_service`](Self::auth_service) と**別に持つ**。OneDrive Business は
    /// `AuthService` を `OneDriveBusiness` の鍵で引きつつ、認証そのものは SharePoint として
    /// 走らせる（`AppMessage::LoginSuccess(OneDriveBusiness)` は来ない、という
    /// `app_messages.rs` 側の前提と対になっている）。
    ///
    /// [`AuthenticationOrchestrator::run_login`]: crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator::run_login
    pub login_service: ServiceType,
    /// 確認ダイアログの本文に出す名前。表示の単一ソース（`service_display_label`）か、
    /// 経路が持っている固有名（"OneDrive Personal" など）。
    pub label: String,
    /// 認証ダイアログのログ名。`AuthenticationOrchestrator::run_login` が `'static` を要求する。
    ///
    /// [`service`](Self::service) から導けない——OneDrive Business は `ServiceType::SharePoint`
    /// で認証しつつログ名は "SharePoint/OneDrive Business" になる、というように**経路が決める**。
    pub log_name: &'static str,
    /// 承諾されたときに立てる印。
    pub pending: PendingAfterLogin,
}

/// ログインを承諾したときに立てる印（#1957）。
///
/// どれも「認証が通ったら続きをやる」ための予約で、立てる先は `tree_view_state`。認証は
/// 別スレッドで走るので、続きは `AppMessage::LoginSuccess` を受けてから走る。
pub enum PendingAfterLogin {
    /// 何も立てない（ツリーのダミー子をそのまま残し、再展開で読み込む経路）。
    None,
    /// SharePoint のルートを認証後に展開し直す。
    SharepointRootExpand,
    /// 認証後に OneDrive の該当ルートへ移動する。
    OneDrive(crate::presentation::windows::window_state::tree_view_state::OneDrivePending),
    /// 認証後に指定のパスへ移動する（ID ベースのクラウドを直接開いた経路）。
    CloudNav(crate::domain::virtual_path::VirtualPath),
}

/// [`AppMessage::NotifyUser`] が運ぶ通知（#1957）。
///
/// **文言は投函する側で解決済みにする。** `AppError` は `io::Error` を含むので `Clone` でも
/// `Send` でもないが、`ErrorPresenter::localize` も `AppError::severity` も `WindowState` を
/// 要らないので、借用を閉じる前にここまで落とせる。受信側で引き直さないのは
/// [`ModalDialogKind::DuplicateName`] などと同じ作法——出すと決めた時点の中身をそのまま運ぶ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserNotification {
    pub title: String,
    pub message: String,
    /// `ErrorPresenter::notify_parts` と同じ経路選択に使う深刻度。
    ///
    /// `None` は**常にモーダル**（`DialogHelper::show_error_message` を直に呼んでいた口）。
    /// `AppError` を持たない通知はトーストで済ませてよいかの判断材料が無いので、出し方を
    /// 変えずに投函だけを挟む。
    pub severity: Option<crate::domain::error::ErrorSeverity>,
}

/// [`AppMessage::InfoPaneAction`] が運ぶ操作（#1507）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfoPaneAction {
    /// タブ帯のタブがクリックされた。
    SelectTab(crate::domain::config::SidePaneTab),
    /// 詳細タブのタグのチップ本体がクリックされた（そのタグの集約 `tag://{id}` へ移動）。
    OpenTag(crate::domain::tag::TagId),
    /// チップの「×」がクリックされた（詳細タブの対象から手動付与を外す）。
    RemoveTag(crate::domain::tag::TagId),
    /// 「＋」がクリックされた。ポップアップの左上に使うスクリーン座標（「＋」の左下）。
    AddTag { screen_x: i32, screen_y: i32 },
}

/// [`AppMessage::PreviewWindow`] が運ぶ知らせ（#1443）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewWindowEvent {
    /// `×` が押された。**トグルではなく「閉じる」**なので、2 通届いても開き直さない。
    Close,
    /// 別窓が別の DPI のモニターへ移った。ホストのフォント・余白を別窓の DPI で組み直す。
    DpiChanged,
    /// 主窓が表示された（起動・トレイからの復帰）。投函するのは主窓の `WM_SHOWWINDOW`。
    /// 主窓が見えない間は別窓を開かずに待っているので、ここで開く／出し直す。
    OwnerShown,
}

/// [`AppMessage::TabMenuCommand`] が運ぶ操作（#1734）。基準タブは同メッセージが別に運ぶ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabMenuAction {
    /// そのタブと同じ場所を新しいタブで開く（[`tab_ops::duplicate_tab`]）。
    ///
    /// [`tab_ops::duplicate_tab`]: crate::presentation::keyboard::tab_ops::duplicate_tab
    Duplicate,
    /// そのタブを基準に、範囲でまとめて閉じる（[`tab_ops::close_tabs_in_range`]）。
    ///
    /// [`tab_ops::close_tabs_in_range`]: crate::presentation::keyboard::tab_ops::close_tabs_in_range
    Close(crate::presentation::keyboard::tab_ops::CloseRange),
    /// そのタブのロックをトグルする（[`tab_ops::toggle_tab_lock`]、#1395）。
    ///
    /// [`tab_ops::toggle_tab_lock`]: crate::presentation::keyboard::tab_ops::toggle_tab_lock
    ToggleLock,
    /// そのタブをもう一方のペインへ移動／複製する（[`tab_ops::transfer_tab`]、#1417）。
    ///
    /// [`tab_ops::transfer_tab`]: crate::presentation::keyboard::tab_ops::transfer_tab
    Transfer(crate::presentation::keyboard::tab_ops::TransferMode),
    /// そのタブのカスタム名を変更する（#1437）。ダイアログはここで直接開かず、押した時点の
    /// パスを [`ModalDialogKind::TabRename`] へ積んで投函する（#1940）。
    Rename,
    /// そのタブの色帯を変更する（[`tab_ops::set_tab_color`]、#1437）。`None` は解除。
    ///
    /// [`tab_ops::set_tab_color`]: crate::presentation::keyboard::tab_ops::set_tab_color
    SetColor(Option<crate::domain::tag::TagColor>),
}

/// [`AppMessage::ShowPopupMenu`] で開けるポップアップ（#1725）。
///
/// どれも「押した時点の状態でメニューを組み、閉じた後に実行する」形で、コマンド id からは
/// 対象が決まらない（選択・プレビューの中身・設定を見て決める）。だから `WM_COMMAND` の
/// ディスパッチ表へは残したまま、開く場所だけを借用の外へ出している。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupMenuKind {
    /// プレビュー中のテキストの文字コード指定（#1361）。
    PreviewEncoding,
    /// プレビュー本文の右クリックメニュー（#2002）。「本文をすべて読み込む」と、
    /// 従来からの [`Self::PreviewEncoding`] をサブメニューとして提げたもの。
    ///
    /// **`PreviewEncoding` を置き換えるのではなく別の入口にしてある。** あちらはコマンド
    /// （`preview-encoding`）やメニューバーからも開かれ、そこから開くときに「本文をすべて
    /// 読み込む」が同居しているのは筋が通らない。
    PreviewContext,
    /// 書庫のファイル名エンコーディング指定（#1502）。
    ArchiveEncoding,
    /// ユーザー定義外部コマンドのランチャー（#867）。
    UserCommandLauncher,
    /// タグのクイック付与（#1410）。数字キー付きのタグ一覧。
    TagQuickAssign,
    /// ナビゲーション履歴の一覧（#1389）。
    NavHistory,
    /// クリップボード履歴の一覧（#1433）。選ぶとその世代を載せ直してカレントへ貼り付ける。
    ClipboardHistory,
    /// 即時フィルターのプリセット（#1356）。組み込みの固定候補なので値で運ぶものは無い
    /// （日付は開いた時点で解決する）。
    FilterPreset,
    /// 並べ替えの基準と昇降（#1480）。
    Sort,
    /// グループ表示の基準（#2570）。
    Group,
    /// 保存したフィルター（#1451）だけを出すポップアップ。呼び出し元ごとの用途を運ぶ。
    SavedFilter(crate::presentation::windows::window_state::saved_filter_menu::SavedFilterPurpose),
    /// 保存したタブセット（#1396）だけを出すポップアップ。呼び出し元ごとの用途を運ぶ。
    TabSet(crate::presentation::windows::window_state::tab_set_menu::TabSetPurpose),
}

/// [`AppMessage::DialogPathCompletion`] の中身（#2317）。
pub enum DialogPathCompletionRequest {
    /// `parent_text`（ダイアログで打たれたままの親の綴り）の子フォルダーを列挙する。取得中の
    /// 列挙があれば取り消してから投げる（モーダルは同時に 1 枚なので控えは 1 本）。
    ///
    /// `location_aliases` は親がフォルダーエイリアス（`/名前\`・`~\`、#1461）なら展開して列挙するか。
    /// 確定でエイリアスを展開する入口（移動先・宛先ダイアログ、#2706）だけが真で送る。
    Start {
        dialog: HWND,
        parent_text: String,
        location_aliases: bool,
    },
    /// `dialog` の取得中の列挙を取り消す（入力が補完の対象外になった・ダイアログを閉じる）。
    /// 別のダイアログの控えには触らない。
    Cancel { dialog: HWND },
}

/// 主窓 → ダイアログ: サブフォルダー補完の列挙結果（#2317）。
///
/// `SendMessageW` の同期送信で、`LPARAM` は送信側のスタックにある [`DialogPathListing`] への
/// ポインタ（所有権は移らない。受け側は送信中に読み終える）。同期なので、ダイアログが先に
/// 閉じていれば送信が失敗するだけで何も残らない——投函にすると、閉じた窓宛ての載せ物が
/// 回収されずに漏れる。
///
/// 値は受け側のダイアログのクラス内でだけ意味を持つ（`WM_APP` 帯は窓ごとの名前空間）。
pub const WM_NF_PATH_COMPLETION_LISTING: u32 = WM_APP + 0x2317;

/// [`WM_NF_PATH_COMPLETION_LISTING`] の載せ物。
pub struct DialogPathListing {
    /// 列挙した親の綴り。ダイアログは今の入力の親と照合し、違えば捨てる。
    pub parent_text: String,
    /// 子フォルダー名（`.` / `..` は除去済み。失敗は空）。
    pub names: Vec<String>,
}

/// [`AppMessage::ShowModalDialog`] で開けるモーダルダイアログ（#1940）。
///
/// **`WindowState` から取り直せるものはここに載せない。** 載せるのは「押した時点で決まった
/// 対象」だけ——選択やツリーのノードは開くまでに変わりうるので、値で連れていかないと別の
/// ものへ効いてしまう。逆に一覧の中身（通知履歴・登録済みサイト）は開くときの最新でよい
/// （[`AppMessage::ShowNotificationHistory`] 時代からの判断。`ShowOpenWithMenu` が候補を
/// 活性化の瞬間に確定させるのとはそこが逆）。
///
/// [`AppMessage::ShowNotificationHistory`]: AppMessage::ShowModalDialog
pub enum ModalDialogKind {
    /// 設定（#670 ほか）。
    Settings,
    /// キーボードショートカット一覧（#906）。
    ShortcutHelp,
    /// バージョン情報（#1183）。
    About,
    /// 通知履歴の一覧（#1411）。
    NotificationHistory,
    /// 操作ログ（#1449）。**記録は読み終えたものを値で運ぶ。** 読むのは書き込みスレッドで
    /// （`OperationLogWriter::snapshot_with`）、読み終えたらこの種別で投函する——UI スレッドで
    /// 読むと、exe が SMB 上にあるとき・保持件数が大きいときに主窓が止まる（セルフレビュー）。
    OperationLog {
        entries: Vec<crate::application::operation_log::OperationLogEntry>,
    },
    /// 取り消し履歴の一覧（#1463）。中身は開くときの最新でよい——確定時に id で引き直して
    /// 判定し直すので、値で運ばない。
    UndoHistory,
    /// 仮想ごみ箱の復元画面（#2714）。中身は開くときに退避フォルダーから読む——押した時点の
    /// 写しを運ぶ理由が無い（退避フォルダーは画面の外では変わらない）。
    VirtualTrash,
    /// ファイルタイプサマリー（#1467）。
    ///
    /// **集計は投函する側で済ませて値で運ぶ。** 押した時点の一覧・選択が対象という約束で、
    /// 配送されるまでの間に列挙の完了（`ListingComplete`）が挟まってモデルが入れ替わっても、
    /// 出す数字は押したときのものになる（`ApplyViewPropsConfirm` と同じ作法）。
    ///
    /// `selected` は選択項目だけの集計で、数えられる選択が無ければ `None`
    /// （ダイアログの「選択項目のみ」が無効になる）。
    FileTypeSummary {
        all: Box<crate::application::file_type_summary::FileTypeSummary>,
        selected: Option<Box<crate::application::file_type_summary::FileTypeSummary>>,
    },
    /// OS 標準の「ネットワーク ドライブの割り当て」ダイアログ（#1378）。
    ///
    /// `prefill` はカレントが UNC のときの共有名（`\\srv\share`）。ダイアログは OS が出す
    /// モーダルなので投函して開く（`&mut WindowState` を握ったまま開かない）。
    MapNetworkDrive {
        prefill: Option<String>,
    },
    /// ネットワークドライブの強制切断の確認（#1378）。開いているファイルがあって通常の切断が
    /// 拒否されたあとに出す。承諾なら `force = true` で切断を要求し直す。
    ///
    /// 対象（文字と共有名）は拒否された時点で確定させて運ぶ。
    ConfirmForceDisconnect {
        letter: char,
        remote: String,
    },
    /// 設定一式の書き出し / 読み込み（#1504, 投函は #1957）。
    ///
    /// `IFileDialog::Show` も OS の中で投函済みの `AppMessage` を配送するので、
    /// `dispatch_commands!` の腕から直に開くと借用が重なる。**すぐ上の
    /// [`Settings`](Self::Settings) は #1940 で投函へ倒したのに、この 2 つだけ残っていた**。
    SettingsExport,
    SettingsImport,
    /// 終了確認（アドレスバー / 一覧の `Esc`, 投函は #1957）。
    ///
    /// `restore_focus_to_address_bar` は「いいえ」のときにアドレスバーへフォーカスを戻すか
    /// ——`Esc` を押した場所で決まるので、投函の時点で確定させる。
    ExitConfirm {
        restore_focus_to_address_bar: bool,
    },
    /// 表示設定のサブツリー適用の確認（#485, 投函は #1957）。
    ///
    /// **対象は押した時点で確定させる**（`DuplicateName` と同じ作法）。モーダル中も
    /// ナビゲーションは配送されるので、閉じた後にカレントを引き直すと別のフォルダーへ適用される。
    ApplyViewPropsConfirm {
        current: crate::domain::virtual_path::VirtualPath,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    },
    /// ブロックの解除（`Zone.Identifier` の一括削除, #1373）の確認。選択にフォルダーが
    /// 含まれるときだけ投函される（配下を再帰する旨を訊く。ファイルだけなら無確認で投入）。
    ///
    /// **対象は押した時点で確定させる**（`ApplyViewPropsConfirm` と同じ作法）。モーダル中も
    /// 一覧の再列挙は配送されるので、閉じた後に選択を引き直すと別の項目を解除する。
    UnblockConfirm {
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        items: Vec<crate::domain::FileItem>,
    },
    /// 複数件をまとめて編集で開くときの確認（#1371 の受け皿, 投函は #1957）。
    ///
    /// 起動の計画は押した時点で確定済み。配送先は訊いて起動するだけで `WindowState` を要らない。
    BulkEditConfirm {
        plan: Box<crate::presentation::windows::window_state::file_execute_controller::EditPlan>,
    },
    /// リモート編集（#1458）の書き戻しの確認。`hash` は尋ねている内容（判定が待つ内容と一致する）。
    RemoteEditUpload {
        id: crate::presentation::windows::window_state::remote_edit_controller::RemoteEditId,
        hash: crate::application::remote_edit::ContentHash,
    },
    /// ユーザーコマンドの起動前の問い合わせ——`$I` の入力（#1537）と、項目ごとの繰り返しの件数確認（#1345）。投函は #1957。
    ///
    /// 起動の計画は押した時点で確定済み。配送先は訊いて起動するだけで `WindowState` を要らない。
    /// [`BulkEditConfirm`](Self::BulkEditConfirm) と別の枠にしてあるのは、数えているものが
    /// 違うから——あちらは開くファイルの件数、こちらは**起こすプロセスの数**である。
    UserCommandPrompt {
        plan: Box<
            crate::presentation::windows::window_state::user_command_controller::LaunchPlan,
        >,
    },
    /// タグの管理（作成・改名・色変更・削除, #1317）。
    TagManage,
    /// タグの自動付与ルールの編集（#1455）。
    TagRules,
    /// 移動先（Goto）ダイアログ（#878）。入力後の接続確認・逆解決まで受信側が続ける。
    GoTo,
    /// SMB 接続（`\\server\share`）。`initial` はダイアログの初期値: アドレスバー・移動先ダイアログ
    /// から自動接続に失敗して落ちてきたときはその server / share、接続に失敗して開き直すときは
    /// 書き換えた後の入力と username（#2503）、メニュー起動時は空。
    ///
    /// `navigate_to` が `Some` なら、接続できた後にそのパスへ移動する（Enter / 移動先ダイアログ
    /// から来た経路。メニュー起動は接続先そのものへ移動するので `None`）。開き直しても最初の入力のまま
    /// 運ぶ（接続先を書き換えたかは移動の直前に見る）。
    SmbConnect {
        initial: crate::presentation::dialogs::smb_connect_dialog::SmbConnectInitial,
        navigate_to: Option<String>,
    },
    /// SMB の接続一覧。
    SmbConnections,
    /// SFTP 接続（#539）。`initial_*` はアドレスバーからのフォールバック起動の初期値。
    SftpConnect {
        host: Option<String>,
        port: Option<u16>,
        user: Option<String>,
    },
    /// FTP / FTPS 接続（#871）。
    FtpConnect {
        host: Option<String>,
        port: Option<u16>,
        user: Option<String>,
        secure: Option<bool>,
    },
    /// WebDAV 接続（#870）。
    WebDavConnect {
        host: Option<String>,
        port: Option<u16>,
        path: Option<String>,
        user: Option<String>,
        secure: Option<bool>,
    },
    /// S3 / S3 互換ストレージ接続（#407）。
    S3Connect {
        host: Option<String>,
        port: Option<u16>,
        path: Option<String>,
        access_key_id: Option<String>,
        secure: Option<bool>,
    },
    /// Seafile 接続（#2537）。
    SeafileConnect {
        host: Option<String>,
        port: Option<u16>,
        user: Option<String>,
        secure: Option<bool>,
    },
    /// MEGA 接続（#2536）。接続先は固定なのでログイン名だけを持つ。
    MegaConnect { user: Option<String> },
    /// 未認証のクラウドサービスへのログイン確認（#1957）。
    ///
    /// `MessageBoxW` 1 枚だが、承諾されたら**印を立ててから**認証を起こすところまでが 1 組
    /// なので、確認だけを切り出すと「はいと答えたのに続きが無い」形になる。配送先が
    /// 借用を割って両方をやる。
    ///
    /// **未認証かどうかの判定は投函の前に残す**（#1942 の「門番と承認の判断は投函の前へ」）。
    /// ここまで来たものは「訊くと決まったもの」で、配送先は訊いて続けるだけ。
    CloudLoginConfirm(CloudLoginRequest),
    /// 接続管理（#1329）。
    ConnectionsManage,
    /// クラウドの登録先管理。
    CloudManage,
    /// SharePoint のサイト URL 入力（登録済みサイトが 0 件のときのツリー展開）。
    ///
    /// **展開しようとしたノードは載せない。** `NodeHandle` はアリーナの index で、親の取り直しや
    /// ツリー再構築で無効化・再利用される（`tree_view_state.rs` の `pending_parent_reloads` の
    /// 規約）。モーダル中は監視イベントもナビゲーションも配送されるので、閉じた後に同じ index が
    /// 別ノードを指しうる。配送先が `SHAREPOINT_ROOT_PATH` から引き直す。
    SharepointSite,
    /// 転送結果の一覧（#1904）。選ばれた出所を再試行へ回すため、投入時の情報ごと連れていく。
    TransferReport {
        pending: Box<crate::presentation::windows::window_state::PendingTransferReport>,
        report: Box<crate::application::job_manager::TransferReport>,
    },
    /// 圧縮（#866 / #1454 / #1478 / #1650, ダイアログの投函は #1942）。
    ///
    /// 対象・宛先の親・FS は押した時点で確定させる。
    Compress {
        request: Box<
            crate::presentation::windows::window_state::file_operation_controller::CompressRequest,
        >,
    },
    /// 分割（#868, ダイアログの投函は #1942）。
    Split {
        request: Box<
            crate::presentation::windows::window_state::file_operation_controller::SplitRequest,
        >,
    },
    /// 結合（#868, ダイアログの投函は #1942）。
    Join {
        /// 選ばれたパートの名前。ジョブはここから `.001` を辿る。
        first_part: String,
        /// 出力名の既定値（連番を落とした基底名）。
        default_name: String,
        /// 出力先（FS 境界形）。
        dest_dir: std::path::PathBuf,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    },
    /// 展開（#1275 / #1364, ダイアログの投函は #1942）。
    ///
    /// 対象がどこに在るか（書庫ファイル / 書庫の中）で出すダイアログが変わる。
    Extract {
        request: Box<
            crate::presentation::windows::window_state::file_operation_controller::ExtractRequest,
        >,
    },
    /// 複製名の入力（#1427 / #1924, ダイアログの投函は #1942）。
    ///
    /// 対象が 1 件のときだけ出る（複数件は解決済みの名前をそのまま使う）。この入力が
    /// **承認を兼ねる**ので、`before_copy` の確認は重ねない。
    DuplicateName {
        /// 複製先（＝対象と同じフォルダー）は `item.dest_dir` が持つ（#2261）。
        item: Box<crate::application::job_manager::DuplicateItem>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        /// 投入元のペイン。タグ追従（#1319）の出所をここから引く。
        pane_index: usize,
    },
    /// 複製をまとめて始めてよいかの確認（#1924, 投函は #1957）。
    ///
    /// 1 件は [`DuplicateName`](Self::DuplicateName) の名前入力が承認を兼ねるので、ここへ
    /// 来るのは複数件だけ。承認を出す場所は `FileOperationController::confirm_duplicate` の
    /// 1 か所のままで、**モーダルを回す枝だけ**が投函へ回る。
    DuplicateConfirm {
        /// 複製先（項目ごと）は各要素の `dest_dir` が持つ（#2261）。
        items: Vec<crate::application::job_manager::DuplicateItem>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pane_index: usize,
    },
    /// 実体の無いタグ付与を掃除してよいかの確認（#1319, 投函は #1957）。
    ///
    /// **走査の結果は投函の時点で確定させる**。件数がそのまま文言になるので、閉じた後に
    /// 引き直すと「N 件消します」と答えた数と実際に消す数がずれる。
    TagSweepConfirm {
        changes: Vec<crate::application::tag_follow::TagKeyChange>,
    },
    /// コピー / 移動を始めてよいかの確認（#1484, 投函は #1957）。
    ///
    /// 転送の合流点（`submit_transfer_with_policy`, #1916）から投函する。門番——ルート・
    /// 出所 FS・読み取り専用・宛先の妥当性——はすべて投函より前で済んでいて、ここに残って
    /// いるのは「尋ねて、答えを投入につなぐ」ことだけ。
    ///
    /// **投函すると呼び出し元は `JobId` を得られない。** 貼り付けの後始末（#873 / #874）は
    /// そのため控えを合流点へ預ける（`PasteFollowUp`）。
    ///
    /// **外部ドロップ（`IDropTarget::Drop`）はこのバリアントを使わない。** 戻り値がそのまま
    /// ドラッグ元へ返す `DROPEFFECT` になるので、答えを待たずに戻ると「受理しなかった」と
    /// 伝えた操作を後から実行することになる。あちらは `wnd_proc` の借用の内側に居ないので、
    /// 借用を 3 区間へ割ってその場で訊く（`FileOperationController::handle_external_drop`）。
    TransferConfirm {
        request: Box<
            crate::presentation::windows::window_state::file_operation_controller::TransferConfirmRequest,
        >,
    },
    /// コピー / 移動先の入力（ダイアログの投函は #1942）。
    ///
    /// 1 ペインでは常に、2 ペインでは設定 `[confirmations] ask_transfer_destination`（#1403）が
    /// オンのときだけ出る（オフなら逆ペインへ即投入するのでここへは来ない）。別名でコピー /
    /// 移動（#1473）はペイン数や設定に依らず常にここへ来る。**門番を通した `sources` を
    /// そのまま載せる**——ルート・出所 FS・読み取り専用の判定は投函より前で済んでいる。
    TransferDestination {
        is_move: bool,
        /// 宛先 FS の解決に使うペイン（1 ペインなら出所のペイン自身、2 ペインなら逆ペイン）。
        /// 配送時に失効していれば（先に 1 ペインへ戻っていた等）配送先は何もせず戻る。
        dest_pane_index: usize,
        /// 入力欄の初期値（押した時点の `dest_pane_index` のペインの現在フォルダー）。
        /// 配送時に読み直さないのは、投函から配送までに別のキーが先に処理されうるため。
        initial: String,
        sources: Vec<crate::domain::file_system::TransferSource>,
        /// 別名でコピー / 移動（#1473）なら出所の項目名（名前欄の初期値）。素の `C` / `M` は
        /// `None` で、そのときダイアログに名前欄は出ない。押した時点で確定させる理由は
        /// `initial` と同じ。
        rename_from: Option<String>,
        /// 転送追従の出所キー表。投函時に確定させて連れていく（#2069）。
        tag_keys: crate::application::tag_follow::TagSourceKeys,
    },
    /// リンク作成の宛先入力（#1342、ダイアログの投函は #1942 と同形）。
    ///
    /// 種類（シンボリック／ハード or ジャンクション）を訊く必要があるので、ペイン数や
    /// `ask_transfer_destination` に依らず**常に**ここへ来る。**門番を通した `sources` を
    /// そのまま載せる**——空選択・ルート・出所 FS の解決・出所がローカル実体であることの判定は
    /// 投函より前で済んでいて、配送先は宛先を尋ねて解決し、投入するだけ。
    CreateLinks {
        /// 宛先 FS の解決に使うペイン（`TransferDestination::dest_pane_index` と同じ役）。
        dest_pane_index: usize,
        /// 入力欄の初期値（押した時点の `dest_pane_index` のペインの現在フォルダー）。
        initial: String,
        sources: Vec<crate::domain::file_system::TransferSource>,
    },
    /// 単一項目の改名（ダイアログの投函は #1942）。
    ///
    /// 対象と FS は押した時点で確定させる（#1545 の「一組で決める」をそのまま連れていく）。
    RenameItem {
        /// FS 境界形のパス。
        path: std::path::PathBuf,
        current_name: String,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        /// 改名追従（#1319）の出所キー。投函時に確定させて連れていく（#2069 / #2114）。
        old_key: Option<String>,
    },
    /// 一括リネーム（#935 / 親 #43, ダイアログの投函は #1942）。
    ///
    /// `items` は `..` の除外まで済んだ対象、`active_fs` はその対象自身の FS（#1545）。
    BatchRename {
        items: Vec<(std::path::PathBuf, String)>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        /// 出所の FS 境界パス → その項目の同一性キー。投函時に確定させて連れていく
        /// （#2069 / #2114）。
        tag_keys: std::collections::HashMap<std::path::PathBuf, String>,
    },
    /// 削除の確認（#862 / #1484, ダイアログの投函は #1942）。
    ///
    /// **門番はすべて通したあと**の姿を載せる——`..` の除外・読み取り専用の拒否・恒久削除を
    /// 保証できない FS での格下げ・ごみ箱へ送れない項目の除外は投函より前で済んでいて、
    /// 配送先は尋ねて実行につなぐだけ。
    DeleteConfirm {
        sources: Vec<crate::domain::file_system::TransferSource>,
        /// ダイアログに並べる表示名（`sources` と同じ並び）。
        names: Vec<String>,
        permanent: bool,
        /// 転送追従の出所キー表。投函時に確定させて連れていく（#2069）。
        tag_keys: crate::application::tag_follow::TagSourceKeys,
        /// 条件付き削除（#2240）の見出し。`Some` なら既定の見出しの代わりに出す。
        summary: Option<String>,
    },
    /// 登録フォルダーの一覧（移動先として開く。ダイアログの投函は #1942）。
    ///
    /// 一覧の中身は開くときの最新でよいので、配送先が管理オブジェクトから引く。
    RegisteredFolders,
    /// 登録フォルダーの一覧を**転送先**として開く（ダイアログの投函は #1942）。
    ///
    /// 転送する対象は押した時点の選択で確定させる（一覧を開いている間に選択が変わりうる）。
    /// 対象と出所 FS は**項目ごとに一組**で載せる（#1545 / #2079）——ツリーのノードはノードの
    /// FS と境界形パス、横断集約一覧（`pinned://` / `tag://{id}`）の行は行ごとの実 FS。
    /// 以前は `(パス, 表示名)` の列とアクティブペインのカレント FS を別々に載せていて、
    /// ツリーが別の場所を指しているとロッシー形のパスがペインの FS へ投入されていた。
    TransferToRegisteredFolder {
        is_move: bool,
        /// 宛先 FS の解決を行うペイン（`TransferDestination::dest_pane_index` と同じ役）。
        active_index: usize,
        /// 項目ごとの `(境界パス, 表示名, 出所 FS)`。表示名は進捗ダイアログに実名を出すため
        /// （#467）。門番（対象 FS の解決）は投函側で済んでいる。
        sources: Vec<crate::domain::file_system::TransferSource>,
        /// 転送追従の出所キー表。投函時に確定させて連れていく（#2069）。
        tag_keys: crate::application::tag_follow::TagSourceKeys,
    },
    /// 登録フォルダーの階層ポップアップ（カスケード宛先メニュー, #1359）を転送先として開く。
    ///
    /// 載せ物は [`TransferToRegisteredFolder`](Self::TransferToRegisteredFolder) と同じで、
    /// 宛先の選び方だけが違う。ダイアログではなく自前ポップアップのモーダルループを回す。
    TransferCascadeMenu {
        is_move: bool,
        active_index: usize,
        sources: Vec<crate::domain::file_system::TransferSource>,
        tag_keys: crate::application::tag_follow::TagSourceKeys,
    },
    /// 暗号化書庫の鍵の入力（#1397, ダイアログの投函は #1942）。
    ///
    /// 失敗した列挙のエラーごと連れていく——中断されたら「尋ねなかったとき」と同じ失敗の
    /// 見せ方へ落とすため。
    ArchivePassword {
        request: Box<
            crate::presentation::windows::window_state::directory_listing_controller::ArchivePasswordRequest,
        >,
    },
    /// 書庫のパスワードを明示コマンドで預ける（#2177）。配送先は
    /// `ArchivePasswordController::open_entry`。`ArchivePassword` が列挙の失敗から来るのに対し、
    /// こちらは利用者が押した時点の対象を運ぶ。
    ArchivePasswordEntry {
        archive: crate::domain::archive_identity::ArchiveIdentity,
    },
    /// フォルダー同期の実行前プレビュー（#940, ダイアログの投函は #1942）。
    ///
    /// 走査の結果は完了時点で確定しているので、`pending` ごと連れていく（完了後にペインから
    /// 読み直すと、走査したのとは別のフォルダーを同期しうる）。
    SyncPreview {
        pending: Box<crate::presentation::windows::window_state::folder_sync_controller::PendingSync>,
    },
    /// ファイル検証の結果（#643, ダイアログの投函は #1942）。閉じるだけで結果は持ち帰らない。
    FileVerify {
        pending:
            Box<crate::presentation::windows::window_state::file_verify_controller::PendingVerify>,
    },
    /// チェックサムファイルの作成（#1391）。オプションダイアログ → 投入。
    ///
    /// **対象と書き出し先は投函する側で確定させて値で運ぶ**（`ExportList` と同じ作法）。
    ChecksumCreate {
        request: Box<
            crate::presentation::windows::window_state::checksum_controller::ChecksumCreateModal,
        >,
    },
    /// ファイル一括作成（#2678）。ダイアログ → 投入。
    ///
    /// **作成先・種類の一覧・既にある名前は投函する側で確定させて値で運ぶ**（`ChecksumCreate`
    /// と同じ作法）。
    BulkCreateFiles {
        request: Box<
            crate::presentation::windows::window_state::bulk_create_controller::BulkCreateModal,
        >,
    },
    /// チェックサムファイルで検証した結果（#1391）。閉じるだけで結果は持ち帰らない。
    ChecksumVerify {
        pending: Box<
            crate::presentation::windows::window_state::checksum_controller::PendingVerifyChecksum,
        >,
    },
    /// 画像の回転（#2016）で、無劣化では回せなかった JPEG を再エンコードして回すかの確認。
    ///
    /// 対象は 1 本目のジョブが確定させたもの。配送先は訊いて投げるだけ。
    ImageReencodeConfirm {
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        items: Vec<crate::application::job_manager::RotateTarget>,
        turn: crate::application::image_rotate::QuarterTurn,
    },
    /// テキストの文字コード・改行コード変換（#1369）。判定結果のダイアログ → 変換の投入。
    TextConvert {
        pending: Box<
            crate::presentation::windows::window_state::text_convert_controller::PendingAnalyzeText,
        >,
    },
    /// 重複ファイル検索の結果（#879, ダイアログの投函は #1942）。
    ///
    /// 選ばれた対象は配送先が既存の削除経路へ渡す（確認・ごみ箱・Undo をそこで作り直さない）。
    DuplicateResult {
        pending: Box<
            crate::presentation::windows::window_state::duplicate_finder_controller::PendingDuplicateScan,
        >,
    },
    /// 重複ファイル検索の走査前オプション（#1466）。
    ///
    /// 起点・基準・逆ペインは配送先が `WindowState` から取り直す（フォルダー比較と同じ形）。
    DuplicateOptions,
    /// 一覧の CSV/TSV エクスポート（#1366）。オプションダイアログ → 保存先の選択 → 投入。
    ///
    /// **対象は投函する側で確定させて値で運ぶ**（`FileTypeSummary` と同じ作法）。配送までに
    /// 列挙の完了が挟まってモデルが入れ替わっても、書き出すのは押したときの一覧・チェック。
    ExportList {
        request: Box<
            crate::presentation::windows::window_state::list_export_controller::ExportRequest,
        >,
    },
    /// フォルダー比較マークの条件選択（#861, ダイアログの投函は #1942）。
    ///
    /// 比較する 2 ペインも畳む索引も配送先が取り直す。
    FolderCompare,
    /// 新規フォルダーの作成（#1412 / #1483, ダイアログの投函は #1942）。
    ///
    /// `prefer_move` は「選択項目をこのフォルダーへ移動する」の初期値（専用コマンドから
    /// 開いたときだけ真）。作る先はアクティブペインのカレントで、配送先が取り直す。
    CreateDir { prefer_move: bool },
    /// 除外してコピー / 移動（#1406, ダイアログの投函は #1725 / #1942）。
    ///
    /// 対象はアクティブペインの選択・押した時点のもの。配送先が `WindowState` を取り直して
    /// 除外パターン入力ダイアログを開き、確定したら反対ペインへ運ぶ。
    ExcludeTransfer { is_move: bool },
    /// 似た名前のフォルダーへの自動仕分け（#1368）。対象・候補・宛先は押した時点で確定させて
    /// 連れていく。配送先がプレビューを開き、確定したら通常の転送の合流点へ渡す。
    SimilarSort {
        request: Box<
            crate::presentation::windows::window_state::file_operation_controller::SimilarSortModal,
        >,
    },
    /// 属性変更（#1620）。対象は押した時点の選択で確定させる。
    AttributeChange {
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        items: Vec<crate::domain::FileItem>,
    },
    /// 日時変更（#1465）。`focused` はダイアログの初期値を引く行。
    TimestampChange {
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        items: Vec<crate::domain::FileItem>,
        focused: Option<crate::domain::FileItem>,
    },
    /// タブセットの保存（#1396）。名前入力・上書き確認・保存までを配送先が行う。対象の
    /// タブ構成は開いた時点の `WindowState` から取り直す（`DuplicateName` と違い、押した時点で
    /// 確定させる値が無い）。
    TabSetSave,
    /// タブセットの削除確認（#1396）。`name` は保存済みタブセットのポップアップで選んだ時点の
    /// もの——確認を投函してから閉じた後に読み直すファイルの中身が変わっていても、削除するのは
    /// 選んだ名前で一貫させる。
    TabSetDelete(String),
    /// タブのカスタム名の変更（#1437）。`path` は押した／アクティブだったタブのパス——
    /// タブの位置（pane_index/tab_index）ではなくパスで運ぶのは、`TabDecorationManager` の
    /// キーがパス単位（同じ場所を開く全タブへ同じ名前が効く）で、配送先の [`tab_ops::rename_tab`]
    /// もパスから引き直すため。
    ///
    /// [`tab_ops::rename_tab`]: crate::presentation::keyboard::tab_ops::rename_tab
    TabRename { path: crate::domain::virtual_path::VirtualPath },
}

/// `AppMessage` を `Box` 化して `PostMessageW`（非同期）で UI スレッドへ送る。
///
/// 成功時はメッセージキューへ所有権が渡り、受信側 [`from_lparam`] が回収する。`PostMessageW` が
/// 失敗した場合のみ、ここで `Box::from_raw` により所有権を回収してリークを防ぐ。戻り値は投函成功可否。
pub fn post_app_message(hwnd: HWND, msg: AppMessage) -> bool {
    try_post_app_message(hwnd, msg).is_ok()
}

/// [`post_app_message`] と同じ投函だが、失敗したら**載せたものを返す**。
///
/// 投函できなかったときに代わりの手当てが要る経路のための入口。投函した先で失敗を表示する
/// つもりだった処理（#1942 の書庫パスワード）は、`false` を受け取っても材料が
/// [`post_app_message`] の中で解放済みなので何も出せない——「読み込み中」のまま固まる
/// （#897 が塞いだ形）。返してもらえば、尋ねなかったときと同じ失敗の見せ方へ落とせる。
// `AppMessage` は大きいが、`Box` に包むと**成功する側**——ほぼ全ての投函——に余分な確保が
// 1 つ増える。返すのは「投函できなかった元の値」で、受け取るのは失敗したときだけなので、
// 大きさを持ち回るコストは payload の再確保より安い。
#[allow(clippy::result_large_err)]
pub fn try_post_app_message(hwnd: HWND, msg: AppMessage) -> Result<(), AppMessage> {
    // 内蔵コマンドの列（#1536）が走っている間に投函したモーダルを数える。数えた投函には
    // `WPARAM` に印を付け、配送の出口（`app_messages::handle`）が印を見て数を戻す——
    // 数えていない投函（列の外・背景スレッドから）を配送で減らすと、列が待っている
    // モーダルの分まで打ち消してしまう。
    let counted = crate::presentation::windows::window_state::command_sequence_controller::modal_track::note_posting(hwnd, &msg);
    // テストは `HWND(null)` で回るのでモーダルの投函がここで落ちる。捕まえて配送まで回す
    // （#1942、`crate::tests::modal_pump` のモジュールコメント）。捕まえるのは `ShowModalDialog`
    // と `NotifyUser`（#1957）の 2 つだけで、他のメッセージは投函の成否も含めてこれまでどおり。
    // 足場が載っていなければ
    // `capture` は受け取った値をそのまま返すので、製品では下の `PostMessageW` へ落ちる。
    let msg = match crate::tests::modal_pump::capture(msg, counted) {
        Ok(()) => return Ok(()),
        Err(msg) => msg,
    };
    let ptr = Box::into_raw(Box::new(msg));
    // SAFETY: ptr は直前の Box::into_raw で得た有効な非ヌルポインタ。
    unsafe {
        if let Err(e) = PostMessageW(
            Some(hwnd),
            WM_APP_DISPATCH,
            WPARAM(if counted { WPARAM_COUNTED_MODAL } else { 0 }),
            LPARAM(ptr as isize),
        ) {
            log::warn!("post_app_message failed for {hwnd:?}: {e:?}");
            if counted {
                // 届かないので配送の出口も通らない。数えた分をここで戻す。
                crate::presentation::windows::window_state::command_sequence_controller::modal_track::note_delivered(hwnd);
            }
            // 投函失敗時はキューへ渡っていないため、ここで回収して呼び出し元へ返す。
            Err(*Box::from_raw(ptr))
        } else {
            Ok(())
        }
    }
}

/// [`try_post_app_message`] が「列が数えたモーダル」の投函に付ける `WPARAM` の値（#1536）。
/// 配送の出口がこれを見て数を戻す。数えていない投函は `0`。
pub const WPARAM_COUNTED_MODAL: usize = 1;

/// `AppMessage` を `Box` 化して `SendMessageW`（同期）で UI スレッドへ送る。
///
/// 同期配送のため受信 wnd_proc が単一の `from_lparam` で回収する。宛先（親ウィンドウ）が常に
/// 有効な子ウィンドウ起点の同期メッセージ（CloseTab / TabSelected / NewTab / TabReordered /
/// TabDroppedOnPane / TabSplitHover / TabDroppedToSplit /
/// TabDragHoverSwitch /
/// ShowCommandOverflow / BreadcrumbSegmentClicked / BreadcrumbEditRequested）専用。
/// パンくずの `BreadcrumbFlyoutRequested`（#825）と `BreadcrumbContextMenuRequested`（#1714）は
/// 子ウィンドウ起点だが**投函**する（親の処理がバーの状態を書き換える / モーダルループを回す
/// ため。各バリアントの説明を参照）。`ShowPopupMenu`（#1725）はコマンドのディスパッチ起点で、
/// こちらも投函専用（同期で送ると呼び出し元の `&mut WindowState` を握ったまま開いてしまう）。
/// KeyEvent も同期配送だが、テスト時に
/// モックへ差し替えられるよう [`send_key_event_via`] が直接 `send_message` を呼ぶため、ここは通らない。
pub fn send_app_message(hwnd: HWND, msg: AppMessage) -> LRESULT {
    let ptr = Box::into_raw(Box::new(msg));
    // SAFETY: ptr は直前の Box::into_raw で得た有効な非ヌルポインタ。SendMessageW は同期配送のため
    // 受信ハンドラー内で from_lparam が 1 回だけ回収する。
    unsafe {
        SendMessageW(
            hwnd,
            WM_APP_DISPATCH,
            Some(WPARAM(0)),
            Some(LPARAM(ptr as isize)),
        )
    }
}

/// キーイベントを [`KeyboardStateProvider`] 抽象経由で送る。テスト時はモックの `send_message` が
/// 記録できるよう、既存トレイトメソッドへ boxing して funnel する（同期・単一配送）。
pub fn send_key_event_via(provider: &dyn KeyboardStateProvider, hwnd: HWND, vkey: u16) -> LRESULT {
    let ptr = Box::into_raw(Box::new(AppMessage::KeyEvent { vkey }));
    provider.send_message(hwnd, WM_APP_DISPATCH, WPARAM(0), LPARAM(ptr as isize))
}

/// `WM_APP_DISPATCH` の `LPARAM` から `AppMessage` の所有権を回収する。
///
/// # Safety
/// `lparam` は [`post_app_message`] / [`send_app_message`] / [`send_key_event_via`] が
/// `Box::into_raw(Box<AppMessage>)` で載せた生ポインタでなければならない。呼び出しは搬送 1 件につき
/// ちょうど 1 回（受信 `app_messages::handle` の冒頭）に限る。
pub unsafe fn from_lparam(lparam: LPARAM) -> AppMessage {
    *unsafe { Box::from_raw(lparam.0 as *mut AppMessage) }
}
