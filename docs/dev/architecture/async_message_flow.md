# 非同期メッセージフロー

UIスレッド（Win32ウィンドウプロシージャ）とバックグラウンドスレッド間の通信は、  
Win32カスタムウィンドウメッセージを介して行われる。全メッセージは **#685** で単一の
`WM_APP_DISPATCH` + 型付き [`AppMessage`] enum へ一元化された（旧 `WM_APP + offset` 個別ID方式は全廃）。

## 概要

```
UIスレッド
  └── MainWindow::wnd_proc()
        │
        ├─→ JobManager（Exclusive / Concurrent レーン）
        │     要求: ファイル操作・ディレクトリ列挙(#533)・ツリー展開・ロール解決・
        │           ソート(#540)・プレビュー(#795)・リンク解決(#1054)
        │     通知: 完了 / 進捗 / 部分バッチ
        │
        ├─→ 認証スレッド（二重ネスト）
        │     要求: ログイン
        │     通知: 成功 / 失敗、キャンセル・タイムアウト時はダイアログ閉
        │
        ├─→ トークンリフレッシュスレッド
        │     要求: WM_TIMER 発火ごとに spawn
        │     通知: 成功 / 失敗
        │
        ├─→ フォルダー監視スレッド(#536 / #537)
        │     要求: 表示フォルダー・ツリーノードへの監視装着
        │     通知: 外部変更の検知
        │
        └─← IPC 受信スレッド(#487)
              通知: 外部アプリ / コマンドライン / 二重起動からの要求（一方向）
```

バックグラウンドスレッドから UIスレッドへの通知はすべて `post_app_message()`（内部は `PostMessageW()`）で行われる。  
UIスレッドから操作を開始する際も即座に戻り、結果はメッセージで受け取る（非ブロッキング）。

---

## AppMessage による集約（#685）

### 搬送規約

- **メッセージ ID は `WM_APP_DISPATCH`（= `WM_APP`, `0x8000`）の 1 本のみ。**
  通知の種別はメッセージ ID ではなく `AppMessage` の**バリアント**で表す。
- `LPARAM` は常に `Box::into_raw(Box<AppMessage>)` の生ポインタ、`WPARAM` は未使用（`0`）。
- 送信は用途で 3 経路：
  - [`post_app_message`] … `PostMessageW`（非同期）。背景スレッド → UI の通知全般。
  - [`send_app_message`] … `SendMessageW`（同期）。UIスレッド上の子ウィンドウ → 親ウィンドウの通知専用
    （宛先が常に有効）。主な送り手は、タブコントロール（`CloseTab` / `TabSelected` / `NewTab` /
    `TabReordered` / `TabDragHoverSwitch` / `TabDroppedOnPane` / `TabSplitHover` / `TabDroppedToSplit`）・
    コマンドバー（`ShowCommandOverflow`）・パンくず（`BreadcrumbSegmentClicked` /
    `BreadcrumbEditRequested`）・移動先ダイアログの入力欄（`DialogPathCompletion`、モーダル中の
    ダイアログ → 主窓）。タブの右クリックメニューを受けた主窓も、ポップアップを閉じて借用を手放した
    あとに自窓へ同期送信する（`TabMenuCommand` ほか、`main_window_actions.rs`）。網羅は
    `send_app_message` の呼び出し元を正典とする。**例外はパンくずの `BreadcrumbFlyoutRequested`（#825）と
    `BreadcrumbContextMenuRequested`（#1714）で、子ウィンドウ起点だが投函する**——前者は親の
    処理がそのバーの状態を書き換えるため（同期にすると `wnd_proc` が握っている
    `&mut BreadcrumbState` の内側で同じ状態をもう一度可変借用することになる）、後者は親が
    ポップアップメニュー（閉じるまで戻らないモーダルループ。#853 以降は自前ポップアップ）を回すため。
  - [`send_key_event_via`] … `KeyboardStateProvider` 抽象経由で `KeyEvent` を同期送信（テスト可能化）。
    同じく `WM_APP_DISPATCH` の同期配送だが、モックへ差し替えられるよう [`send_app_message`] は経由しない。
- 受信は `app_messages::handle` が [`from_lparam`] で所有権をちょうど 1 回だけ回収し、
  単一 `match` で分岐する。`match` の網羅性チェックが処理漏れをコンパイルエラー化する。

搬送物が単一型 `Box<AppMessage>` に揃うため、投函失敗時の自己回収（リーク防止）が monomorphic な
1 本で済み、旧方式にあったキャスト型消去の危険が消える。

定数・enum・送受信ヘルパーはすべて
[`src/presentation/windows/main_window/app_message.rs`](../../../src/presentation/windows/main_window/app_message.rs)
に集約されている。通知種別の追加は「enum へのバリアント追加」と「受信側 `app_messages::handle` の `match` への対応処理追加」の 2 箇所で完結し、後者を忘れると `match` の網羅性チェックがコンパイルエラーとして検出するため、処理漏れが構造的に起きない。

> **旧構造との差分:** #685 以前はオフセット定数を `constants.rs`、実値組み立てを 4 ファイルに分散して
> いたが、現在は上記 1 ファイルへ集約された。`constants.rs` の旧オフセット定数群は全廃済み。

### AppMessage バリアント一覧

主なバリアントを挙げる（網羅は `AppMessage` の定義を正典とする。ほかに仮想エントリの収集失敗、
ドライブの取り外し／マウント／ネットワークドライブ切断の要求と結果、更新チェック・リモート編集・タグ掃除・設定読み込み失敗の
通知などがある）。

| バリアント | 内包ペイロード | 送信 | 用途 |
|---|---|---|---|
| `FileOpComplete` | `CompletePayload` | Post | ファイル操作完了通知 |
| `FileOpProgress` | `ProgressPayload` | Post | ファイル操作進捗通知 |
| `FileOpCancel` | `{ job_id }` | Post | ファイル操作キャンセル要求 |
| `ListDirComplete` | `ListDirCompletion` | Post | ディレクトリ列挙ジョブ完了 |
| `ListDirPartial` | `ListDirPartial` | Post | ディレクトリ列挙の部分バッチ（逐次表示、#533） |
| `RoleResolved` | `RoleResolvedPayload` | Post | 可視範囲ロール（アイコン等）解決ジョブ完了 |
| `SortDone` | `SortDoneCompletion` | Post | 非同期ソート完了（#540） |
| `PreviewReady` | `PreviewReadyPayload` | Post | 選択ファイルのプレビュー生成完了（#795。`target` の世代が現在の選択と一致するときだけ採用） |
| `InfoMetadataReady` | `InfoMetadataPayload` | Post | 詳細タブ（#1507）のメタデータ読み取り完了（`InfoMetadataJob`・完了経路は Dedicated）。`target` が `info_generation` と一致するときだけ採用 |
| `InfoPaneAction` | `InfoPaneAction` | Post | 詳細タブのクリック（タブ切替・タグチップの移動／外す／追加）。`PreviewHost` からトップレベルへ投函し、`WM_COMMAND` は経由しない。追加のポップアップは `&mut WindowState` を作る前に開く（#1725） |
| `ShortcutResolved` | `ShortcutResolvedPayload` | Post | リンクファイル（`.lnk` / `.url`）の参照先解決完了（#1054 / #1055 / #1062） |
| `TreeExpandComplete` | `TreeExpansionCompletion` | Post | 子フォルダー 1 階層の非同期読み込み完了。宛先はペイロードの `ExpansionTarget`（6 種）が持ち、受信側が `TreeNode`（ツリー展開）・`BreadcrumbFlyout`（パンくずのシェブロンフライアウト、#825）・`PreviewSibling`（プレビューの隣フォルダー探し、#1408）・`PathCompletion`（アドレスバーのパス編集中のサブフォルダー補完、#1377）・`DialogPathCompletion`（移動先・宛先ダイアログの入力欄のサブフォルダー補完、#2317）・`CascadeDestMenu`（カスケード宛先メニューのサブメニュー、#1359）へ振り分ける |
| `VirtualMoveDelete` | `VirtualMoveDeletePayload` | Post | 仮想データオブジェクトの move 後削除（外部D&D） |
| `DiskSpaceProbed` | `{ query, value }` | Post | ステータスバーのディスク空き容量の問い合わせ完了（#1192。`GetDiskFreeSpaceExW` はコールドなマップドライブで実測 5.8 秒のため背景スレッドで走らせ、`query` が受信時の現在パスと一致するときだけ採用する） |
| `FolderExistenceProbed` | `{ pane_index, path, fallback }` | Post | 表示中フォルダーの存在確認の完了（#552 / #1198 / #1310。`Path::exists()` はマップネットワークドライブで実測 47.6 秒ブロックのため確認は背景スレッドで走らせ、`path` が受信時の表示中パスと一致するときだけ採用する。起こし方はローカルが 1 秒周期のタイマー、監視を持たない FS（クラウド・接続型）は列挙完了時の 1 回） |
| `FsChanged` | `{ pane_index }` | Post | ローカルフォルダーの外部変更検知（リストビュー、#536） |
| `FsEventsStatted` | `ListStatResult` | Post | 監視イベントの差分適用に要る per-item stat の完了（#1206。`get_item` はマップネットワークドライブで実測 12〜20 秒ブロックのため背景スレッドでバッチまとめて取り、`dir` / `view_id` が受信時の表示と一致するときだけ採用する）。**進行中の印（引換券）をペイロードで運び、受信側が差分適用を終えてから落とす**（ワーカー側で落とすと次のバッチが先に完了してイベント順序が入れ替わる） |
| `TreeFsChanged` | — | Post | ツリー再帰監視の外部変更検知（#537） |
| `TreeFsEventsStatted` | `TreeStatResult` | Post | ツリー側の per-item stat の完了（#1206。`FsEventsStatted` のツリー版） |
| `LoginSuccess` | `ServiceType` | Post | クラウドログイン成功（全サービス共通、#687） |
| `LoginError` | `(ServiceType, AppError)` | Post | クラウドログイン失敗（実エラーを内包し `ErrorPresenter` で表示、#687） |
| `TokenRefreshed` | `ServiceType` | Post | バックグラウンドトークンリフレッシュ成功（全サービス共通、#687） |
| `TokenRefreshFailed` | `(ServiceType, AppError)` | Post | バックグラウンドトークンリフレッシュ失敗（全サービス共通、#687） |
| `KeyEvent` | `{ vkey }` | Send | キーイベントのメインウィンドウへの中継。`KeyEventFilter` 自身（Alt 束縛、#1037）・グローバルハンドラー・per-control ハンドラー（リスト / ツリー / アドレスバー / フィルター入力 / コマンド入力）が送る |
| `CloseTab` | `{ pane_index, tab_index }` | Send | タブクローズ要求 |
| `TabSelected` | `{ pane_index, tab_index }` | Send | タブ選択イベント |
| `ShowCommandOverflow` | `{ x, y }` | Send | コマンドバーの「…」押下（#677）。メニュー構築は i18n とコマンド可否を握る親側の責務のため、画面座標を添えて親へ依頼する |
| `BreadcrumbSegmentClicked` | `{ segment_index }` | Send | パンくずのセグメントクリック（#676）。`BreadcrumbBarOperation::segment_target` で移動先を引く |
| `BreadcrumbEditRequested` | — | Send | パンくずの空白部クリック（#676）。編集モード（COMBOBOX）へ切り替える |
| `DialogPathCompletion` | `DialogPathCompletionRequest` | Send | 移動先・宛先ダイアログ（`FileOperationDialog`）の入力欄からのサブフォルダー補完要求・取り消し（#2317）。ダイアログはモーダル中で主窓の状態を持たないため、開く側の借用ゼロの区間（#1940）から送る。列挙の投入はアドレスバーの補完（#1377）と同じ経路で行い、結果は `TreeExpandComplete` 経由で受け取ってから `WM_NF_PATH_COMPLETION_LISTING` でダイアログへ転送する |
| `BreadcrumbFlyoutRequested` | `{ segment_index, x, y }` | Post | パンくずのシェブロン（`segment_index = Some(i)`）または「…」（`None`）の押下（#825）。親が子フォルダーを非同期に取り、`TreeExpandComplete` で戻ってからフライアウトを開く（「…」は手元のセグメント列で作れるため列挙なしで即開く）。**子ウィンドウ起点だが Post** ＝ 親の処理がバーの状態を書き換えるため、同期にすると `wnd_proc` の `&mut BreadcrumbState` と二重借用になる |
| `BreadcrumbContextMenuRequested` | `{ segment_index, x, y }` | Post | パンくずセグメントの右クリック（#1714）。親がそのセグメントの指すフォルダーを対象にしたコンテキストメニュー（新しいタブ / もう一方のペイン）を開く。**子ウィンドウ起点だが Post** ＝ ポップアップメニューは閉じるまで戻らないモーダルループで、同期にするとバーの `wnd_proc` の内側・マウスキャプチャを握ったまま回ることになる |
| `SyncTree` | — | Post | ツリービュー同期・リフレッシュ要求 |
| `ApplyTheme` | — | Post | テーマ適用処理 |
| `SettingsChanged` | — | Post | 設定変更の反映通知 |
| `AuthDialogClosed` | — | Post | 認証ダイアログのキャンセル/タイムアウト通知（成功・失敗時は流れない） |
| `IpcCommand` | `IpcCommand` | Post | 外部アプリ / コマンドライン / 二重起動からの要求（#487）。IPC 受信スレッドに加え、第 1 インスタンス自身の起動引数も同じ経路で処理する |
| `MetadataScanned` | `MetadataScanCompletion` | Post | メタデータ全件走査（#1385・`MetadataScanJob`・完了経路は Dedicated）の完了。`Tab.metadata_scan` の JobId と一致するものだけ採用する |
| `FolderSizeUpdate` | `FolderSizeUpdate` | Post | フォルダーサイズ計算（#39）の途中経過・完了・中断（`phase` で区別） |
| `HomeContentLoaded` | `{ pane_index, content }` | Post | ホーム画面（#681）の中身の収集完了。収集は背景スレッドで、受信時にそのペインがホームを表示していなければ捨てる |
| `ReapplyWatchPolicy` | `{ resync }` | Post | 全監視を今の方針へ張り直す（#1495。取り外し中のドライブ配下を外す／戻すとき、要求した窓以外の窓へ配る）。受け側は `DirWatcherController::reapply_watch_policy` |
| `DrivesChanged` | — | Post | ドライブの増減をツリー・ドライブバー・ホームへ再同期する（#1414。`subst` を張った/外した窓から他の窓へ配る） |
| `TabSplitHover` | `{ screen_pt }` | Send | タブがバーの外（一覧の上）を運ばれている（#1497）。2 ペイン化の落とし先なら親が目印を出して `LRESULT(1)` を返し、そうでなければ消して `LRESULT(0)` を返す（戻り値で答える） |
| `TabDroppedToSplit` | `{ from_pane, tab_index, screen_pt }` | Send | タブが一覧の右端（2 ペイン化の落とし先）で離された（#1497）。親が落とし先を判定し直し、2 ペイン目を作って運ぶ |
| `TabMenuCommand` | `{ pane_index, tab_index, action }` | Send | タブの右クリックメニュー（#1734）で選ばれた、**押したタブを対象に取る**操作。`WM_COMMAND` は id しか運べないため専用。送るのは主窓自身で、ポップアップを閉じて借用を手放したあと |
| `ShowPopupMenu` | `PopupMenuKind` | Post | コマンドの経路（`&mut WindowState` を握っている）から直に開けないポップアップ（#1725）。投函して借用を切る |
| `ShowModalDialog` | `ModalDialogKind` | Post | `WindowState` を借用している最中に要求されたモーダルダイアログ（#1940）。`ShowPopupMenu` と同じ理由で投函する |
| `NotifyUser` | `UserNotification` | Post | 借用中に出したくなった通知（#1957）。戻り値を使わない側だけがここへ来る（通知が 1 メッセージ遅れて出る） |
| `RequestAttention` | `AttentionReason` | Post | 注意喚起（#2669）。設定に従ってタスクバーを点滅させ、最小化から戻す。投函元は UI スレッドの遷移とワーカースレッドのジョブの入力待ち |
| `CheckFinishAction` | — | Post | 全窓のジョブが落ち着いたので、完了時アクション（#1460）の予約を見直す。判定は配送先でもう一度行う |
| `AdvanceCommandSequence` | — | Post | 内蔵コマンドの列（#1536）を見直し、今のステップが落ち着いていれば次へ進める。落ち着いたと分かる地点は別の処理の途中なので、その場で呼ばず投函する |
| `RunUserCommandAlias` | `{ alias }` | Post | マウスジェスチャ・ダブルクリックからユーザー定義コマンドを実行する（#1344 / #1409）。投函した時点で解決したエイリアスを運ぶ（slot で運ぶと設定の作り直しで別の外部プロセスが起動しうる） |
| `CascadeDestListing` | `{ key }` | Post | カスケード宛先メニュー（#1359）のサブメニューの子フォルダーの列挙要求。投函するのはポップアップの受け箱で、結果は `TreeExpandComplete`（`ExpansionTarget::CascadeDestMenu`）から受け箱へ戻る |

> 認証系はサービス種別を `ServiceType` ペイロードで表現し、ログイン成功/失敗・トークン更新成功/失敗の
> 4 バリアントへ集約している（#687）。受信側はサービス種別で処理を振り分け、タイマー ID・クリア対象 FS・
> ログイン成功時のツリー展開/ナビゲーションを導出する。ODB（OneDrive for Business）のログインは
> SharePoint と同一テナントの共有 `AuthService` を用いるため `LoginSuccess(OneDriveBusiness)` は流れず、
> `LoginSuccess(SharePoint)` が SP と ODB の両方を有効化する。トークンリフレッシュのみ
> `ServiceType::OneDriveBusiness` が独立タイマーで動く（#612）。

### 独立メッセージ（集約対象外）

`AuthWaitDialog` は自前のモーダルウィンドウを持ち、`WM_APP_DISPATCH` とは別系統の
`WM_APP_AUTHORIZATION_COMPLETE`（= `WM_APP + 99`）で認証完了を受け取る。宛先ウィンドウが
メインウィンドウではないため集約対象外。定義:
[`src/presentation/dialogs/auth_dialog.rs`](../../../src/presentation/dialogs/auth_dialog.rs)

---

## フロー詳細

### 1. ファイル操作（コピー・移動・削除など）

```mermaid
sequenceDiagram
    participant UI as UIスレッド
    participant FS as JobManager<br/>ワーカースレッド
    participant Notifier as FileOperationWindowsNotifier

    UI->>FS: request_copy_items() / request_delete_items() など<br/>（Exclusive=channel / Concurrent=spawn）
    loop ファイルごと
        FS->>Notifier: notify_progress(JobId, ProgressInfo)
        Notifier-->>UI: post_app_message(AppMessage::FileOpProgress(ProgressPayload{JobId, info}))
        UI->>UI: FileOperationController::handle_file_op_progress()<br/>→ JobId でダイアログを振り分け → set_progress()
    end
    FS->>Notifier: notify_complete(JobId, op_type, result, transfer_undo)
    Notifier-->>UI: post_app_message(AppMessage::FileOpComplete(CompletePayload{JobId, op_type, result, transfer_undo}))
    UI->>UI: FileOperationController::handle_file_op_complete()<br/>→ 当該ジョブのダイアログを閉じる<br/>→ 全ペーンをリフレッシュ
```

- **注意:** 結果データを専用バリアントで運ぶジョブ（`ListDirectoryJob` / `TreeExpansionJob` /
  `RoleResolveJob` / `SortJob` / `MetadataScanJob` / `PreviewJob` / `InfoMetadataJob` /
  `ShortcutResolveJob` / `DuplicateNameResolveJob` / `FolderSizeJob`）も
  `run_job` が必ず `notify_complete` を呼ぶため `FileOpComplete` は届くが、
  `handle_file_op_complete` は `op_type` を見て早期 return する。進捗ダイアログにも processing
  カウントにも全ペイン再列挙にも載せない（載せると再列挙 → 読み取り系ジョブ再投入 → 完了 →
  再列挙の無限ループになる。ループにならなくても、背景ソートは完了ごとに全ペイン再列挙を招き、
  重いソートを UI スレッドから外した #540 の意図をその再列挙が相殺する ← #1098）。
- **どちら扱いかの正典**は `file_op::CompletionRoute`（3 値。`Dedicated` = 早期 return /
  `Generic` = 汎用完了経路 / `GenericNoRefresh` = 汎用完了経路に載せるが再列挙だけしない——
  何も変えないジョブ向け）で、`define_file_ops!` が `op_type` 定数と同じ入力から宣言する
  （[`src/application/job_manager.rs`](../../../src/application/job_manager.rs)）。受信側は
  `completion_route(op_type)` を見るだけで列挙を持たないため、新しいジョブを足したときの
  載せ忘れ（#1098 で `SORT` が落ちた穴）が起きない。同じ Concurrent レーンでも
  `ApplyViewPropsJob` / `SyncScanJob` は `Generic` で、進捗ダイアログとそのキャンセルを使う。
- **`FolderSizeJob`（#39）だけは専用バリアントが完了時以外にも飛ぶ。**
  `AppMessage::FolderSizeUpdate` は走査中の途中経過（`FolderSizePhase::Running`、100ms で間引く）・
  完了（`Finished`）・中断（`Cancelled`）の 3 局面を同じバリアントで運び、受信側
  （`FolderSizeController::handle_update`）は in-flight の `JobId` と一致するものだけ採用する。
  進捗ダイアログを使わないため、キャンセルはダイアログのボタンではなく移動・再要求が起こす。

- **関連ファイル:**
  - ディスパッチ: [`src/presentation/command_handler/file_ops.rs`](../../../src/presentation/command_handler/file_ops.rs)
  - ワーカー: [`src/application/job_manager.rs`](../../../src/application/job_manager.rs) / ジョブ定義 [`src/application/job_manager/jobs.rs`](../../../src/application/job_manager/jobs.rs)
  - 通知: [`src/presentation/windows/file_operation_notifier.rs`](../../../src/presentation/windows/file_operation_notifier.rs)
  - 受信: [`src/presentation/windows/window_state/file_operation_controller.rs`](../../../src/presentation/windows/window_state/file_operation_controller.rs)

- **キャンセル:** 進捗ダイアログのキャンセルボタンが `AppMessage::FileOpCancel { job_id }` を
  `post_app_message` すると、`FileOperationController::handle_file_op_cancel()` → `JobManager::request_cancel(JobId)`
  が当該ジョブのキャンセルトークンをセットし、実行中／キュー待機中のジョブが中断する。

---

### 2. 子フォルダー 1 階層の非同期読み込み（ツリー展開 / パンくずのフライアウト）

```mermaid
sequenceDiagram
    participant UI as UIスレッド
    participant JM as JobManager<br/>Concurrent レーン

    UI->>UI: ItemListView の ILVN_EXPAND_NEEDED 通知受信<br/>または パンくずのシェブロン押下（#825）
    UI->>JM: request_tree_expansion(target)<br/>TreeExpansionJob を投入（同一宛先の先行ジョブは request_cancel）
    JM->>JM: fs.list_directory() でディレクトリスキャン
    JM-->>UI: post_app_message(AppMessage::TreeExpandComplete(TreeExpansionCompletion))
    UI->>UI: target で宛先を振り分け → JobId 照合で古い completion を破棄<br/>→ TreeNode: TreeController が子要素を挿入 → sync_tree_with_current_path() でリトライ（必要時）<br/>→ BreadcrumbFlyout: OmnibarController がフライアウトを開く<br/>→ PreviewSibling（#1408）/ PathCompletion（#1377）/ DialogPathCompletion（#2317）/ CascadeDestMenu（#1359）: それぞれの持ち主が結果を消費する
```

- **関連ファイル:**
  - `ILVN_EXPAND_NEEDED` の受信: [`src/presentation/windows/treeview_notify_handler.rs`](../../../src/presentation/windows/treeview_notify_handler.rs)
  - ディスパッチ・受信（ツリー）: [`src/presentation/windows/window_state/tree_controller.rs`](../../../src/presentation/windows/window_state/tree_controller.rs)
  - ディスパッチ・受信（パンくず）: [`src/presentation/windows/window_state/omnibar_controller.rs`](../../../src/presentation/windows/window_state/omnibar_controller.rs)
  - ジョブ投入・ジョブ定義: [`src/application/job_manager.rs`](../../../src/application/job_manager.rs) / [`src/application/job_manager/jobs.rs`](../../../src/application/job_manager/jobs.rs)
  - 通知: [`src/presentation/windows/file_operation_notifier.rs`](../../../src/presentation/windows/file_operation_notifier.rs)

- **注意:** ペイロードは `AppMessage` バリアントへ内包され、受信側 `from_lparam` が所有権を回収する。
- **注意:** `TreeExpansionJob` は同期 I/O 中は止められず、キャンセル後も `OperationCancelled` の
  completion を送る。受信側は `in_flight_expansions` の `JobId` と一致しない completion を捨てる
  （捨てないと空 Vec で子要素が消える）。フライアウト側も同じく `JobId` で照合し、さらに**投入時の
  対象パスが今も同じセグメントに載っているか**を確かめる（取得中に別の場所へ移れるため）。
- **注意:** 宛先は `ExpansionTarget`（`TreeNode(isize)` / `BreadcrumbFlyout` / `PreviewSibling`（#1408） /
  `PathCompletion`（#1377） / `DialogPathCompletion`（#2317） / `CascadeDestMenu`（#1359）の 6 種）という**型**で区別する。番兵値
  （負のノードハンドル等）で兼用すると、値の意味が送信側と受信側の暗黙の取り決めになる。

---

### 3. 認証ログイン（SharePoint / OneDrive / Google Drive / Dropbox / Box）

```mermaid
sequenceDiagram
    participant UI as UIスレッド
    participant OA as 外側スレッド<br/>（AuthenticationOrchestrator）
    participant IA as 内側スレッド<br/>（AuthService::start_login）
    participant DLG as AuthWaitDialog<br/>（独自ウィンドウ）

    UI->>OA: std::thread::spawn()<br/>AuthenticationOrchestrator::run_login()
    OA->>DLG: AuthWaitDialog::show()（ブロッキング）
    OA->>IA: show() のコールバック内で std::thread::spawn()<br/>AuthService::start_login()
    IA->>IA: OAuthフロー（ブラウザー起動・コールバック待機）
    IA-->>DLG: PostMessageW(WM_APP_AUTHORIZATION_COMPLETE)  %% 集約対象外の独立メッセージ
    DLG->>DLG: ダイアログを閉じる
    alt ダイアログ完了（成功）
        OA->>OA: thread::join() で結果を受け取る
        OA-->>UI: post_app_message(AppMessage::LoginSuccess(service))
        UI->>UI: FS初期化・タイマー開始（SetTimer）<br/>→ LayoutController::restore_active_pane_focus()
    else ダイアログ完了（失敗）
        OA->>OA: thread::join() で結果を受け取る
        OA-->>UI: post_app_message(AppMessage::LoginError(service, err))
        UI->>UI: notify_user()（AppMessage::NotifyUser を配送）<br/>→ LayoutController::restore_active_pane_focus()
    else キャンセル / タイムアウト
        OA-->>UI: post_app_message(AppMessage::AuthDialogClosed)
        UI->>UI: LayoutController::restore_active_pane_focus()
    end
```

- **注意:** `AuthDialogClosed` はキャンセル / タイムアウト時のみ流れる。成功・失敗時のフォーカス復帰は
  各ログイン成功ハンドラーと `on_login_error` が直接行う。

- **関連ファイル:**
  - オーケストレーター: [`src/presentation/command_handler/auth_orchestrator.rs`](../../../src/presentation/command_handler/auth_orchestrator.rs)
  - 認証サービス: [`src/application/auth_service.rs`](../../../src/application/auth_service.rs)
  - 受信: [`src/presentation/windows/main_window/app_messages.rs`](../../../src/presentation/windows/main_window/app_messages.rs)

---

### 4. トークンリフレッシュ（バックグラウンド定期更新）

```mermaid
sequenceDiagram
    participant Timer as WM_TIMER
    participant UI as UIスレッド
    participant T as リフレッシュスレッド

    Timer->>UI: WM_TIMER（定期発火）
    UI->>T: std::thread::spawn()<br/>AuthService::try_background_refresh()
    T->>T: トークン有効期限チェック・リフレッシュ
    alt 成功
        T-->>UI: post_app_message(AppMessage::TokenRefreshed(service))
        UI->>UI: StatusUiController::update_status_bar()
    else 失敗
        T-->>UI: post_app_message(AppMessage::TokenRefreshFailed(service, err))
        UI->>UI: handle_token_refresh_failed()<br/>→ clear_service_fs()（FS ハンドルを None に）<br/>→ KillTimer()<br/>→ StatusUiController::update_status_bar()
    else リフレッシュ不要
        T->>T: （何もしない）
    end
```

- **関連ファイル:**
  - タイマーハンドラー: [`src/presentation/windows/main_window.rs`](../../../src/presentation/windows/main_window.rs)
  - 受信: [`src/presentation/windows/main_window/app_messages.rs`](../../../src/presentation/windows/main_window/app_messages.rs)

---

## ウィンドウプロシージャのメッセージ処理構造

`MainWindow::wnd_proc()` は4つのハンドラーモジュールを順番に呼び出す。  
各モジュールは `Option<LRESULT>` を返し、`Some` の場合は以降のモジュールをスキップする。
どれも受け持たなかったメッセージは、`wnd_proc` 自身の `match` が受ける。

```
wnd_proc()
  ├── lifecycle::handle()    WM_CREATE, WM_DESTROY, WM_CLOSE など
  ├── input::handle()        マウス操作, WM_CONTEXTMENU, WM_APPCOMMAND
  ├── layout::handle()       WM_SIZE, WM_PAINT など
  ├── app_messages::handle() WM_APP_DISPATCH（from_lparam で回収 → 単一 match で全 AppMessage を分岐）
  └── wnd_proc の match      WM_COMMAND（→ CommandHandler::handle）, WM_DRAWITEM など
```

**参照:** [`src/presentation/windows/main_window/app_messages.rs`](../../../src/presentation/windows/main_window/app_messages.rs)

### 自窓へ同期メッセージを送らない（#1896）

上のどの腕も、`GWLP_USERDATA` の生ポインタから `&mut WindowState` を作る。したがって
**`WindowState` を借用している側が自窓へ `SendMessageW` を送ると、送信中は同じオブジェクトへの
排他参照が 2 本生きる**（Rust 上は未定義動作）。同期送信なので、`PostMessageW` のように
「呼び出し元の借用が閉じてから届く」ことも無い。

呼び出し元は既に `&mut WindowState` を持っているのだから、**受け側の本体を直に呼ぶ**。

| やりたいこと | 送っていたもの | 代わりに呼ぶもの |
| --- | --- | --- |
| コマンドのディスパッチへ合流させる | `WM_COMMAND` | `CommandHandler::handle(window, state, WPARAM(id), LPARAM(0))` |
| レイアウトを引き直す | `WM_SIZE` | `LayoutController::relayout(state, window)`（実寸は `GetClientRect`）／`LayoutController::apply_size(state, window, w, h)` |

`WM_COMMAND` を扱うのは `wnd_proc` の `match`、`WM_SIZE` は `layout::handle` の 1 腕だけで、
どちらも `DefWindowProc` へ落とさない。つまり直呼びと送信は実行内容も順序も等価で、
`PostMessageW` 化のように「実行が遅延して直後の `InvalidateRect` やフォーカス復帰と順序が
入れ替わる」問題も起きない。

借用の外から回す経路（ポップアップが閉じた後の `popup_host::forward_as_command`、子ウィンドウが
親へ通知する `toolbar::perform` など）は別で、そこには渡せる `&mut WindowState` がもう無いので
`WM_COMMAND` を送るのが正しい。

> **門番**: `tests/self_send_reentrancy_test.rs` が、`WM_COMMAND` / `WM_SIZE` を同期送信する関数から
> **呼び出しを遡った推移閉包**に `WindowState` を借用で受け取る関数が無いことを走査で固定している。
> 1 段だけの検査では、`HWND` しか取らないヘルパー越しに送る形（上の 2 つがまさにそれ）を
> 判別できない。同じ族が 3 本あり、走査器は `tests/common/fn_scan.rs` で共有する
> （違うのは起点の作り方だけで、そこから先は `state_borrowers_reaching` に集めてある）:
>
> | 検査 | 再入させるもの |
> | --- | --- |
> | `tests/self_send_reentrancy_test.rs` | 自窓への同期 `SendMessageW`（#1896） |
> | `tests/popup_state_borrow_test.rs` | ポップアップのモーダルループ（#1725） |
> | `tests/modal_dialog_borrow_test.rs` | ダイアログの `DialogHelper::run_modal_loop`（#1940 / #1942）と OS のモーダル `MessageBoxW` / `IFileDialog::Show`（#1957） |
>
> `MessageBoxW` と `IFileDialog::Show` は自前のループを回さないが、**OS の中で投函済みの
> `AppMessage` を同じスレッドの `wnd_proc` へ配送する**ので同じ族になる（#1940 / #1942 で
> 対象外にしていたのは危険が無いからではなく、確認ダイアログがほぼ全経路にあって数が桁違い
> だったから）。直し方は 2 通り——**通知**（戻り値を使わない）は `AppMessage::NotifyUser` を
> 投函するだけで済み（`ErrorPresenter::post_notify` / `post_message`）、代わりに通知が
> 1 メッセージ遅れて出る。**確認**（`bool` が続きを駆動する）は #1942 と同じく、門番と承認の
> 判断を投函の前に残し、ダイアログとその後始末だけを配送先へ移す。
>
> 走査器そのものの穴は「少なく拾う側」へ倒れて**赤くならない形で緩む**ので、変異で試した結果を
> 各検査に固定してある（完全修飾パスの解決・`dispatch_commands!` の腕・スレッド境界・
> 空白を含む可視性 `pub(in a::b)`）。**最後の 1 つは #1957 で見つかった実在の穴**で、
> 転送の合流点 `submit_transfer_with_policy`（#1916）を含む 8 関数が 3 本すべての検査から
> 丸ごと消えていた。
> `DialogService` 越しに開くダイアログ（`state.services.dialog_service.show_xxx(…)`）は
> トレイトオブジェクト越しで実装まで辿れないため、**実装（`dialogs/service.rs`）の側から
> 「モーダルループへ届くメソッド名」を機械的に導いて**起点にする（#1942）。委譲だけのメソッド
> （`show_rename_dialog` → `show_input_dialog`）を取りこぼさないよう不動点まで回すこと。
>
> **UI スレッド以外からモーダルループを回す経路が 2 本ある**。走査器が `thread::spawn` の実引数を
> 落とすのは取りこぼしではなく**この族の対象外だから**——`GetMessageW` は呼んだスレッドのキュー
> しか回さないので UI スレッドの `wnd_proc` は再入せず、`WindowState` は `Send` でないため借用が
> スレッドを越えない（上の `the_scanner_stops_at_thread_boundaries` はこの切り方を固定していて、
> アンカーに使っているのが下の 1 本目）。
>
> | 経路 | 開くもの | 計測 |
> | --- | --- | --- |
> | `command_handler/auth_orchestrator.rs` の `run_login` | `AuthWaitDialog` | 未計測 |
> | [`Win32JobUiDelegate`](../../../src/presentation/windows/job_ui_delegate.rs) | 上書き確認・書庫の鍵 | #1958 で実機計測 |
>
> 別スレッドが所有する親を持つダイアログとしての振る舞い（`EnableWindow` の跨ぎ・入力キューの
> 結合・親が先に壊れる経路・2 枚同時）は #1958 で 2 本目について測り、UI スレッドのモーダルと
> 差が出ないことを確かめてある。測った内容は `job_ui_delegate.rs` の型ドキュメントに置いた。
> なお、そこで見つかった「入れ子のモーダルの内側が閉じると主窓が再有効化される」（#1973）は
> **スレッドと無関係**で、UI スレッド 1 本の入れ子でも起きた。#1973 で
> [`dialogs/modal_parent.rs`](../../../src/presentation/dialogs/modal_parent.rs) が親ごとに
> 「今その親を押さえているダイアログの集合」を持つ形へ直してある（数えないもの——OS の
> `MessageBoxW` / `IFileDialog::Show`——はそちらの module doc に書いた）。

---

## ポインタ転送によるデータ受け渡し

`LPARAM`（`isize`）経由でヒープデータを転送する低レベルパターンは、#685 で
[`app_message.rs`](../../../src/presentation/windows/main_window/app_message.rs) の送受信ヘルパーへ集約された。
呼び出し側は生ポインタを直接扱わず、`AppMessage` 値を渡すだけでよい。

```rust
// 送信側（バックグラウンドスレッド）: Box 化とポインタ転送はヘルパー内部で行われる
post_app_message(hwnd, AppMessage::FileOpProgress(payload));  // PostMessageW（非同期）
// send_app_message(hwnd, AppMessage::KeyEvent { vkey });     // SendMessageW（同期）

// ヘルパー内部（送信）
let ptr = Box::into_raw(Box::new(msg));  // 所有権を手放す
PostMessageW(Some(hwnd), WM_APP_DISPATCH, WPARAM(0), LPARAM(ptr as isize));
// 投函失敗時のみ Box::from_raw で自己回収しリークを防ぐ

// 受信側（UIスレッド, app_messages::handle 冒頭で 1 回だけ）
let app_msg = unsafe { from_lparam(lparam) };  // *Box::from_raw で所有権を回収
match app_msg { /* バリアントごとに分岐 */ }
```

`Box::into_raw()`（送信ヘルパー）と `Box::from_raw()`（`from_lparam`）が搬送 1 件につき必ずペアに
なることで、メモリリークとダブルフリーを防ぐ。搬送物が単一型 `Box<AppMessage>` に揃うため、
この回収は monomorphic な 1 経路で完結する。

---

## キーボードイベントの中継

キーイベントのメインウィンドウへの中継には `SendMessageW`（同期）を使う。  
`PostMessageW` と異なり、ハンドラーの処理が完了してから呼び出し元に戻る。

中継の起点は `KeyEventFilter` で、低レベルキーボードフックではなく**メッセージループ内のフィルター**
（`GetMessageW` → `process_keydown()` → `TranslateMessage` / `DispatchMessageW`）として動く。
`true` を返したメッセージはディスパッチせず消費する。

```
メッセージループ（ui_thread.rs の run_message_loop, #798）
  └── KeyEventFilter::process_keydown(&MSG)
        ├── 自身が処理（Alt 束縛の横取り、#1037）
        ├── GlobalKeyHandler::handle()
        └── per-control ハンドラー（ListView / TreeView / AddressBar /
              FilterInput / CommandInput / Preview / PreviewFind。determine_active_control で選択）
                    │
                    └── send_key_event_via(provider, hwnd, vkey)
                          └── SendMessageW(hwnd, WM_APP_DISPATCH, …, Box<AppMessage::KeyEvent { vkey }>)
                                └── app_messages::handle() → KeyboardHandler::handle_app_key_event()
```

プレビュー（`Preview` / `PreviewFind`、#1362）のレーンだけは主窓へ `KeyEvent` を送らない。
`keyboard/handlers/preview.rs` がプレビューホストへ `NFPV_*` メッセージ（本文内検索・矩形選択・
詳細タブのチップ操作など）を送り、`WM_COMMAND` で主窓へ行くのは矩形のコピーだけ。検索の入力欄
（`PreviewFind`）はテキストを打つ場所なので `GlobalKeyHandler` より手前で処理する。

`send_key_event_via` は `KeyboardStateProvider` 抽象経由で送るため、テスト時はモックの
`send_message` が送信を記録できる。子ウィンドウ起点の同期メッセージ（`CloseTab` / `TabSelected` / `TabSplitHover` /
`ShowCommandOverflow` / `BreadcrumbSegmentClicked` / `BreadcrumbEditRequested` /
`DialogPathCompletion` ほか。一覧は上表の送信が `Send` の行）は
[`send_app_message`] を直接使う（`BreadcrumbFlyoutRequested` と
`BreadcrumbContextMenuRequested` だけは上表のとおり投函）。

**参照:** [`src/presentation/key_event_filter.rs`](../../../src/presentation/key_event_filter.rs) /
[`src/presentation/keyboard/handlers/global.rs`](../../../src/presentation/keyboard/handlers/global.rs) /
[`src/presentation/keyboard/handlers/preview.rs`](../../../src/presentation/keyboard/handlers/preview.rs)

[`AppMessage`]: ../../../src/presentation/windows/main_window/app_message.rs
[`post_app_message`]: ../../../src/presentation/windows/main_window/app_message.rs
[`send_app_message`]: ../../../src/presentation/windows/main_window/app_message.rs
[`send_key_event_via`]: ../../../src/presentation/windows/main_window/app_message.rs
[`from_lparam`]: ../../../src/presentation/windows/main_window/app_message.rs
