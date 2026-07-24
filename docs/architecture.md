# アーキテクチャドキュメント

NextFiler は **クリーンアーキテクチャ** を採用し、Win32 API 依存部分を局所化しています。本ドキュメントでは、各層の責務と依存関係を説明します。

---

## 1. コーディング規約 (Coding Conventions)

コーディング規約・Git 運用ルール・CI ワークフローについては [開発者ガイド](development/guide.md) を参照してください。

---

## 2. レイヤー構成

```mermaid
graph TB
    subgraph Presentation["Presentation層 (UI)"]
        Windows["windows/"]
        Components["components/"]
        Dialogs["dialogs/"]
        Keyboard["keyboard/"]
    end

    subgraph Application["Application層 (ユースケース)"]
        Navigator["navigator.rs"]
        JobManager["job_manager.rs"]
        HistoryManager["history_manager.rs"]
    end

    subgraph Domain["Domain層 (ビジネスロジック)"]
        FileSystem["file_system.rs"]
        VirtualPath["virtual_path.rs"]
        ArchiveProvider["archive_provider.rs"]
        Config["config.rs"]
        AppError["error.rs"]
    end

    subgraph Infrastructure["Infrastructure層 (外部依存)"]
        LocalFileSystem["local_filesystem.rs"]
        ArchiveFileSystem["archive_filesystem.rs + *_provider.rs"]
        CloudFileSystem["sharepoint / onedrive / google_drive / dropbox / box"]
        SmbFileSystem["smb_filesystem.rs / shell_filesystem.rs"]
        Auth["auth.rs (DPAPI / OAuth)"]
        ConfigRepo["config_repository.rs"]
        I18n["i18n.rs"]
    end

    Presentation --> Application
    Application --> Domain
    Infrastructure --> Domain
    Presentation --> Infrastructure
```

### ディレクトリ構造詳細

> ファイル数が多いため、ツリーは主要モジュールを中心に示し、テスト専用サブモジュールや
> 細分化されたサブファイルはディレクトリ単位でまとめて記載しています。

```text
src/
├── application/                    # アプリケーション層
│   ├── auth_service.rs             # OAuth 認証フロー・トークン管理のユースケース
│   ├── history_manager.rs         # 履歴（前へ/次へ）管理・永続化
│   ├── item_model.rs              # リストビュー用アイテムモデル（ItemModel）
│   ├── job_manager.rs             # ファイル操作ジョブの管理（JobManager）
│   ├── job_manager/jobs.rs        # 操作ごとの FileJob 実装
│   ├── job_manager_test/          # JobManager の各種テスト（クロスFS・競合解決等）
│   ├── navigator.rs               # ナビゲーションロジック本体
│   ├── navigator/                 # router / path_resolver / cloud_file_systems /
│   │                              #   navigation_history / sharing_url_resolver
│   ├── registered_folder_manager.rs # 登録フォルダー（ブックマーク）管理
│   ├── roles_updater.rs           # 可視範囲のロール（アイコン等）解決の更新
│   ├── smb_connection_service.rs  # SMB 接続のユースケース
│   └── tree_item_model.rs         # ツリービュー用アイテムモデル
├── domain/                         # ドメイン層
│   ├── archive_provider.rs        # ArchiveProvider トレイト・ArchiveEntry・拡張子判定
│   ├── auth.rs                    # 認証関連ドメインモデル
│   ├── config.rs                  # 設定データモデル
│   ├── error.rs                   # AppError 統一エラー型
│   ├── file_system.rs             # FileSystem トレイト・FileItem 等コアデータ型
│   ├── job_ui.rs                  # ジョブ→UI 通知の抽象
│   ├── onedrive_models.rs         # OneDrive API モデル
│   ├── sharepoint_models.rs       # SharePoint API モデル
│   ├── virtual_path.rs            # 物理/アーカイブ/クラウド統一パス型 本体
│   └── virtual_path/              # parser / ops / display / url_normalizer / tests
├── infrastructure/                 # インフラストラクチャ層
│   ├── local_filesystem.rs        # LocalFileSystem 本体
│   ├── local_filesystem/          # query / crud / transfer / archive / validation /
│   │                              #   progress_sink / shell_action / win32_error_codes / tests
│   ├── archive_filesystem.rs      # アーカイブFS 実装（読み取り専用）
│   ├── zip_provider.rs            # ZIP 形式
│   ├── rar_provider.rs            # RAR 形式
│   ├── sevenz_provider.rs         # 7z 形式
│   ├── tar_provider.rs            # tar 系（.tar / .tar.gz / .tar.bz2 / .tar.xz 等）
│   ├── gz_provider.rs             # gz / bz2 単一エントリ
│   ├── xz_provider.rs             # xz 単一エントリ
│   ├── zst_provider.rs            # zstd 単一エントリ
│   ├── lz4_provider.rs            # lz4 単一エントリ
│   ├── cab_provider.rs            # CAB 形式
│   ├── iso_provider.rs            # ISO イメージ
│   ├── lzh_provider.rs            # LZH / LHA 形式
│   ├── sharepoint_filesystem.rs   # SharePoint FS（+ サブモジュール api/reader/writer/sharing 等）
│   ├── onedrive_filesystem.rs     # OneDrive FS（+ サブモジュール api/reader/writer/upload/download 等）
│   ├── google_drive_filesystem.rs # Google Drive FS（+ サブモジュール）
│   ├── dropbox_filesystem.rs      # Dropbox FS（+ サブモジュール）
│   ├── box_filesystem.rs          # Box FS（+ サブモジュール）
│   ├── smb_filesystem.rs          # SMB FS（+ connection.rs）
│   ├── shell_filesystem.rs        # シェルネームスペース（PC/ごみ箱等）
│   ├── auth.rs                    # 認証基盤（+ auth/dpapi_token_storage / oauth_token_provider）
│   ├── chunk_uploader.rs          # 分割アップロード
│   ├── upload_config.rs           # 分割アップロード設定
│   ├── directory_watcher.rs       # ローカルフォルダーの外部変更監視
│   ├── http_client.rs             # HTTP クライアント共通基盤
│   ├── graph_api_utils.rs         # Microsoft Graph API ユーティリティ
│   ├── transfer_utils.rs          # クロスFS 転送ユーティリティ
│   ├── async_utils.rs             # 非同期ヘルパー
│   ├── zip_utils.rs               # ZIP 圧縮ユーティリティ
│   ├── config_repository.rs       # config.toml 読み書き
│   ├── smb_connection_repository.rs # SMB 接続情報の永続化
│   ├── filetime_utils.rs          # ファイル日時ユーティリティ
│   └── i18n.rs                    # 国際化（多言語対応）
├── presentation/                   # プレゼンテーション層
│   ├── command_handler/           # コマンドディスパッチ
│   │   ├── auth_orchestrator.rs   # 認証フローのオーケストレーション
│   │   ├── control.rs             # アプリ制御系コマンド
│   │   ├── file_ops.rs            # ファイル操作系コマンド
│   │   ├── navigation.rs          # ナビゲーション系コマンド
│   │   ├── network.rs             # ネットワーク/クラウド接続系コマンド
│   │   ├── tests.rs               # コマンドハンドラ テスト
│   │   └── view.rs                # 表示系コマンド
│   ├── components/                # UIコンポーネント
│   │   ├── address_bar.rs         # アドレス入力バー
│   │   ├── cloud_status_icons.rs  # クラウド接続状態アイコン
│   │   ├── date_time_field.rs     # 日時入力欄（自前描画）
│   │   ├── drive_bar.rs           # ドライブ選択ドロップダウン
│   │   ├── menu.rs / menu_builder.rs # メニューバー
│   │   ├── pane.rs / pane_test.rs # ペイン管理
│   │   ├── specs.rs               # ビュー操作トレイト・DPI 対応サイズ定数
│   │   ├── status_bar.rs          # ステータスバー
│   │   ├── tab_control.rs         # タブコントロール（+ event_handler/renderer/state）
│   │   ├── toast_notification.rs  # トースト通知
│   │   ├── toolbar.rs             # コマンドボタンツールバー
│   │   └── view_factory.rs        # ビュー生成ファクトリ
│   ├── itemviews/                 # オーナードロー統一ビュー基盤
│   │   ├── item_list_view.rs      # ItemListView 本体（リスト/ツリー両モード）
│   │   ├── columns.rs             # 列レジストリ（ColumnDef テーブル）
│   │   ├── controller.rs          # 入力・状態制御
│   │   ├── layouter.rs            # 行・列レイアウト計算
│   │   └── selection_manager.rs   # 選択状態管理
│   ├── panels/                    # サイドバー Panel 共通基底
│   │   ├── address_bar_panel.rs   # アドレスバー Panel
│   │   └── tree_view_panel.rs     # ツリービュー Panel
│   ├── dialogs/                   # ダイアログ
│   │   ├── auth_dialog.rs         # 認証ダイアログ
│   │   ├── cloud_connections_dialog.rs / cloud_connection_edit_dialog.rs # クラウド接続管理
│   │   ├── sharepoint_site_dialog.rs # SharePoint サイト入力
│   │   ├── smb_connect_dialog.rs / smb_connections_dialog.rs # SMB 接続
│   │   ├── settings_dialog.rs     # 設定ダイアログ（+ settings_dialog/ パネル群）
│   │   ├── registered_folder_dialog.rs # 登録フォルダー編集
│   │   ├── file_operation_dialog.rs  # コピー/移動/削除パス入力
│   │   ├── file_progress_dialog.rs   # ファイル操作進捗
│   │   ├── delete_confirm_dialog.rs / overwrite_confirm_dialog.rs # 確認ダイアログ
│   │   ├── property_dialog.rs     # ファイルプロパティ表示
│   │   ├── timestamp_dialog.rs    # タイムスタンプ変更
│   │   ├── control_builder.rs / dialog_helper.rs / handler.rs / service.rs / layout_constants.rs # 共通基盤
│   ├── keyboard/                  # キーボード入力処理
│   │   ├── constants.rs           # キーコード定数
│   │   ├── handler.rs             # キーイベントハンドラ（エントリーポイント）
│   │   ├── handlers/              # global / list_view / tree_view / address_bar 別ハンドラ
│   │   ├── key_mapping.rs         # キーコード→定数マッピング
│   │   ├── navigation.rs / file_ops.rs / search.rs / view_mode.rs / tab_ops.rs / tree_ops.rs
│   ├── windows/                   # ウィンドウ管理
│   │   ├── main_window.rs         # メインウィンドウ本体
│   │   ├── main_window/           # app_messages / input / layout / lifecycle
│   │   ├── main_window_actions.rs / main_window_initializer.rs / main_window_layout.rs
│   │   ├── pane_layout.rs         # ペインレイアウト（+ single / dual）
│   │   ├── file_operation_notifier.rs # ファイル操作通知
│   │   ├── job_ui_delegate.rs     # JobUi トレイトの UI 側実装
│   │   ├── listview_notify_handler.rs / treeview_notify_handler.rs # 通知処理
│   │   ├── window_state.rs        # ウィンドウ状態管理本体
│   │   └── window_state/          # state / 各種 controller / tab / search / tree など（後述）
│   ├── command_handler.rs         # コマンドハンドラ本体
│   ├── components.rs / dialogs.rs / keyboard.rs / windows.rs / itemviews.rs / panels.rs # モジュール定義
│   ├── constants.rs               # 定数定義（メッセージオフセット・レイアウト・タイマー等）
│   ├── dark_mode.rs               # ダークモード判定・適用
│   ├── theme.rs                   # テーマ管理（配色）
│   ├── icon_helper.rs             # ファイルアイコン取得
│   ├── image_loader.rs            # SVG/画像のロードと描画
│   ├── error_notification.rs      # エラー通知
│   ├── key_event_filter.rs        # キーイベントのフィルタリング
│   ├── keyboard_handler.rs        # キーボードハンドラ統合
│   └── utils.rs                   # プレゼンテーション層ユーティリティ
├── tests/                          # 共通テストモック
│   ├── mocks.rs                   # モック モジュール定義
│   └── mocks/                     # file_system_mock / archive_mock / service_mock /
│                                  #   job_ui_mock / ui_mock
├── utils/windows.rs                # Win32 共通ユーティリティ
├── main.rs                         # エントリーポイント
├── lib.rs                          # ライブラリクレートルート
├── logging.rs                      # ログ設定・初期化
├── application.rs / domain.rs / infrastructure.rs / presentation.rs / tests.rs / utils.rs # 各層モジュール定義
```

---

## 2. 各層の責務

### Domain層 (`src/domain/`)

**純粋な Rust コードで構成されるビジネスロジック層。外部依存を持たない。**

| モジュール            | 責務                                                                   |
| --------------------- | ---------------------------------------------------------------------- |
| `file_system.rs`      | `FileSystem` トレイト、`FileItem`、`FileType` などのコアデータ型を定義 |
| `virtual_path.rs`     | 物理パス・アーカイブ内パス・各クラウド URL を統一的に扱う `VirtualPath` 型（`virtual_path/` に parser/ops/display/url_normalizer を分割） |
| `archive_provider.rs` | アーカイブ操作のための `ArchiveProvider` トレイトと拡張子判定          |
| `auth.rs`             | 認証関連のドメインモデル（アカウント種別・トークン等）                  |
| `onedrive_models.rs` / `sharepoint_models.rs` | OneDrive / SharePoint の API レスポンスモデル          |
| `job_ui.rs`           | ジョブから UI への通知を抽象化するトレイト                            |
| `config.rs`           | 設定データのドメインモデル (`WindowConfig` 等)                         |
| `error.rs`            | 統一エラー型 `AppError` と i18n メッセージキーマッピング               |

---

### Application層 (`src/application/`)

**ユースケースを実装するアプリケーションサービス層。Domain 層に依存。**

| モジュール                     | 責務                                                                                                                                 |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------ |
| `navigator.rs`                 | ディレクトリ移動、親・子フォルダへのナビゲーションロジック。`navigator/` に router（パス種別ごとの FileSystem 選択）・path_resolver・cloud_file_systems・navigation_history・sharing_url_resolver を分割 |
| `job_manager.rs`               | ファイル操作を `FileJob`（操作ごとのジョブ）として実体化し、`JobId` を払い出して実行・状態追跡する `JobManager`。専用の STA バックグラウンドスレッドで実行され、UI のフリーズを回避する。詳細: [`architecture/file_operation_jobs.md`](architecture/file_operation_jobs.md) |
| `history_manager.rs`           | 履歴（前へ/次へ）の管理。フォルダ履歴の永続化に対応。                                                                                |
| `auth_service.rs`              | OAuth 認証フロー・トークン取得/更新のユースケース                                                                                    |
| `item_model.rs` / `tree_item_model.rs` | リスト/ツリービュー用のアイテムモデル（UI ビューに供給するデータモデル）                                                     |
| `roles_updater.rs`             | 可視範囲のロール（アイコン等）解決を更新する                                                                                          |
| `registered_folder_manager.rs` | 登録フォルダー（ブックマーク）の管理。詳細: [`specs/operations/registered_folders.md`](specs/operations/registered_folders.md) |
| `smb_connection_service.rs`    | SMB 接続のユースケース                                                                                                                |

### 非同期ファイル操作アーキテクチャ

ファイル操作は UI スレッド（メインスレッド）をブロックしないよう、以下のフローで実行されます。

1.  **Request**: ユーザー操作 -> `CommandHandler` -> `JobManager` へジョブ送信 (`crossbeam_channel`)
2.  **Worker Thread**: `JobManager` 内部の STA スレッドがジョブを受信し `FileJob::execute()` を実行
3.  **Execution**: `IFileOperation` (Win32 API) を使用してファイル操作を実行
4.  **Notification**: 完了または進捗を `PostMessageW` でメインウィンドウへ通知
5.  **Update UI**: メインウィンドウがメッセージを受け取り、UI を更新（リスト再読み込み等）

---

### Infrastructure層 (`src/infrastructure/`)

**外部システム（ファイルシステム、設定ファイル等）との接続を担う。Domain 層のトレイトを実装。**

| モジュール                                  | 責務                                                         |
| ------------------------------------------- | ------------------------------------------------------------ |
| `local_filesystem.rs`                       | `FileSystem` トレイトの Windows ローカルファイルシステム実装 |
| `archive_filesystem.rs`                     | `FileSystem` トレイトのアーカイブファイルシステム実装（読み取り専用） |
| `zip_provider.rs` 他 `*_provider.rs`        | `ArchiveProvider` 実装。ZIP / RAR / 7z / tar 系 / gz / xz / zst / lz4 / CAB / ISO / LZH に対応。詳細: [`development/archive_providers.md`](development/archive_providers.md) |
| `sharepoint_filesystem.rs` / `onedrive_filesystem.rs` / `google_drive_filesystem.rs` / `dropbox_filesystem.rs` / `box_filesystem.rs` | クラウドストレージの `FileSystem` 実装。実装ガイド: [`development/cloud_storage_providers.md`](development/cloud_storage_providers.md)／個別仕様: [SharePoint](specs/filesystem/sharepoint.md) / [OneDrive](specs/filesystem/onedrive.md) / [Google Drive](specs/filesystem/google_drive.md) / [Dropbox](specs/filesystem/dropbox.md) / [Box](specs/filesystem/box.md) |
| `connection_filesystem.rs` (`connection_filesystem/`) | 接続型（非HTTP）プロトコル FS の共通基盤（`ConnectionFileSystem<P>` + `ConnectionPool<P>`）。SFTP/FTP 等のセッション/接続プール/再接続を集約。新 FS の基盤選択と最低要件: [`development/filesystem_requirements.md`](development/filesystem_requirements.md) |
| `smb_filesystem.rs`                         | SMB（ネットワーク共有）の `FileSystem` 実装                   |
| `shell_filesystem.rs`                       | シェルネームスペース（PC / ごみ箱等）の `FileSystem` 実装     |
| `auth.rs` (`auth/`)                         | DPAPI トークン保存（`dpapi_token_storage`）と OAuth トークン提供（`oauth_token_provider`） |
| `chunk_uploader.rs` / `upload_config.rs`    | クラウド向け分割アップロード。詳細: [`specs/operations/chunk_upload.md`](specs/operations/chunk_upload.md) |
| `directory_watcher.rs`                      | ローカルフォルダーの外部変更監視。詳細: [`architecture/directory_watcher.md`](architecture/directory_watcher.md) |
| `http_client.rs` / `graph_api_utils.rs`     | HTTP クライアントと Microsoft Graph API ユーティリティ       |
| `config_repository.rs` / `config_migration.rs` / `smb_connection_repository.rs` | 設定・SMB 接続情報の永続化。設定スキーマのバージョニングと移行: [`development/config_migration.md`](development/config_migration.md) |
| `filetime_utils.rs`                         | ファイル日時のフォーマット・変換ユーティリティ               |
| `i18n.rs`                                   | 国際化（多言語対応）の初期化と管理                           |

#### local_filesystem サブモジュール (`src/infrastructure/local_filesystem/`)

`LocalFileSystem` の実装は責務ごとにサブモジュールに分割されています。

| モジュール      | 責務                                         |
| --------------- | -------------------------------------------- |
| `query.rs`      | ディレクトリ一覧取得・ファイル情報読み取り   |
| `crud.rs`       | ファイル/フォルダの作成・リネーム・削除      |
| `transfer.rs`   | ファイルのコピー・移動操作                   |
| `archive.rs`    | アーカイブ関連操作                           |
| `validation.rs` | ファイル名バリデーション（予約語チェック等） |
| `tests.rs`      | LocalFileSystem のユニットテスト             |

---

### Presentation層 (`src/presentation/`)

**Win32 API を使用した UI 層。ユーザー操作を受け取り、Application 層を呼び出す。**

#### windows/
| モジュール                   | 責務                                                     |
| ---------------------------- | -------------------------------------------------------- |
| `main_window.rs`             | メインウィンドウのメッセージループとイベントハンドリング |
| `main_window_initializer.rs` | ウィンドウとコンポーネントの初期化                       |
| `main_window_layout.rs`      | ウィンドウサイズ変更時のレイアウト計算                   |
| `main_window_actions.rs`     | ファイル操作・ナビゲーションなどのアクション実行         |
| `window_state.rs`            | ウィンドウの状態管理（フォーカス、選択、テーマ等）       |
| `listview_notify_handler.rs` | ListView からの通知処理                                  |
| `treeview_notify_handler.rs` | TreeView からの通知処理                                  |
| `pane_layout.rs`             | ペインレイアウト計算（`single` / `dual`）                |
| `file_operation_notifier.rs` | ファイル操作の進捗/完了通知                              |
| `job_ui_delegate.rs`         | `JobUi` トレイトの UI 側実装（ジョブ→UI 反映）           |

##### main_window/ サブモジュール
| モジュール        | 責務                                         |
| ----------------- | -------------------------------------------- |
| `app_messages.rs` | アプリケーション固有のカスタムメッセージ処理 |
| `input.rs`        | マウス・キーボード入力イベント処理           |
| `layout.rs`       | ウィンドウレイアウト処理                     |
| `lifecycle.rs`    | ウィンドウの初期化・終了ライフサイクル管理   |

##### window_state/ サブモジュール
| モジュール                       | 責務                                 |
| -------------------------------- | ------------------------------------ |
| `state.rs`                       | コア状態（`WindowState` 構造体）定義 |
| `initialization.rs`              | ウィンドウ状態の初期化処理           |
| `pane_manager.rs` / `pane_controller.rs` | ペイン（左右パネル）管理・制御 |
| `tab.rs`                         | タブ状態管理                         |
| `layout_state.rs` / `layout_controller.rs` | レイアウト状態管理・制御     |
| `theme_state.rs`                 | テーマ状態管理                       |
| `ui_components.rs`               | UIコンポーネント参照管理             |
| `search_controller.rs` / `search_state.rs` | インクリメンタルサーチ制御・状態 |
| `tree_controller.rs` / `tree_view_state.rs` | ツリービュー制御・状態      |
| `file_operation_controller.rs`   | ファイル操作の制御（`file_operation_controller/` に context / folder_registration / operations を分割） |
| `file_operation_logic.rs`        | ファイル操作の内部ロジック           |
| `file_execute_controller.rs`     | ファイル実行（開く）制御             |
| `file_ops_properties.rs`         | プロパティ操作状態管理               |

#### components/
| モジュール              | 責務                                                       |
| ----------------------- | ---------------------------------------------------------- |
| `specs.rs`              | `ListViewOperation` / `TreeViewOperation` 等のビュー操作トレイトと DPI 対応サイズ定数 |
| `view_factory.rs`       | ビュー（リスト/ツリー）生成ファクトリ                      |
| `address_bar.rs`        | アドレス入力バー                                           |
| `drive_bar.rs`          | ドライブ選択ドロップダウン                                 |
| `toolbar.rs`            | コマンドボタンツールバー                                   |
| `menu.rs` / `menu_builder.rs` | メニューバー                                         |
| `status_bar.rs`         | ステータスバー                                             |
| `cloud_status_icons.rs` | クラウド接続状態アイコン                                   |
| `date_time_field.rs`    | 日時入力欄。自前描画でダークテーマへ追随（`date_time_field/` に model/renderer/state を分割） |
| `pane.rs`               | ペイン管理                                                 |
| `tab_control.rs`        | タブコントロール（`tab_control/` に event_handler/renderer/state を分割） |
| `toast_notification.rs` | トースト通知                                               |

> ファイル一覧・フォルダツリーの実体は Win32 ネイティブの ListView/TreeView ではなく、
> オーナードローで統一実装した `itemviews/`（`ItemListView`）が担う。
> リスト/ツリーの両モードを 1 つのビュー実装でカバーし、`specs.rs` の
> `ListViewOperation` / `TreeViewOperation` トレイト越しに操作される。

#### itemviews/
| モジュール              | 責務                                                       |
| ----------------------- | ---------------------------------------------------------- |
| `item_list_view.rs`     | `ItemListView` 本体。リスト/ツリー両モードのオーナードロー描画 |
| `columns.rs`            | 列レジストリ（`ColumnDef` テーブル）。列種・行の描画属性の拡張基盤。詳細: [`development/columns_and_roles.md`](development/columns_and_roles.md) |
| `controller.rs`         | 入力イベント・状態制御                                     |
| `layouter.rs`           | 行・列のレイアウト計算                                     |
| `selection_manager.rs`  | 複数選択・選択状態の管理                                   |

#### panels/
| モジュール              | 責務                                                       |
| ----------------------- | ---------------------------------------------------------- |
| `address_bar_panel.rs`  | アドレスバーを内包するサイドバー Panel                     |
| `tree_view_panel.rs`    | ツリービューを内包するサイドバー Panel                     |

#### dialogs/
| モジュール                                            | 責務                                               |
| ----------------------------------------------------- | -------------------------------------------------- |
| `dialog_helper.rs` / `control_builder.rs` / `handler.rs` / `service.rs` / `layout_constants.rs` | ダイアログ共通基盤（センタリング・コントロール生成・共通処理） |
| `file_operation_dialog.rs`                            | コピー/移動/削除時のパス入力ダイアログ             |
| `file_progress_dialog.rs`                             | ファイル操作の進捗ダイアログ                       |
| `delete_confirm_dialog.rs` / `overwrite_confirm_dialog.rs` | 削除/上書きの確認ダイアログ                   |
| `property_dialog.rs`                                  | ファイルプロパティ表示ダイアログ。詳細: [`specs/ui/dialogs/properties.md`](specs/ui/dialogs/properties.md) |
| `timestamp_dialog.rs`                                 | タイムスタンプ変更ダイアログ。詳細: [`specs/ui/dialogs/properties.md`](specs/ui/dialogs/properties.md) |
| `settings_dialog.rs` (`settings_dialog/`)             | 設定ダイアログ（外観/表示/フォント/言語/テーマ/ブックマークの各パネル） |
| `auth_dialog.rs`                                      | OAuth 認証ダイアログ                               |
| `cloud_connections_dialog.rs` / `cloud_connection_edit_dialog.rs` | クラウド接続の一覧・編集                |
| `sharepoint_site_dialog.rs`                           | SharePoint サイト入力ダイアログ                    |
| `smb_connect_dialog.rs` / `smb_connections_dialog.rs` | SMB 接続入力・一覧ダイアログ                       |
| `registered_folder_dialog.rs`                         | 登録フォルダー（ブックマーク）編集ダイアログ       |

#### keyboard/
| モジュール       | 責務                                       |
| ---------------- | ------------------------------------------ |
| `handler.rs`     | キーイベントハンドラ（エントリーポイント） |
| `handlers/`      | フォーカス対象別ハンドラ（global / list_view / tree_view / address_bar） |
| `key_mapping.rs` | キーコード→定数名マッピング                |
| `constants.rs`   | キーコード定数                             |
| `navigation.rs`  | ナビゲーション系キー処理                   |
| `file_ops.rs`    | ファイル操作系キー処理                     |
| `search.rs`      | インクリメンタルサーチ                     |
| `view_mode.rs`   | 表示モード切替                             |
| `tab_ops.rs`     | タブ操作系キー処理                         |
| `tree_ops.rs`    | ツリービュー操作系キー処理                 |

#### command_handler/ サブモジュール
| モジュール      | 責務                         |
| --------------- | ---------------------------- |
| `navigation.rs`        | ナビゲーション系コマンド処理 |
| `file_ops.rs`          | ファイル操作系コマンド処理   |
| `view.rs`              | 表示系コマンド処理           |
| `control.rs`           | アプリ制御系コマンド処理     |
| `network.rs`           | ネットワーク/クラウド接続系コマンド処理 |
| `auth_orchestrator.rs` | OAuth 認証フローのオーケストレーション |
| `tests.rs`             | コマンドハンドラのテスト     |

#### その他
| モジュール            | 責務                         |
| --------------------- | ---------------------------- |
| `command_handler.rs`    | コマンドハンドラ本体         |
| `key_event_filter.rs`   | キーイベントのフィルタリング |
| `keyboard_handler.rs`   | キーボードハンドラ統合       |
| `theme.rs`              | テーマ管理（配色）。詳細: [`specs/ui/theme.md`](specs/ui/theme.md) |
| `dark_mode.rs`          | ダークモードの判定・適用。詳細: [`specs/ui/theme.md`](specs/ui/theme.md) |
| `icon_helper.rs`        | ファイルアイコン取得         |
| `image_loader.rs`       | SVG/画像のロードと描画       |
| `error_notification.rs` | エラー通知の表示             |
| `utils.rs`              | プレゼンテーション層ユーティリティ |
| `constants.rs`          | 定数定義（メッセージオフセット・レイアウト・タイマー等） |

---

## 3. 依存ルール

```
┌─────────────────────────────────────────────────────────────┐
│                      Presentation                            │
│    (Win32 API, UI Components)                               │
├─────────────────────────────────────────────────────────────┤
│                      Application                             │
│    (ユースケース実装)                                          │
├─────────────────────────────────────────────────────────────┤
│                        Domain                                │
│    (純粋 Rust, 外部依存なし)                                    │
├─────────────────────────────────────────────────────────────┤
│                     Infrastructure                           │
│    (Win32 API, ファイルシステム, 設定ファイル)                    │
└─────────────────────────────────────────────────────────────┘

依存方向: 上 → 下 （上位層は下位層に依存可能）
例外: Infrastructure 層は Domain 層のトレイトを実装するため、Domain 層に依存
```

### 依存の原則

1. **Domain 層は他のどの層にも依存しない**
2. **Application 層は Domain 層にのみ依存**
3. **Infrastructure 層は Domain 層のトレイトを実装**
4. **Presentation 層は Application 層と Infrastructure 層を組み合わせて使用**

---

## 4. 主要なデータフロー

### ファイル一覧取得

```mermaid
sequenceDiagram
    participant UI as Presentation<br/>(ListView)
    participant Nav as Application<br/>(Navigator)
    participant FS as Domain<br/>(FileSystem trait)
    participant Local as Infrastructure<br/>(LocalFileSystem)

    UI->>Nav: navigate_to(path)
    Nav->>FS: list_directory(path)
    FS->>Local: 実装を呼び出し
    Local-->>FS: Vec<FileItem>
    FS-->>Nav: Vec<FileItem>
    Nav-->>UI: 表示データ
```

### キーボードコマンド実行

```mermaid
sequenceDiagram
    participant WndProc as main_window.rs
    participant Handler as command_handler.rs
    participant State as window_state.rs
    participant Service as job_manager.rs

    WndProc->>Handler: handle_key_event(key)
    Handler->>State: 状態取得
    State-->>Handler: 選択ファイル等
    Handler->>Service: execute_operation()
    Service-->>Handler: Result
    Handler->>State: UI更新
```

---

## 5. テスト戦略

テスト方針・テスト種別・テスト関連ファイルについては [開発者ガイド](development/guide.md) を参照してください。

---

## 6. 追加リソース

- [概要](overview.md) - プロジェクト概要・ビルド手順
- [機能仕様](specs/features.md) - ファイルシステム対応・実行モデル等
- [UI仕様](specs/ui/components.md) - ウィンドウ構成・コンポーネント仕様
- [コマンド仕様](specs/operations/commands.md) - 各コマンドの意味・動作仕様
- [キーバインド](specs/operations/keyboard.md) - キーボードショートカット一覧
- [開発者ガイド](development/guide.md) - コーディング規約・テスト戦略
- [TODO](development/todo.md) - 未実装機能一覧

---

## 7. 現状 (Current Status)

*   **TODO/FIXME**: 残存する `TODO` コメントは 3 件（いずれもプロパティ/タイムスタンプ周辺の未配線処理。`file_ops_properties.rs` の属性適用・`handle_show_path_attributes`、`keyboard/tree_ops.rs` のタイムスタンプ呼び出し）。詳細: [`specs/ui/dialogs/properties.md`](specs/ui/dialogs/properties.md)。`FIXME` は 0 件。
*   **モジュール構成**: 全てのモジュールは `mod.rs` を使用しない新しいスタイルに移行済みです。
