use crate::application::auth_services::AuthServices;
use crate::application::job_manager::JobId;
use crate::application::navigator::{CloudFileSystems, Navigator};
use crate::application::roles_updater::ViewId;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use crate::presentation::components::specs::ListViewOperation;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// メタデータ条件のパターンマーク（#2578）が、全件走査の完了を待っている状態。
///
/// 値は一覧モデルの比較キーにだけあり、未走査の行があるうちは評価できない。待ちを置いてから
/// 出た**全件走査**（[`awaiting`](Self::awaiting)）が完了した時点で 1 回だけ当てる（その時点で
/// 未走査の行は不一致）。置く前から飛んでいた走査（タグルールの場所で絞った走査かもしれない）の
/// 完了では当てず、残りを全件走査し直してから当てる。生入力を持ち、適用時に
/// `MarkPatternSpec::parse` し直す（照合器が借用を持つので解析結果は持ち越せない）。
///
/// 捨てるのは**場所が変わったとき**とタブを閉じたとき。同じフォルダーの再列挙（列挙の完了・F5）で
/// モデルが差し替わっても捨てない——ストリーミング列挙の途中で確定した待ちは、列挙完了の差し替えを
/// 越えて完了時の走査で当たる。場所の照合は `ensure_metadata_scan` と適用の両方で行う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMetadataMark {
    /// スイッチ込みの生入力。
    pub pattern: String,
    /// 集合トグル（`mark-pattern-toggle`）か。偽なら `mark_by_pattern`。
    pub toggle: bool,
    /// 待ちを置いたときの場所（正規 URL）。今の場所と違えば待ちを捨てる。
    pub location: String,
    /// 待っている全件走査。待ちを置いた後に `ensure_metadata_scan` が出したものだけが入る。
    pub awaiting: Option<JobId>,
}

pub struct Tab {
    pub navigator: Navigator,
    pub list_view: Option<Box<dyn ListViewOperation>>,
    /// 次の列挙のあとカーソルを置く端（#1408 の「隣のフォルダーへ続ける」）。
    ///
    /// 越境は「親を列挙して隣を選び、そこへナビゲートする」非同期の 2 段で、**着地点は
    /// ナビゲートを投げた時点でしか分からない**（そのフォルダーの中身はまだ無い）。ここで
    /// 持ち越し、列挙が確定したところ（`apply_items_to_pane`）で 1 回だけ使い切る。
    ///
    /// `target_name` より優先する——越境の行き先は「名前で探す 1 行」ではなく「端のファイル」で、
    /// どちらも指定されている状態は作らない。
    pub pending_advance_landing: Option<PendingAdvanceLanding>,
    /// このタブで実行中の listing ジョブ。新ナビ投入時に旧ジョブを `request_cancel` し、
    /// 完了通知時に JobId 一致で stale 結果を破棄するための識別子。
    pub in_flight_listing: Option<JobId>,
    /// 列挙ジョブの要求パスを `JobId` と組で控える。ジョブが panic して専用の完了（`ListDirComplete`）
    /// が届かないとき、UI 側が失敗版を組むのに使う（#2646）。受け手は「現在地 == 要求パス」で
    /// 失敗表示の宛先を決めるので、現在地で代用すると移動先の失敗が表示中のフォルダーに重なる。
    /// 組にするのは、古い値を別のジョブへ誤用しないため。
    pub in_flight_listing_path: Option<(JobId, crate::domain::virtual_path::VirtualPath)>,
    /// 継続的パス同期（#1432）がこのタブへ投入した列挙ジョブの印。完了してもこれを追従の起点に
    /// しない（起点にすると、追従された側がさらに反対側を追って往復する）。
    pub nav_sync_job: Option<NavSyncJob>,
    /// 逐次表示中（partial バッチを描画中）の listing ジョブ (#533)。partial 受信時、
    /// この値と異なる job_id の初回バッチでモデルを差し替え、以降は逐次 insert する。
    /// 完了/新ナビ投入時にクリアする。
    pub streaming_listing: Option<JobId>,
    /// 可視範囲ロール解決（RolesUpdater）で 1 タブを識別する ID。タブ生成時に発行する。
    pub view_id: ViewId,
    /// 実行中の背景ソートジョブ（#540 Phase 2b 経路B）。列ヘッダー再クリックで旧ジョブを
    /// `request_cancel` し、完了通知時に JobId 一致で stale 結果を破棄するための識別子。
    pub in_flight_sort: Option<JobId>,
    /// 実行中のメタデータ全件走査ジョブ（#1385）。ソート指定にメタデータロールが含まれるとき、表示中の
    /// フォルダーの未走査ファイルを背景で読む。飛行中は新しい走査を投入せず（重複防止）、完了通知は
    /// JobId 一致のときだけ採用する。一覧のモデルが別物に置き換わる経路とタブを閉じる経路で
    /// キャンセルして `None` に戻す（stable ID が新モデルでは別の項目を指すため）。
    pub metadata_scan: Option<JobId>,
    /// 走査の完了を待っているメタデータ条件のパターンマーク（#2578）。**`metadata_scan` とは寿命が
    /// 違う**: 同じフォルダーの再列挙（モデルの差し替え）では捨てず、場所が変わったとき・タブを
    /// 閉じたとき・後から別のパターンマークを確定したときに捨てる（詳細は [`PendingMetadataMark`]）。
    pub pending_metadata_mark: Option<PendingMetadataMark>,
    /// 一覧（モデル）の世代。背景ソート投入時に捕捉し、完了時に一致するかで陳腐化を判定する。
    /// ソート中にファイル監視差分や新規列挙でモデルが変化したらインクリメントし、陳腐化した
    /// 背景ソート結果を破棄して同期再ソートへフォールバックさせる（#540 Phase 2b 経路B）。
    pub sort_generation: u64,
    /// 隠しファイル表示（#835）の一時オーバーライド `(canonical_url, show_hidden)`。検索結果
    /// （`search://`）はフォルダー単位で永続化できないため、トグル値をこのタブへ transient に持つ。
    /// `request_navigation` は現在パスの canonical URL がこのキーと一致するときだけ本値を使い、
    /// 一致しなければ config 解決（フォルダー個別→グローバル既定→false）へ戻る。URL キーにより
    /// 別フォルダー/別検索へ遷移すると自動的に失効する（明示クリア不要）。通常フォルダーのトグルは
    /// config へ永続化し、ここは `None` にクリアする。
    pub show_hidden_override: Option<(String, bool)>,
    /// 次の再列挙のあとカーソルを合わせたい名前（#1049）。リネーム確定時に**改名後の名前**を
    /// 積み、直後の再列挙（`navigate_refresh`）が 1 回だけ取り出して復帰ヒントへ載せる。
    ///
    /// リネームは並び順も変わるため index による復帰では別のファイルを指してしまう。かつ
    /// 「改名後の名前」は操作を投入した時点でしか分からない（完了時の一覧はまだ旧名を表示して
    /// いる）ので、投入から再列挙までここで持ち越す。取り出されずに残った値（投入したジョブが
    /// 失敗・キャンセルされた等）は次の再列挙で消費され、名前が見つからず index 復帰へ落ちる。
    pub select_after_op: Option<String>,
    /// 投入済みの列挙ジョブに紐づく選択復帰ヒント（#1049）。
    ///
    /// ヒントは**列挙を投入する前**の表示から採る。ストリーミングの初回バッチ（#533）が
    /// `set_model` で選択を先頭行へ潰すため、完了時に一覧から読み直すと必ず先頭になっている。
    pub pending_selection: Option<PendingSelection>,
    /// 一覧に現れ次第その場編集（#899）を始めたい行の名前。編集せずカーソルを合わせるだけの
    /// 保留（[`PendingInlineEdit::edit`] が偽。スマートペースト #1367）もここへ積む。
    ///
    /// 積む入口は 2 つで、どちらも**投入した非同期ジョブが着地するまで対象の行が定まらない**:
    ///
    /// - 新規作成（#884）: 「新規作成」テンプレートからの作成は非同期ジョブなので、投入時点では
    ///   対象の行がまだ無い。
    /// - `Tab` / `Shift+Tab` での連続編集（#1453）: 行はもう在るが、確定した改名が着地すると
    ///   再列挙・監視差分がモデルを作り直し、その経路が軒並みインライン編集を畳む。先に開いても
    ///   踏み潰されるので、隣の行をここへ積んで落ち着くまで待つ。こちらは行が実在するので
    ///   **実体パスまで**控える（[`PendingInlineEdit::matches`] 参照）。
    ///
    /// どちらもジョブ完了後の再列挙が終わった時点で、該当する行を選んで編集を開始する
    /// （`DirectoryListingController::handle_list_dir_complete` の末尾）。
    /// [`select_after_op`](Self::select_after_op) では代用できない: あちらは実体パスが第一候補で、
    /// 作成では元のフォーカス行が消えないためカーソルが動かない。
    ///
    /// 現れないまま別フォルダーへ遷移したら破棄する（`request_navigation` の Push/Back/Forward）。
    pub pending_inline_rename: Option<PendingInlineEdit>,
    /// 起動時の初回同期列挙（`WM_CREATE`）が失敗したか（#1956）。
    ///
    /// `WM_CREATE` の時点では完了通知の宛先（`notifier.set_hwnd`）がまだ無く、非同期レーンへ
    /// 投げた結果は `HWND=0` で捨てられる。そのため初回だけ同期で列挙するのだが、その経路には
    /// [`in_flight_listing`](Self::in_flight_listing) が無いので、失敗しても
    /// `DirectoryListingController::handle_list_dir_complete` の `Err` 腕——暗号化書庫の
    /// パスワードプロンプト（#1397）・エラー通知・消失フォルダーの祖先フォールバック（#552）
    /// ——へ**一度も届かない**。以前はここで握り潰していたため、鍵の要る書庫やアクセスできない
    /// フォルダーを起動時の場所に指定すると、プロンプトもエラーも無いまま「空のフォルダー」に
    /// 見えた。
    ///
    /// 失敗をこの印で持ち越し、HWND が確定した後に
    /// [`NavigationController::retry_failed_initial_listings`] が同じ場所を通常の再列挙
    /// （`NavKind::Replace`）で開き直す。取り出したら false へ戻す（起動時 1 回きり）。
    ///
    /// [`NavigationController::retry_failed_initial_listings`]:
    ///     crate::presentation::windows::window_state::NavigationController::retry_failed_initial_listings
    pub initial_listing_failed: bool,
    /// 背景タブ（#1418、[`tab_ops::open_path_in_background_tab`]）は生成時に列挙を投入しないので、
    /// 活性化時の再列挙（[`NavigationController::navigate_refresh`]）がそのタブの初回列挙になる。
    /// この印が立っていれば、その初回列挙を `NavKind::Replace` ではなく `NavKind::Settle` で
    /// 投入し、`Tab::new` の仮置き履歴 1 件を正規化済みパスで置き換えつつ、アドレス履歴・
    /// ジャンプリスト・SharePoint 登録（`handle_list_dir_complete` の `Push | Settle` 条件）へ
    /// 載せる（#2054）。読むのは
    /// [`NavigationController::refresh_listing_request`] 1 か所。**落とすのは列挙が成功して確定した
    /// とき**（`DirectoryListingController::handle_list_dir_complete` の `Ok` 側）だけで、Settle
    /// 要求を組めなかったとき（FS 未解決）も列挙自体が失敗したとき（NAS 障害・権限エラー）も
    /// 印を残す——次の再列挙が履歴登録の再試行になる（PR#2058 レビュー P2）。
    ///
    /// [`tab_ops::open_path_in_background_tab`]:
    ///     crate::presentation::keyboard::tab_ops::open_path_in_background_tab
    /// [`NavigationController::navigate_refresh`]:
    ///     crate::presentation::windows::window_state::NavigationController::navigate_refresh
    /// [`NavigationController::refresh_listing_request`]:
    ///     crate::presentation::windows::window_state::NavigationController::refresh_listing_request
    pub deferred_settle: bool,
    /// 保持フィルター（#1347）。フォルダーを移動しても維持される照合語。`Some` なら
    /// [`OmnibarController::on_model_rebuilt`](crate::presentation::windows::window_state::OmnibarController::on_model_rebuilt)
    /// が再構築のたびにこの一覧へ再適用する。
    ///
    /// 新規タブ（[`Tab::new`]）・複製（[`TabSeed`]）・閉じたタブの復元・再起動へは引き継がない
    /// （このタブ固有の一時状態で、複製/復元は場所・履歴・表示状態だけを引き継ぐ規約
    /// [`TabSeed`] の対象外）。セットするのは
    /// [`OmnibarController::hold_current_query`](crate::presentation::windows::window_state::OmnibarController::hold_current_query)、
    /// 解除するのは
    /// [`OmnibarController::release_held_filter`](crate::presentation::windows::window_state::OmnibarController::release_held_filter)
    /// のみ。
    pub held_filter: Option<String>,
    /// タブ単位の属性の器（#1395）。#1396 タブセット・#1417 ペイン間移動はこの構造体ごと
    /// 運ぶ。複製（[`TabSeed`]）へは引き継がない——ロックは「このタブを閉じ間違えない」
    /// ための印であって、複製された別タブへ同じ意味を持たせる理由が無い。
    pub attrs: TabAttributes,
    /// ドライブ記憶（#1350）で記憶先へ入場した列挙が失敗したときの、ルートへの退避先の印。
    ///
    /// [`NavigationController::navigate_to_drive`] が記憶先（`root` と異なる場所）へ要求を
    /// 投入したときだけ立てる。[`pending_advance_landing`](Self::pending_advance_landing) と
    /// 同じく job で照合し、別ジョブの完了では捨てる。
    /// [`DirectoryListingController::handle_list_dir_complete`] の `Err` 腕がこれを消費し、
    /// 記憶がまだ試した値なら [`HistoryManager::forget_drive_dir_if`](crate::application::history_manager::HistoryManager::forget_drive_dir_if)
    /// で消してから `root` へ退避する。
    ///
    /// [`NavigationController::navigate_to_drive`]:
    ///     crate::presentation::windows::window_state::NavigationController::navigate_to_drive
    /// [`DirectoryListingController::handle_list_dir_complete`]:
    ///     crate::presentation::windows::window_state::DirectoryListingController::handle_list_dir_complete
    pub pending_drive_fallback: Option<PendingDriveFallback>,
    /// このタブで走っているフォルダーサイズキャッシュの陳腐化確認（#2327）の取り消し印。
    ///
    /// 確認は列挙が確定するたびに起こすので、同じタブの次の確認を起こすときに前の分を止める
    /// （遅い NAS で待つだけのスレッドを積み上げない）。
    /// [`FolderSizeController::begin_stale_check`](crate::presentation::windows::window_state::FolderSizeController::begin_stale_check)
    /// が差し替える。
    pub folder_size_check_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

/// [`Tab::nav_sync_job`] の内容（#1432）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavSyncJob {
    /// 印を載せた列挙ジョブ。完了通知の `job_id` と一致したときだけ効く。
    pub job: JobId,
    pub origin: NavSyncJobOrigin,
}

/// [`NavSyncJob`] を載せた操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavSyncJobOrigin {
    /// 反対ペインの移動への追従。
    Follow,
    /// ペイン間コマンド（同期・交換・もう一方で開く）。完了したら（成否を問わず）両ペインの
    /// 実際の場所を新しい基準点にする——命じた時点で取り直すと、失敗して辿り着かなかった
    /// 場所を基準にしてしまう。
    PaneCommand,
}

/// [`Tab::pending_drive_fallback`] の内容（#1350）。
#[derive(Debug, Clone)]
pub struct PendingDriveFallback {
    /// この印を載せた列挙ジョブ。完了通知の `job_id` と一致しなければ陳腐化として捨てる。
    pub job: JobId,
    /// 退避先のドライブルート。
    pub root: VirtualPath,
    /// 対象のドライブ文字（`history_manager.forget_drive_dir_if` へ渡す）。
    pub drive: char,
    /// この入場で使った記録の値（`HistoryManager::drive_dir` の戻り値そのまま）。失敗時は
    /// 記録がまだこの値のときだけ消す——列挙中に別のタブが同じドライブで記録を更新して
    /// いれば、それは新しい有効な記録なので残す。
    pub remembered: String,
}

/// タブ単位の属性の器（#1395）。
///
/// `Tab` 本体（ナビゲーション状態・ジョブ紐付け）から分けてあるのは、タブバー
/// （[`TabItem`](crate::presentation::components::tab_control::state::TabItem)）・config
/// （[`WindowConfig`](crate::domain::config::WindowConfig) の `left_locked_tabs` /
/// `right_locked_tabs`）・起動時復元（[`StartupTab`](super::startup_tabs::StartupTab)）の
/// 3 か所が同じ形をそのまま運ぶため。フィールドが増えても運ぶ側は構造体ごと受け渡すだけで済む。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TabAttributes {
    /// タブロック（#1395）。立っていると閉じる操作（明示クローズ・範囲クローズ・
    /// dir watcher の自動クローズ）を拒否し、タブバーは × の位置に錠の絵を描く。利用者が
    /// その場で起こした移動は新規タブへ逃がす（`NavigationController::navigate_to_path` /
    /// `dispatch_prepared`）。書き込み口は `tab_ops::set_tab_locked`（起動時の復元を除く）。
    /// `tab_ops::transfer_tab`（#1417。ペイン間の移動）も書き込む——移動は属性の器ごと
    /// 運ぶが、複製は運ばない。
    pub locked: bool,
}

/// 一覧に現れ次第その場編集（#899）を始めたい行の指し方（[`Tab::pending_inline_rename`]）。
#[derive(Debug, Clone)]
pub struct PendingInlineEdit {
    /// 対象の名前。新規作成（#884）は投入時点で行が無いため、これしか分からない。
    pub name: String,
    /// 対象の実体パス（#1453）。**横断集約の一覧（`search://` / タグ）には同名の行が並びうる**
    /// ので、分かっているならこちらで同定する。名前だけで探すと、別フォルダーの同名ファイルを
    /// 先に見つけてそこで編集が始まり、利用者は隣の行のつもりで別のファイルを改名する。
    pub path: Option<std::path::PathBuf>,
    /// 行が現れたらその場編集まで始めるか。偽なら**カーソルを合わせるだけ**（スマートペースト
    /// #1367 の作成物）。作成で元のフォーカス行は消えないので、実体パスを第一候補にする
    /// [`Tab::select_after_op`] ではカーソルが動かない——行が現れるのを待つこちらに相乗りする。
    pub edit: bool,
}

impl PendingInlineEdit {
    /// 名前しか分からない対象（新規作成 #884）。
    pub fn by_name(name: String) -> Self {
        Self {
            name,
            path: None,
            edit: true,
        }
    }

    /// 名前しか分からない対象へ、編集せずにカーソルだけを合わせる（スマートペースト #1367）。
    pub fn focus_by_name(name: String) -> Self {
        Self {
            name,
            path: None,
            edit: false,
        }
    }

    /// 実体パスまで分かっている対象（`Tab` の移動先 #1453）。
    pub fn by_item(name: String, path: std::path::PathBuf) -> Self {
        Self {
            name,
            path: Some(path),
            edit: true,
        }
    }

    /// `item` がこの保留の指す行か。パスが分かっていればパスで、分からなければ名前で照合する。
    pub fn matches(&self, item: &crate::domain::file_system::FileItem) -> bool {
        match &self.path {
            Some(path) => item.path == *path,
            None => item.name == self.name,
        }
    }
}

/// 列挙ジョブに紐づけた選択復帰ヒント（#1049）。`in_flight_listing` / `streaming_listing` と
/// 同じく job_id で束ね、別のナビゲーションの結果へ流用されないようにする。
#[derive(Debug, Clone)]
pub struct PendingSelection {
    /// このヒントを載せた列挙ジョブ。完了/逐次通知の `job_id` と一致しなければ陳腐化として捨てる。
    pub job: JobId,
    /// 復帰先。
    pub restore: SelectionRestore,
}

/// 列挙ジョブに紐づけた越境の着地点（#1408）。[`PendingSelection`] と同じ形で job_id に束ねる。
///
/// **束ねないと 2 通り壊れる。** 投げたナビゲーションが失敗したとき（パスを解決できない・列挙が
/// エラー）着地点だけが残り、**そのタブの次の列挙**（後日の任意のナビゲーションや `F5`）がそれを
/// 食って、戻すはずのカーソルが端のファイルへ飛ぶ。逆に、ナビゲーションの着地より先に旧
/// フォルダーの監視由来の再列挙が確定すると、そちらが着地点を横取りして旧フォルダーのカーソルが
/// 動き、本来の着地は既定へ落ちて `..` に乗る。
#[derive(Debug, Clone, Copy)]
pub struct PendingAdvanceLanding {
    /// この着地点を載せた列挙ジョブ。完了通知の `job_id` と一致しなければ陳腐化として捨てる。
    pub job: JobId,
    /// 着地先の端。
    pub landing: crate::presentation::windows::window_state::AdvanceLanding,
    /// 誰が起こした越境か（#2015）。着地の列挙が失敗／取消で終わったとき、スライドショーの
    /// 越境ならここで走行を止める——止めないと `advance_in_progress` がこの印を見続けて
    /// 「走行中」の表示のまま全 tick を永久に捨てる。
    pub origin: crate::presentation::windows::window_state::AdvanceOrigin,
}

/// 再列挙のあと表示状態を戻すためのヒント（#1049 / #1407）。
///
/// カーソルの行（実体パス → 名前 → 位置）に加えて、**マークとスクロール位置**も持ち越す
/// （#1407）。全列挙は [`ListViewOperation::set_model`] でモデルごと差し替わり、そこで
/// チェック集合もスクロール位置も落ちるため、維持したいものはすべてここへ載せて往復させる。
///
/// **採取するのは `navigate_refresh`（`NavKind::Replace`）だけ**なので、別フォルダーへの遷移
/// （Push/Back/Forward）はヒントを持たず、マークが持ち越されることが構造的に起きない。
///
/// [`ListViewOperation::set_model`]:
///     crate::presentation::components::specs::ListViewOperation::set_model
#[derive(Debug, Clone, Default)]
pub struct SelectionRestore {
    /// 追随したい行の実体パス。名前だけだと、検索結果（`search://`）に別フォルダー由来の同名
    /// ファイルが並んでいるときに最初の一致へ飛んでしまうため、同定はまずこれで行う。
    pub path: Option<std::path::PathBuf>,
    /// 追随したい行の名前。並び順が変わっても名前で引き直せる。**リネーム後の追従にはこちらが
    /// 要る**（改名で旧パスは消えるため）。
    pub name: Option<String>,
    /// 名前が見つからないときの位置。削除で消えていれば繰り上がった**次の行**を指し、
    /// 末尾が消えていれば直前の行へクランプされる（Explorer 準拠）。
    pub index: Option<i32>,
    /// 再列挙の前にマーク（チェック）されていた行の**実体パス**（#1407）。同じパスの行が新しい
    /// 一覧にもあればマークし直す。消えた項目のマークはパスが見つからず自然に落ちる。
    ///
    /// カーソル（[`path`](Self::path) → [`name`](Self::name) → [`index`](Self::index)）と違い、
    /// **名前へのフォールバックを持たない**。検索結果（`search://`）は複数フォルダーを平坦化
    /// するので、名前で戻すと別の場所の同名ファイルまでマークされ、その後の削除・移動が意図より
    /// 広い集合へ向く（PR#1648 レビュー P2）。リネームされた項目のマークは落ちる（狭い側）。
    ///
    /// マークが 1 つも無いのが通常なので、そのときは空のまま採らない（走査ごと省く）。
    pub checked_paths: std::collections::HashSet<std::path::PathBuf>,
    /// 再列挙の前のスクロール位置（px, #1407）。`set_model` が 0 へ戻すため、戻さないと
    /// カーソル行は正しくても**画面の見え方が毎回変わる**（`ensure_visible` は最小スクロール
    /// なので、offset 0 から呼ぶとカーソル行が下端に貼り付く）。
    pub scroll_offset: Option<i32>,
}

impl SelectionRestore {
    /// `tab` が**いま見せている表示状態**を採る（カーソル行・マーク・スクロール位置、#1049 /
    /// #1407 / #1993）。一度も列挙していないタブ（`list_view` が無い）は空のヒントを返す。
    pub(crate) fn capture(tab: &Tab) -> Self {
        let Some(lv) = tab.list_view.as_ref() else {
            return Self::default();
        };
        let index = lv.get_focused_item_index();
        let focused = index.and_then(|i| lv.item_at(i as usize));
        Self {
            path: focused.as_ref().map(|i| i.path.clone()),
            name: focused.map(|i| i.name),
            index,
            // `checked_paths` はマークが無ければ走査せず空を返す（通常はこちら）。
            checked_paths: lv.checked_paths().into_iter().collect(),
            scroll_offset: Some(lv.scroll_offset()),
        }
    }
}

/// [`TabSeed`] の出どころ（#1343 で複製と復元の 2 つになった）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedOrigin {
    /// タブの複製（#1993）。`source_index` は複製元のタブで、挿入位置（#1994）の基準。
    Duplicate {
        /// 複製元のタブの index。**挿入位置（#1994）の基準**で、「アクティブタブの隣」設定では
        /// このタブの右隣へ複製が入る。
        ///
        /// アクティブタブでなく複製元を基準にするのは、右クリックメニュー（#1734）が
        /// **非アクティブなタブを押せる**ため——アクティブ基準にすると、押した場所から離れた
        /// ところに複製が生える。場所・履歴・表示状態を複製元 1 つから採るこの型の規約に、
        /// 挿し先も揃えている。
        source_index: usize,
    },
    /// 閉じたタブの復元（#1343）。`index` は元居た位置で、**設定（#1994）を通さず**そこへ戻す。
    Reopen {
        /// 復元先の表示 index。
        index: usize,
    },
    /// ロック中タブ（#1395）から逃がした遷移。**複製と同じく元タブの隣**（`new_tab_position`,
    /// #1994）に従って挿すが、場所は元タブと違う——複製の「`source_index` のタブと同じ場所」
    /// という前提（`open_path_in_new_tab` の debug_assert）はここには掛けない。
    Divert {
        /// 逃がした元＝ロック中タブの index。挿入位置の基準にする。
        source_index: usize,
    },
    /// ペイン間のタブ移動／複製（#1417）。`index` が `Some` なら**設定を通さずそこへそのまま
    /// 挿す**（ドロップ先スロット指定）。`None` なら複製・逃がしと同じ「相手ペインのアクティブ
    /// タブの隣」（`new_tab_position`, #1994）に従う——挿し先の基準は常に相手ペインのアクティブ
    /// タブで、`Duplicate`/`Divert` と違い**元タブ自身は基準にしない**（ペインをまたぐので
    /// 「隣」の意味が元ペインではなく相手ペイン側になる）。
    Transfer {
        /// ドロップ先の表示 index。`None` は設定に従う。
        index: Option<usize>,
    },
}

/// タブの複製、または閉じる前のタブ 1 つから引き継ぐ状態（#1993 / #1343）。
///
/// 複製元、または閉じる前のタブ **1 つ**から場所・履歴・表示状態をまとめて採る。ばらばらの
/// 引数にしないのは、3 つが同じタブのものであることが [`Navigator::adopt_history`] の前提——
/// `history[index]` が現在地と同じ——そのものだから。別々に渡せる形にすると、呼び出し側が
/// 別のタブから採った履歴を渡せてしまい、以後の「戻る」が現在地と無関係な場所へ飛ぶ。
///
/// **ツリーの展開状態は入らない。** ツリーはウィンドウに 1 本
/// （[`WindowState::ui`](super::WindowState) の `tree_view_state`）でタブごとに持たないため、
/// 複製しても同じツリーが見えている——引き継ぐ対象がそもそも無い。#1456 が展開状態を
/// `window.expanded_tree_nodes` へ**ウィンドウ単位**で保存しているのと同じ設計軸。
///
/// [`Navigator::adopt_history`]: crate::application::navigator::Navigator::adopt_history
pub struct TabSeed {
    /// この seed の出どころ。挿入位置の決め方が変わる（[`SeedOrigin`] 参照）。
    pub origin: SeedOrigin,
    /// 複製元／閉じる前のナビゲーション履歴（スタック）。
    pub history: Vec<VirtualPath>,
    /// そのスタック上の現在位置。`history[history_index]` は複製元／閉じる前の現在地と一致する。
    pub history_index: usize,
    /// 列挙完了後に戻す表示状態（カーソル行・マーク・スクロール位置）。
    pub selection: SelectionRestore,
}

/// `Tab` 生成時に発行する `ViewId` のグローバルカウンタ。LV と TV で名前空間を分けるため
/// ListView 側の初期値は 1（TreeView 側は別カウンタ）。
static NEXT_LV_VIEW_ID: AtomicU64 = AtomicU64::new(1);

fn next_lv_view_id() -> ViewId {
    ViewId(NEXT_LV_VIEW_ID.fetch_add(1, Ordering::Relaxed))
}

/// 閉じたタブの陳腐化確認（#2327）を止める。次の確認で止まる経路はタブが残っているときだけで、
/// 閉じたタブの確認は、遅い NAS では項目ごとの stat が返るまで走り続ける。
impl Drop for Tab {
    fn drop(&mut self) {
        if let Some(cancel) = &self.folder_size_check_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl Tab {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        start_path: VirtualPath,
        fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        cloud_fs: Arc<CloudFileSystems>,
        auth_services: Arc<AuthServices>,
        sftp_connections: Arc<SftpConnections>,
        ftp_connections: Arc<FtpConnections>,
        webdav_connections: Arc<WebDavConnections>,
        s3_connections: Arc<S3Connections>,
        seafile_connections: Arc<SeafileConnections>,
        mega_connections: Arc<MegaConnections>,
        wpd_devices: Arc<WpdDevices>,
        factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Self {
        let navigator = Navigator::new(
            fs,
            shell_fs,
            cloud_fs,
            auth_services,
            sftp_connections,
            ftp_connections,
            webdav_connections,
            s3_connections,
            seafile_connections,
            mega_connections,
            wpd_devices,
            factory,
            providers,
            start_path,
        );
        Self {
            navigator,
            list_view: None,
            pending_advance_landing: None,
            in_flight_listing: None,
            in_flight_listing_path: None,
            nav_sync_job: None,
            streaming_listing: None,
            view_id: next_lv_view_id(),
            in_flight_sort: None,
            metadata_scan: None,
            pending_metadata_mark: None,
            sort_generation: 0,
            show_hidden_override: None,
            select_after_op: None,
            pending_selection: None,
            pending_inline_rename: None,
            initial_listing_failed: false,
            deferred_settle: false,
            held_filter: None,
            attrs: TabAttributes::default(),
            pending_drive_fallback: None,
            folder_size_check_cancel: None,
        }
    }

    /// 一覧（モデル）が変化したことを記録する（#540 Phase 2b 経路B）。実行中の背景ソートが
    /// あれば、その結果は陳腐化したものとして完了時に破棄される。新規列挙・ファイル監視差分で呼ぶ。
    pub fn bump_sort_generation(&mut self) {
        self.sort_generation = self.sort_generation.wrapping_add(1);
    }

    /// タブに出す名前。
    ///
    /// 双方向制御文字は `<U+202E>` の綴りへ開く（#1987）。タブ帯は名前が数個並ぶだけの狭い
    /// 面なので、1 枚の名前が反転すると**隣のタブの文字まで巻き込んで**並びが崩れる。
    /// 移動先の判断に使うのは `navigator` が持つパスであってこの文字列ではないため、
    /// 開いても行き先は変わらない。
    pub fn get_name(&self) -> String {
        // ホーム/セクションノード（#656）はツリーと同じ固定ローカライズ名を使う
        // （シェルの表示名だとホームがユーザー名になり不一致になる）。
        let raw =
            crate::presentation::utils::section_display_name(self.navigator.get_current_path())
                .unwrap_or_else(|| self.navigator.get_display_name());
        crate::domain::suspicious_name::display_safe(&raw).into_owned()
    }
}
