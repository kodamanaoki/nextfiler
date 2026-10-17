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
        Components["components/ + itemviews/"]
        Dialogs["dialogs/"]
        Keyboard["keyboard/"]
    end

    subgraph Application["Application層 (ユースケース)"]
        Navigator["navigator.rs (FileSystemRouter / SchemeProvider レジストリ)"]
        JobManager["job_manager.rs"]
        HistoryManager["history_manager.rs"]
    end

    subgraph Domain["Domain層 (ビジネスロジック)"]
        FileSystem["file_system.rs (FileSystem + ケイパビリティ・トレイト)"]
        Watcher["watcher.rs (WatchableFileSystem)"]
        VirtualPath["virtual_path.rs"]
        ArchiveProvider["archive_provider.rs"]
        Config["config.rs"]
        AppError["error.rs"]
    end

    subgraph Infrastructure["Infrastructure層 (外部依存)"]
        LocalFileSystem["local_filesystem.rs"]
        ArchiveFileSystem["archive_filesystem.rs + *_provider.rs"]
        CloudFileSystem["rest_cloud_filesystem / graph_filesystem (クラウド5サービス)"]
        ConnectionFileSystem["connection_filesystem.rs (SFTP / FTP) / webdav_filesystem.rs"]
        ShellFileSystem["shell_filesystem.rs (+ smb_filesystem.rs は接続管理のみ)"]
        PseudoFileSystem["*_root_filesystem.rs / search_filesystem.rs (疑似FS)"]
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
│   ├── auth_services.rs           # サービス種別 → AuthService の保管庫
│   ├── batch_rename.rs            # 一括リネームのヘッドレス中核（ルール適用・衝突検出）
│   ├── folder_compare.rs          # 2ペイン間のフォルダー比較判定
│   ├── folder_sync.rs             # フォルダー同期（再帰走査と差分の転送化）
│   ├── history_manager.rs         # 履歴（前へ/次へ）管理・永続化
│   ├── item_condition.rs          # 名前＋メタデータ条件の照合（即時フィルター・タグ自動付与ルール共用）
│   ├── item_model.rs              # リストビュー用アイテムモデル（ItemModel）
│   ├── job_manager.rs             # ファイル操作ジョブの管理（JobManager）
│   ├── job_manager/jobs.rs        # 操作ごとの FileJob 実装
│   ├── job_manager_test/          # JobManager の各種テスト（クロスFS・競合解決等）
│   ├── location_alias.rs          # 場所入力のフォルダーエイリアス展開規則（`/名前` `/$ラベル` `~`、#1461）
│   ├── mark_pattern.rs            # パターンマークの入力書式（スイッチ）。正規表現の解析は NameMatcher へ委譲
│   ├── navigator.rs               # ナビゲーションロジック本体
│   ├── navigator/                 # filesystem_router / scheme_provider / scheme_registry /
│   │                              #   path_resolver / cloud_file_systems / ancestry /
│   │                              #   navigation_history / sharing_url_resolver
│   ├── pinned_folder_manager.rs   # 「ピン留め」セクションのピン一覧管理
│   ├── preview.rs                 # プレビュー描画基盤の抽象層（Win32 非依存）
│   ├── registered_folder_manager.rs # 登録フォルダー（ブックマーク）管理
│   ├── roles_updater.rs           # 可視範囲のロール（アイコン等）解決の更新
│   ├── smb_connection_service.rs  # SMB 接続のユースケース
│   ├── tree_item_model.rs         # ツリービュー用アイテムモデル
│   ├── unique_name.rs             # 生成物の一意名解決（`New File (2)` 等）
│   └── web_open.rs                # クラウド項目を Office / ブラウザーのどちらで開くかの振り分け
├── domain/                         # ドメイン層
│   ├── archive_provider.rs        # ArchiveProvider トレイト・ArchiveEntry・拡張子判定
│   ├── auth.rs                    # 認証関連ドメインモデル
│   ├── cloud_web_url.rs           # クラウド項目 → ブラウザー用 Web URL の変換
│   ├── config.rs                  # 設定データモデル
│   ├── connection_profile.rs      # 接続プロファイル（SFTP/FTP/WebDAV）と永続化トレイト
│   ├── connection_provider.rs     # 接続型FS のプロトコル固有点を切り出すトレイト
│   ├── credential.rs              # 資格情報モデル（Credential）と CredentialStore トレイト
│   ├── drop_target.rs             # ドロップ可否判定（D&D とメニュー操作で共用）
│   ├── error.rs                   # AppError 統一エラー型
│   ├── file_name.rs               # ファイル名の分解規則（語幹と拡張子の境界）
│   ├── file_system.rs             # FileSystem トレイト・ケイパビリティ群・FileItem 等コアデータ型
│   ├── fs_boundary_path.rs        # FS 境界パスへの子名連結規約
│   ├── internet_shortcut.rs       # `.url` の解釈（純粋部分）
│   ├── job_ui.rs                  # ジョブ→UI 通知の抽象
│   ├── link.rs                    # リンク作成の種別（LinkMode / LinkKind）と相対パス計算
│   ├── name_matcher.rs            # 表示名の照合規則（即時フィルター・パターン一括マーク・検索の term 共用）
│   ├── named_presets.rs           # 名前付き登録一覧の作法（一括リネーム・パターンマーク共用）
│   ├── office_uri.rs              # Office URI スキーム（`ms-excel:` 等）の組み立て
│   ├── onedrive_models.rs         # OneDrive API モデル
│   ├── search_backend.rs          # 検索バックエンドのプロバイダーレジストリ
│   ├── sharepoint_models.rs       # SharePoint API モデル
│   ├── shell_new.rs               # 「新規作成」テンプレートのモデル
│   ├── shortcut.rs                # `.lnk` / `.url` のリンク先解決の抽象
│   ├── virtual_path.rs            # 物理/アーカイブ/クラウド統一パス型 本体
│   ├── virtual_path/              # parser / ops / display / url_normalizer /
│   │                              #   search_query / wsl / tests
│   ├── watcher.rs                 # 変更監視のケイパビリティ抽象（WatchableFileSystem）
│   └── wildcard.rs                # ワイルドカードパターン → 正規表現の共通変換
├── infrastructure/                 # インフラストラクチャ層
│   ├── local_filesystem.rs        # LocalFileSystem 本体
│   ├── local_filesystem/          # query / crud / transfer / archive / validation /
│   │                              #   progress_sink / shell_action / win32_error_codes / tests
│   ├── archive_filesystem.rs      # アーカイブFS 実装（物理書庫の ZIP のみ書き込み可）
│   ├── zip_provider.rs            # ZIP 形式
│   ├── zip_edit.rs                # ZIP 書庫の編集合成器（#1477。触らないエントリは元のバイト範囲のまま写す）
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
│   ├── cloud_primitives.rs        # クラウドFS 共通プリミティブ（ストリーミングDL 等）
│   ├── rest_cloud_filesystem.rs   # 簡易REST三種の共通基盤（RestCloudFileSystem + CloudProvider）
│   ├── graph_filesystem.rs        # Graph 双子の共通基盤（+ download / upload / writer）
│   ├── sharepoint_filesystem.rs   # SharePoint 固有点（+ models / sharing / tests）
│   ├── onedrive_filesystem.rs     # OneDrive 固有点（+ tests）
│   ├── google_drive_filesystem.rs # Google Drive 固有点（+ models/provider/reader/writer）
│   ├── dropbox_filesystem.rs      # Dropbox 固有点（+ models/provider/reader/writer）
│   ├── box_filesystem.rs          # Box 固有点（+ models/provider/reader/writer）
│   ├── connection_filesystem.rs   # 接続型（非HTTP）FS の共通基盤（+ pool / mock）
│   ├── sftp_filesystem.rs         # SFTP FS（+ session/transfer/host_key/repository 等）
│   ├── ftp_filesystem.rs          # FTP/FTPS FS（+ session/transfer/repository 等）
│   ├── webdav_filesystem.rs       # WebDAV FS 独立実装（+ client/propfind/digest/transfer 等）
│   ├── smb_filesystem.rs          # SMB 共有の接続管理（+ connection.rs）。FS 実装ではない
│   ├── shell_filesystem.rs        # シェルネームスペース（ごみ箱等）
│   ├── search_filesystem.rs       # 検索結果（`search://`）を供給する疑似 FS
│   ├── tag_aggregate_filesystem.rs # タグの横断集約（`tag://{id}`）を供給する疑似 FS
│   ├── section_root_filesystem.rs # セクション疑似ルート共通実装
│   ├── drives_root_filesystem.rs / cloud_root_filesystem.rs / pinned_root_filesystem.rs /
│   │   wsl_root_filesystem.rs     #   各セクションの子供給（`drives://` 等）
│   ├── onedrive_root_filesystem.rs / sharepoint_root_filesystem.rs # クラウドのトップ/サイト疑似FS
│   ├── auth.rs                    # 認証基盤（+ auth/dpapi_token_storage / oauth_token_provider /
│   │                              #   oauth_callback_page / dpapi_secret_store）
│   ├── credential.rs              # 資格情報・接続プロファイルの永続化（+ credential/ の各実装）
│   ├── dpapi_crypto.rs            # DPAPI 暗号化プリミティブ
│   ├── cert_tofu.rs               # TLS 証明書の TOFU 検証・永続化（FTPS / `davs://`）
│   ├── chunk_uploader.rs          # 分割アップロード
│   ├── upload_config.rs           # 分割アップロード設定
│   ├── directory_watcher.rs       # ローカルフォルダーの外部変更監視
│   ├── volume_labels.rs           # ローカルドライブのボリュームラベル列挙（`/$ラベル`、#1461）
│   ├── http_client.rs             # HTTP クライアント共通基盤
│   ├── graph_api_utils.rs         # Microsoft Graph API ユーティリティ
│   ├── transfer_utils.rs          # クロスFS 転送ユーティリティ
│   ├── fs_boundary.rs             # 接続型 FS 境界のパス呼び出し規約の表明
│   ├── temp_spill.rs              # 仮想FS の実体を一時ファイルへ書き出す共通処理
│   ├── async_utils.rs             # 非同期ヘルパー（async → 同期契約の橋渡し）
│   ├── com_scope.rs               # COM アパートメント初期化の RAII ガード
│   ├── zip_utils.rs               # ZIP 圧縮ユーティリティ
│   ├── preview_resolver.rs        # ネイティブプレビュー解決（WIC / IPreviewHandler）
│   ├── thumbnail.rs               # サムネイル生成（IShellItemImageFactory）
│   ├── system_icon.rs             # システムイメージリストのアイコン索引解決
│   ├── shortcut.rs / internet_shortcut.rs # `.lnk` / `.url` の解決実装
│   ├── shell_new.rs               # 「新規作成」テンプレートの列挙・生成
│   ├── external_open.rs           # 外部アプリ／既定ブラウザーで URI を開く
│   ├── terminal_launch.rs         # ターミナル起動（OS の既定のターミナル アプリに従う）
│   ├── registry.rs                # Windows レジストリ読み取りの共有ラッパ
│   ├── single_instance.rs         # シングルインスタンス化 + 名前付きパイプ IPC（+ pipe / protocol）
│   ├── config_repository.rs / config_migration.rs # config.toml 読み書き・スキーマ移行
│   ├── settings_archive.rs        # 設定一式の書き出し / 読み込み（zip + マニフェスト）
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
│   │   ├── tests.rs               # コマンドハンドラー テスト
│   │   └── view.rs                # 表示系コマンド
│   ├── components/                # UIコンポーネント
│   │   ├── address_bar.rs         # アドレス入力バー
│   │   ├── breadcrumb_bar.rs      # パンくずバー（+ event_handler/renderer/state）
│   │   ├── cloud_status_icons.rs  # クラウド接続状態アイコン
│   │   ├── date_time_field.rs     # 日時入力欄（自前描画）
│   │   ├── drive_bar.rs           # ドライブ選択バー（+ event_handler/layout/renderer/state）
│   │   ├── info_tip.rs            # 項目 hover のインフォチップ
│   │   ├── menu.rs / menu_builder.rs # メニューバー
│   │   ├── omnibar.rs             # Omnibar（統合入力欄）のモード定義
│   │   ├── pane.rs                # ペイン管理
│   │   ├── preview_host.rs        # プレビュー描画ホスト（+ handler_session: IPreviewHandler のワーカー）
│   │   ├── specs.rs               # ビュー操作トレイト・DPI 対応サイズ定数
│   │   ├── status_bar.rs          # ステータスバー
│   │   ├── tab_control.rs         # タブコントロール（+ event_handler/renderer/state）
│   │   ├── toast_notification.rs  # トースト通知
│   │   ├── toolbar.rs             # コマンドバー（+ commands/event_handler/renderer/state）
│   │   ├── tooltip.rs             # 矩形単位のツールチップ
│   │   └── view_factory.rs        # ビュー生成ファクトリ
│   ├── itemviews/                 # オーナードロー統一ビュー基盤
│   │   ├── item_list_view.rs      # ItemListView 本体（リスト/ツリー両モード）
│   │   ├── item_list_view/        # renderer / input / dnd / inline_edit / node_ops /
│   │   │                          #   placeholder / ports / selection_ops / view_ops
│   │   ├── columns.rs             # 列レジストリ（ColumnDef テーブル）
│   │   ├── controller.rs          # 入力・状態制御
│   │   ├── layouter.rs            # 行・列レイアウト計算
│   │   ├── selection_manager.rs   # 選択状態管理
│   │   ├── clipboard.rs           # クリップボード連携（+ file_group / path_text）
│   │   ├── drag_source.rs / external_drop_target.rs # D&D の送り出し・受け取り
│   │   ├── virtual_data_object.rs # 仮想FS からの遅延レンダリングドラッグ（+ collect）
│   │   ├── shell_binding.rs / shell_context_menu.rs # シェル COM 連携・コンテキストメニュー
│   │   └── thumbnail_cache.rs     # ビュー側サムネイル LRU キャッシュ
│   ├── panels/                    # サイドバー Panel 共通基底
│   │   ├── address_bar_panel.rs   # アドレスバー Panel
│   │   └── tree_view_panel.rs     # ツリービュー Panel
│   ├── dialogs/                   # ダイアログ
│   │   ├── auth_dialog.rs         # 認証ダイアログ
│   │   ├── cloud_connections_dialog.rs / cloud_connection_edit_dialog.rs # クラウド接続管理
│   │   ├── sharepoint_site_dialog.rs # SharePoint サイト入力
│   │   ├── smb_connect_dialog.rs / smb_connections_dialog.rs # SMB 接続
│   │   ├── sftp_connect_dialog.rs / ftp_connect_dialog.rs / webdav_connect_dialog.rs # 接続型FS
│   │   ├── settings_dialog.rs     # 設定ダイアログ（+ settings_dialog/category/ パネル群）
│   │   ├── registered_folder_dialog.rs # 登録フォルダー編集
│   │   ├── file_operation_dialog.rs  # コピー/移動/削除パス入力
│   │   ├── file_progress_dialog.rs   # ファイル操作進捗
│   │   ├── delete_confirm_dialog.rs / overwrite_confirm_dialog.rs # 確認ダイアログ
│   │   ├── batch_rename_dialog.rs # 一括リネーム
│   │   ├── folder_compare_dialog.rs / sync_preview_dialog.rs # フォルダー比較・同期プレビュー
│   │   ├── property_dialog.rs     # ファイルプロパティ表示
│   │   ├── timestamp_dialog.rs    # タイムスタンプ変更
│   │   ├── control_builder.rs / dialog_helper.rs / dialog_theme.rs / handler.rs /
│   │   │   service.rs / layout_constants.rs / modal_parent.rs # 共通基盤
│   ├── keyboard/                  # キーボード入力処理
│   │   ├── binding.rs             # キー束縛テーブル（BINDINGS。+ parse / merge）
│   │   ├── constants.rs           # キーコード定数
│   │   ├── handler.rs             # キーイベントハンドラー（エントリーポイント）
│   │   ├── handlers/              # global / list_view / tree_view / address_bar /
│   │   │                          #   command_input / filter_input 別ハンドラー
│   │   ├── key_mapping.rs         # キーコード→定数マッピング
│   │   ├── navigation.rs / search.rs / tab_ops.rs # 系統別のキー処理
│   ├── windows/                   # ウィンドウ管理
│   │   ├── main_window.rs         # メインウィンドウ本体
│   │   ├── shared_services.rs     # プロセス単位の共有サービス群（#798）
│   │   ├── window_registry.rs     # 開いている窓の台帳（#798）
│   │   ├── ui_thread.rs           # OLE/GDI+ 初期化とメッセージループ（#798）
│   │   ├── main_window/           # app_message / app_messages / input / layout / lifecycle
│   │   ├── main_window_actions.rs / main_window_initializer.rs / main_window_layout.rs
│   │   ├── pane_layout.rs         # ペインレイアウト（+ single / dual）
│   │   ├── file_operation_notifier.rs # ファイル操作通知
│   │   ├── job_ui_delegate.rs     # JobUi トレイトの UI 側実装
│   │   ├── listview_notify_handler.rs / treeview_notify_handler.rs # 通知処理
│   │   ├── window_state.rs        # ウィンドウ状態管理本体
│   │   └── window_state/          # state / 各種 controller / tab / search / tree など（後述）
│   ├── command_handler.rs         # コマンドハンドラー本体
│   ├── command_registry.rs        # コマンドの単一レジストリ（メニュー/コマンドバー共用）
│   ├── breadcrumb.rs              # パンくずセグメントの生成
│   ├── location_alias_sources.rs  # フォルダーエイリアス展開へ実機の情報（登録一覧・既知フォルダー・ボリューム）を差し込む供給元
│   ├── components.rs / dialogs.rs / keyboard.rs / windows.rs / itemviews.rs / panels.rs # モジュール定義
│   ├── constants.rs               # 定数定義（レイアウト・タイマー等）
│   ├── dark_mode.rs               # ダークモード判定・適用
│   ├── theme.rs                   # テーマ管理（配色。+ color_tokens / typography）
│   ├── icon_helper.rs             # ファイルアイコン取得・アプリアイコン（#2193）
│   ├── image_loader.rs            # SVG/画像のロードと描画
│   ├── glyph_icon.rs              # Segoe Fluent Icons グリフ → HICON
│   ├── gdiplus.rs                 # GDI+ による角丸のアンチエイリアス描画
│   ├── glass_buffer.rs            # Mica 延長フレーム上の 32bpp DIB バックバッファ
│   ├── paint.rs                   # GDI の半透明合成ヘルパー
│   ├── text_draw.rs               # `DrawTextW` の共通ラッパー
│   ├── text_ellipsis.rs           # 拡張子を残す中間省略（名前列・グリッドのラベルの切り詰め）
│   ├── error_notification.rs      # エラー通知
│   ├── key_event_filter.rs        # キーイベントのフィルター処理
│   ├── keyboard_handler.rs        # キーボードハンドラー統合
│   └── utils.rs                   # プレゼンテーション層ユーティリティ
├── tests/                          # 共通テストモック
│   ├── mocks.rs                   # モック モジュール定義
│   └── mocks/                     # file_system_mock / archive_mock / service_mock /
│                                  #   job_ui_mock / ui_mock / chunk_strategy_mock
├── utils/windows.rs                # Win32 共通ユーティリティ
├── main.rs                         # エントリーポイント
├── lib.rs                          # ライブラリクレートルート
├── logging.rs                      # ログ設定・初期化
├── application.rs / domain.rs / infrastructure.rs / presentation.rs / tests.rs / utils.rs # 各層モジュール定義
```

---

## 3. 各層の責務

### Domain層 (`src/domain/`)

**純粋な Rust コードで構成されるビジネスロジック層。外部依存を持たない。**

| モジュール            | 責務                                                                   |
| --------------------- | ---------------------------------------------------------------------- |
| `file_system.rs`      | `FileSystem` トレイトと**ケイパビリティ・トレイト群**（後述）、`FileItem`、`FileType` などのコアデータ型を定義 |
| `watcher.rs`          | 変更監視のケイパビリティ抽象 `WatchableFileSystem` / `DirectoryWatch`（#693）。詳細: [`architecture/directory_watcher.md`](architecture/directory_watcher.md) |
| `virtual_path.rs`     | 物理パス・アーカイブ内パス・各クラウド URL を統一的に扱う `VirtualPath` 型（`virtual_path/` に parser/ops/display/url_normalizer/search_query/wsl を分割） |
| `archive_provider.rs` | アーカイブ操作のための `ArchiveProvider` トレイトと拡張子判定          |
| `file_name.rs`        | 「どこからが拡張子か」の単一規則 `split_stem_ext`。一括リネーム（#43）の拡張子保持と、名前列・グリッドのラベルの中間省略（#1470 / #1554）が共有する |
| `search_backend.rs`   | 検索（`search://`）バックエンドのプロバイダーレジストリ（#886）           |
| `fs_resolver.rs`      | ロケーション → `FileSystem` の解決口 `LocationFileSystemResolver`（#652 / #1318 / #2138）。合成ビュー（検索の起点・タグ集約の項目）とタグ掃除（背景スレッドでキーごと）が application 層のスキームレジストリへ戻るための一方向のトレイト。実在の門番を持たない `resolve_location_unverified` を併せ持つ（タグ集約の項目とタグ掃除はこちら。門番つきは検索の起点だけ、#2142）。走査 1 回の中だけ同じ書庫の FS を共有する `ScopedLocationResolver`（#2146）もここ |
| `tag.rs`              | ファイルタグ（#641 / #1317）のモデル `Tag` / `TagId` / `TagColor` と保持口 `TagStore`。詳細: [`specs/ui/tags.md`](specs/ui/tags.md) |
| `auth.rs`             | 認証関連のドメインモデル（アカウント種別・トークン等）                  |
| `credential.rs` / `connection_profile.rs` | 資格情報 `Credential` と接続プロファイル `ConnectionProfile`、およびその永続化トレイト（`CredentialStore` / `ConnectionProfileStore`） |
| `connection_provider.rs` | 接続型（非HTTP）FS のプロトコル固有点を切り出すトレイト（#890）      |
| `onedrive_models.rs` / `sharepoint_models.rs` | OneDrive / SharePoint の API レスポンスモデル          |
| `shortcut.rs` / `internet_shortcut.rs` | `.lnk` / `.url` のリンク先解決の抽象と `.url` の解釈（#1054 / #1055） |
| `office_uri.rs` / `cloud_web_url.rs` | Office URI（`ms-excel:` 等）の組み立てと、クラウド項目 → ブラウザー用 Web URL の変換（#857 / #858） |
| `shell_new.rs`        | シェルの「新規作成」テンプレートのモデル（#884）                       |
| `link.rs`             | リンク作成の種別（利用者が選ぶ `LinkMode` と FS に頼む `LinkKind`）と、シンボリックリンクを相対形で保存するための相対パス計算（#1342） |
| `drop_target.rs`      | ドロップ可否判定（D&D とメニュー経由のコピー/移動で共用）              |
| `fs_boundary_path.rs` | FS 境界のディレクトリパスへ子の名前を連結する規約（#1079）             |
| `job_ui.rs`           | ジョブから UI への通知を抽象化するトレイト                            |
| `config.rs`           | 設定データのドメインモデル (`WindowConfig` 等)                         |
| `named_presets.rs`    | 名前付き登録一覧の作法（空名は登録しない・同名はその位置のまま上書き・並び順は保存順）。一括リネーム（#1452）とパターンマーク（#1487）のプリセットが**器は別のまま**共有する |
| `name_matcher.rs` / `wildcard.rs` | 表示名の照合規則（即時フィルター・パターン一括マーク・検索の term で共用、#2217 で domain へ）とワイルドカード → 正規表現の変換。`m/…/` の正規表現（#1444）の読み手もここ 1 か所 |
| `error.rs`            | 統一エラー型 `AppError` と i18n メッセージキーマッピング               |

#### ケイパビリティ・トレイト（能力ベース設計）

`FileSystem` は**読み取りの最小契約**だけを持ち、それ以外の能力は個別のトレイトへ切り出されている。
FS はサポートする能力だけを実装し、`FileSystem` 側のアクセサをオーバーライドして自身を返す。
アクセサの既定はいずれも `None` で、**呼び出し側は `None` を「その能力が無い」として扱い、
フォールバックするか操作を弾く**（#695 で `WritableFileSystem` へ統合、#693 で監視を能力化）。

| ケイパビリティ            | アクセサ                | 実装する FS                             | `None` のときの扱い                       |
| ------------------------- | ----------------------- | --------------------------------------- | ----------------------------------------- |
| `WritableFileSystem`      | `as_writable()`         | ローカル / `GraphFileSystem` / `RestCloudFileSystem` / WebDAV / `ConnectionFileSystem`（SFTP・FTP） / アーカイブ FS（物理書庫の ZIP のみ。#1477） | 読み取り専用（ネストした書庫・ZIP 以外の書庫・疑似ルート FS） |
| `CompressibleFileSystem`  | `as_compressible()`     | ローカルのみ                            | 圧縮/展開コマンドの入口ガードが弾く       |
| `ShellActionFileSystem`   | `as_shell_actionable()` | ローカル / シェルネームスペース          | `as_web_openable()` へフォールバック      |
| `WebOpenableFileSystem`   | `as_web_openable()`     | `GraphFileSystem` / `RestCloudFileSystem` / WebDAV（#857 / #858） | 外部で開く手段が無い                      |
| `ExportableFileSystem`    | `as_exportable()`       | `RestCloudFileSystem`（実際に変換するのは Google Drive のネイティブ形式だけ。#1874。書き出す形式は設定で選べる #1885） | どの項目もそのまま `open_read` で運ぶ |
| `WatchableFileSystem`     | `as_watchable()`        | ローカルのみ                            | 監視なし（手動更新のみ）                  |

`SearchFileSystem`（`search://`）は自前では持たず、`as_writable()` / `as_shell_actionable()` を
検索元 FS へそのまま委譲する（検索結果の項目パスは実体の完全なロケーション——ローカルなら
絶対パス、クラウドなら URL やフラット ID——であるため。#1715）。ただし
`as_compressible()` だけは明示的に `None` を返す（圧縮の宛先既定パスが検索 URL になり実体を
持たないため）。

`TagAggregateFileSystem`（`tag://{id}`, #1318）は同じ委譲規約を `FileSystem` の各メソッドでは
守るが（渡されたパスが自ロケーションなら合成応答、それ以外は**そのパス自身の FS** へ委譲）、
**ケイパビリティ・アクセサはすべて `None`** にしてある。アクセサは引数にパスを取らないため、
項目ごとに出所 FS が違う一覧では「どの FS の能力か」を決めようがない（先頭項目の FS を返すと、
2 件目以降が黙って別の FS の実装で処理される）。項目ごとの解決が要る操作は呼び出し側が行う
——コピー / 移動は `is_cross_fs_listing` の経路（#1644）、開く / 外部オープンは
`FileExecuteController::open_target`、削除は FS 横断削除の器（#1757）待ちで、いまは
読み取り専用として通常のガードが弾く。

`WritableFileSystem` は書き込み系（作成・リネーム・削除・コピー/移動）に加え、FS ごとの差異を
表す判定メソッドも持つ（`requires_create_before_write()` / `supports_native_transfer()` /
`resolve_existing()` など）。ID ベースのクラウドとパスベースの FS の違いを、呼び出し側の
`matches!` ではなくこの既定値つきメソッドで吸収する。

---

### Application層 (`src/application/`)

**ユースケースを実装するアプリケーションサービス層。Domain 層に依存。**

| モジュール                     | 責務                                                                                                                                 |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------ |
| `navigator.rs`                 | ディレクトリ移動、親・子フォルダーへのナビゲーションロジック。`navigator/` の構成は後述 |
| `job_manager.rs`               | ファイル操作を `FileJob`（操作ごとのジョブ）として実体化し、`JobId` を払い出して実行・状態追跡する `JobManager`。UI スレッドとは別のバックグラウンドスレッドで実行され、UI のフリーズを回避する。詳細: [`architecture/file_operation_jobs.md`](architecture/file_operation_jobs.md) |
| `history_manager.rs`           | 入力履歴（ダイアログ等）の保持と、ナビゲーション履歴の**永続化**（設定への保存/復元）。移動中のスタック操作自体は `navigator/navigation_history.rs` が持つ |
| `auth_service.rs` / `auth_services.rs` | OAuth 認証フロー・トークン取得/更新のユースケースと、サービス種別 → `AuthService` の保管庫 |
| `item_model.rs` / `tree_item_model.rs` | リスト/ツリービュー用のアイテムモデル（UI ビューに供給するデータモデル）                                                     |
| `roles_updater.rs`             | 可視範囲のロール（アイコン等）解決を更新する                                                                                          |
| `batch_rename.rs`              | 一括リネームのヘッドレス中核（ルール適用・新旧名算出・衝突検出・一括 Undo 用の逆操作構築、#934） |
| `folder_compare.rs` / `folder_sync.rs` | 2 ペイン間のフォルダー比較判定（#861）と、それを使った再帰同期の差分算出（#940） |
| `preview.rs`                   | プレビュー描画基盤の抽象層（Win32 非依存の型と純粋ロジック、#795）                                                                    |
| `web_open.rs`                  | クラウド上のファイルをデスクトップ Office とブラウザーのどちらで開くかの振り分け（#857 / #858 / #1063） |
| `unique_name.rs`               | 生成物の一意名解決（`New File (2)` 等の採番、#541 / #774 / #1079）                                                                   |
| `item_condition.rs` | 検索トークン文法を「名前部（`NameMatcher`）＋メタデータ部（`SearchMatcher`）」に分けて照合する（即時フィルター #1356・タグ自動付与ルール #1455・パターン一括マーク・ユーザーコマンドの `when` で共用。`content:` / `empty:` / `tag:` は落として報告。メタデータ条件は `parse_for_listing` で残し、一覧系は走査済みの値で #2572 / #2578、条件付き操作・保持スコープはジョブが 1 件ずつ読んで #2577 評価する） |
| `mark_pattern.rs`              | パターンマーク（`G`）の入力書式（#1487）。スイッチ（`-D` / `-F` / `-U` / `-!` / `--`）を解析し、パターン本体は `NameMatcher`（`m/…/` の正規表現を含む、#1444）へ委譲する |
| `location_alias.rs`            | アドレス欄・移動先ダイアログのフォルダーエイリアス（`/名前` `/$ラベル` `~`、#1461）を展開後の場所文字列へ変える純粋規則（`expand` / `is_valid_alias`）。登録一覧・既知フォルダー・ボリューム列挙は `AliasSources` トレイトで受け取り、infrastructure には依存しない（実体は presentation の `location_alias_sources.rs` が差し込む）。詳細: [`specs/ui/address_bar.md`](specs/ui/address_bar.md) §12 |
| `registered_folder_manager.rs` | 登録フォルダー（ブックマーク）の管理。詳細: [`specs/operations/registered_folders.md`](specs/operations/registered_folders.md) |
| `pinned_folder_manager.rs`     | 左ペイン「ピン留め」セクションのピン一覧の管理（#657。登録フォルダーとは独立）        |
| `smb_connection_service.rs`    | SMB 接続のユースケース                                                                                                                |
| `removable_drives.rs`          | 取り外し可能ドライブの状態（#1495）。「取り外し可能な文字 → 取り外し対象のデバイスノード」と「取り外し中の文字」を持つ純粋な状態で、I/O はしない（判定は `EjectController` の背景スレッドが書き込む）。**このレイヤーで唯一のプロセス全体の `static`**——デバイスは全窓に共通で、取り外し中の除外は全窓の監視（`WatchState::allows`）に効かせる必要があるため |

#### navigator/ サブモジュール

スキーム（`VirtualPath` のバリアント）から `FileSystem` を解決する経路は、**登録制のレジストリ**
として構成されている（#691）。かつては `FileSystemRouter` の `resolve()` が全バリアントを 1 つの
巨大 `match` で捌いていたが、`ArchiveProvider` で実証済みの「`Vec<Arc<dyn _>>` + `supports()` で
先頭一致ディスパッチ」へ置き換え、スキームの追加を「provider 1 つ + レジストリ登録」で完結させた。

| モジュール               | 責務                                                                                     |
| ------------------------ | ---------------------------------------------------------------------------------------- |
| `filesystem_router.rs`   | `FileSystemRouter`。パスに対する FS 解決の入口。解決自体は `SchemeProvider` レジストリへ委譲する。現在地を伴う `resolve()` と、まだどこにも居ない生成時点用の `resolve_initial()` を持つ（後者を使わないとアーカイブの FS 再利用条件が誤成立する、#1199） |
| `scheme_provider.rs`     | `SchemeProvider` トレイトと各スキームの実装、および `build_scheme_providers()`（後述）    |
| `scheme_registry.rs`     | 統合スキームレジストリ（#777）。セクション疑似ルートとクラウドサービスの記述子 `SchemeDescriptor` を**単一テーブル**に集約し、`SectionSpec` / `CloudServiceSpec` はその射影ビューに降格 |
| `path_resolver.rs`       | パス文字列の解決・正規化                                                                  |
| `cloud_file_systems.rs`  | 生成済みクラウド FS のスロット保管庫（`CloudFileSystems`）。疑似ルート FS の生成に要る依存（登録フォルダー・ピン留め・設定ストア）も起動時に投入され、ルーターがここから参照する |
| `ancestry.rs`            | ある `VirtualPath` から「最上位の祖先 → … → 自分自身」の並びを組み立てる（#676）。ツリーの自動展開とパンくずが同じ並びを使う |
| `navigation_history.rs`  | ナビゲーションの前後移動スタック。永続化と入力履歴は `history_manager.rs` の担当で、ここでは扱わない |
| `sharing_url_resolver.rs`| SharePoint / OneDrive / Dropbox の共有リンク URL を、FS 経由で正規 URL へ解決する（共有リンクでなければ素通し。判定はドメインの `is_opaque_sharing_location()` 1 本） |

`build_scheme_providers()` が構築するベクタは **先頭一致**で評価される。実装は以下の 12 種
（登録されるインスタンスは 17 個）で、**登録順がそのまま優先順**になる。「任意の `Physical` を
受ける」`LocalSchemeProvider` は必ず末尾に置き、疑似ルート（`onedrive-root://` 等、`://` を含む
`Physical`）がそれより前で先取りされるようにする。

| 順 | プロバイダー                  | 受け持つパス                                             |
| -- | ----------------------------- | -------------------------------------------------------- |
| 1  | `OneDriveRootSchemeProvider`  | `onedrive-root://`（Personal / Business を束ねる合成ビュー） |
| 2  | `SharePointRootSchemeProvider`| `sharepoint-root://` / `sharepoint-site://{url}`          |
| 3  | `SectionSchemeProvider`       | セクション疑似ルート（`home://` / `drives://` / `cloud://` / `pinned://` / `sync://` / `wsl://` / `tag://`） |
| 4  | `SearchSchemeProvider`        | `VirtualPath::Search`（`search://`）                      |
| 5  | `TagQuerySchemeProvider`      | `VirtualPath::TagQuery`（`tag://{id}`）                    |
| 6  | `ArchiveSchemeProvider`       | `VirtualPath::Archive`（拡張子で `ArchiveProvider` を選択） |
| 7  | `ShellSchemeProvider`         | `VirtualPath::Shell`（シェルネームスペース）              |
| 8  | `SftpSchemeProvider`          | `VirtualPath::Sftp`（`sftp://`）                          |
| 9  | `FtpSchemeProvider`           | `VirtualPath::Ftp`（`ftp://` / `ftps://`）                |
| 10 | `WebDavSchemeProvider`        | `VirtualPath::WebDav`（`webdav://` / `davs://`）          |
| 11 | `CloudSchemeProvider` × 6     | クラウド各サービス。SharePoint / Google Drive / Dropbox / Box / OneDrive Personal / OneDrive Business の**汎用実装 6 インスタンス**（OneDrive の 2 つは同じ `OneDrive` バリアントを URL で判別する） |
| 12 | `LocalSchemeProvider`         | 任意の `VirtualPath::Physical`（**キャッチオール。必ず末尾**） |

### 非同期ファイル操作アーキテクチャ

ファイル操作は UI スレッド（メインスレッド）をブロックしないよう、以下のフローで実行されます。

1.  **Request**: ユーザー操作 -> `CommandHandler` -> `JobManager` へジョブ投入。`JobId` を採番し、
    `FileJob::lane()` が返す**レーン**に応じて振り分ける（#445）
    - `Exclusive`（既定）: `crossbeam_channel` の待ち行列をディスパッチャが捌き、**既定は 1 件ずつ
      直列**。設定で並列化を選ぶと資源キーの交わらないジョブだけが並走する（#1475）。
      ファイル操作全般（コピー/移動/削除/作成/リネーム/圧縮/展開/同期など）
    - `Concurrent`: ジョブごとに `thread::spawn` で**並列実行**。読み取り系（一覧取得・ツリー展開・
      ロール解決・並べ替え・プレビュー生成・ショートカット解決）と、他のファイル操作をブロック
      すべきでない走査（ビュー設定の一括適用・フォルダー同期の走査）
2.  **Worker Thread**: いずれのレーンもスレッド先頭で COM を STA（`COINIT_APARTMENTTHREADED`）で
    初期化し（`ComScope`）、`FileJob::execute()` を実行する
3.  **Execution**: 実際の操作は解決済みの `FileSystem` の能力（`as_writable()` 等）へ委譲する。
    `IFileOperation`（Win32 API）を使うのは**ローカルファイルシステムの実装**で、クラウドや
    リモート FS は各プロトコルの API 呼び出しやストリーミング転送になる
4.  **Notification**: 完了・進捗は `AppMessage` の各バリアントへ内包し、単一のカスタムメッセージ
    `WM_APP_DISPATCH` を `PostMessageW`（非同期）でメインウィンドウへ送る（#685）
5.  **Update UI**: メインウィンドウがメッセージを受け取り、UI を更新（リスト再読み込み等）

レーンの詳細・`FileJob` の一覧・進捗ダイアログを出す条件（レーンではなく `op_type` で決まる）は
[`architecture/file_operation_jobs.md`](architecture/file_operation_jobs.md)、`AppMessage` の
搬送規約は [`architecture/async_message_flow.md`](architecture/async_message_flow.md) を参照。

---

### Infrastructure層 (`src/infrastructure/`)

**外部システム（ファイルシステム、設定ファイル等）との接続を担う。Domain 層のトレイトを実装。**

| モジュール                                  | 責務                                                         |
| ------------------------------------------- | ------------------------------------------------------------ |
| `local_filesystem.rs`                       | `FileSystem` トレイトの Windows ローカルファイルシステム実装 |
| `archive_filesystem.rs`                     | `FileSystem` トレイトのアーカイブファイルシステム実装（物理書庫の ZIP のみ書き込み可。それ以外は読み取り専用） |
| `zip_edit.rs`                               | ZIP 書庫の編集合成器（#1477）。既存エントリを元のバイト範囲のまま新しい書庫へ写し、追加・削除・改名分だけを合成する。`ArchiveFileSystem` の書き込み側（`archive_filesystem/writable.rs`）が `ArchiveEditor` 経由で使う: [`development/archive_providers.md`](development/archive_providers.md#書き込み1477) |
| `zip_provider.rs` 他 `*_provider.rs`        | `ArchiveProvider` 実装。ZIP / RAR / 7z / tar 系 / gz / bz2 / xz / zst / lz4 / CAB / ISO / LZH に対応。provider の保持と拡張子による選択は `ArchiveSchemeProvider`（#691）が担う。詳細: [`development/archive_providers.md`](development/archive_providers.md) |
| `rest_cloud_filesystem.rs` / `graph_filesystem.rs` / `cloud_primitives.rs` | クラウド FS の共通基盤（#689）。クラウドは **2 クラスタ**に分かれ、簡易REST三種（Dropbox / Box / Google Drive）は `RestCloudFileSystem<P>` + `CloudProvider`、Graph 双子（OneDrive / SharePoint）は `GraphFileSystem<P>` + `GraphProvider` を土台とする。両者に共通するのは `cloud_primitives` のプリミティブ（ストリーミングダウンロード・レスポンス検証・進捗表示名）のみ |
| `sharepoint_filesystem.rs` / `onedrive_filesystem.rs` / `google_drive_filesystem.rs` / `dropbox_filesystem.rs` / `box_filesystem.rs` | 上記基盤に差し込む各サービスの固有点（URL 構造・モデル・認証・エラー整形）。実装ガイド: [`development/cloud_storage_providers.md`](development/cloud_storage_providers.md)／個別仕様: [SharePoint](specs/filesystem/sharepoint.md) / [OneDrive](specs/filesystem/onedrive.md) / [Google Drive](specs/filesystem/google_drive.md) / [Dropbox](specs/filesystem/dropbox.md) / [Box](specs/filesystem/box.md) |
| `connection_filesystem.rs` (`connection_filesystem/`) | 接続型（非HTTP）プロトコル FS の共通基盤（`ConnectionFileSystem<P>` + `ConnectionPool<P>`）。SFTP/FTP のセッション/接続プール/再接続を集約。新 FS の基盤選択と最低要件: [`development/filesystem_requirements.md`](development/filesystem_requirements.md) |
| `sftp_filesystem.rs` / `ftp_filesystem.rs`  | 上記基盤に差し込む SFTP（#539）/ FTP・FTPS（#871）のプロトコル実装 |
| `webdav_filesystem.rs` (`webdav_filesystem/`) | WebDAV（`webdav://` / `davs://`、#870）。HTTP を話すため接続型基盤に乗らず、REST 基盤とも構造が異なるため **`FileSystem` を直接実装**する |
| `smb_filesystem.rs`                         | SMB（ネットワーク共有）への**接続ライフサイクル管理**（`SmbConnectionManager`）。UNC パスのファイル操作自体は `LocalFileSystem` が扱うため、これ自体は `FileSystem` 実装ではない |
| `server_share_filesystem.rs`                | サーバーだけの UNC（`\\HOST`）の共有一覧を `WNetOpenEnumW` で供給する読み取り専用の疑似 FS（#1489）。共有以下は `LocalFileSystem` が扱う。詳細: [`specs/filesystem/smb.md`](specs/filesystem/smb.md) §9 |
| `shell_filesystem.rs`                       | シェルネームスペース（ごみ箱等）の `FileSystem` 実装     |
| `search_filesystem.rs`                      | 検索結果（`search://`）を供給する疑似 FS（#482 / #650）      |
| `tag_aggregate_filesystem.rs`               | タグの横断集約（`tag://{id}`）を供給する読み取り専用の疑似 FS と、「タグ」見出し（`tag://`）の子供給（#1318）。付与されたアイテムは場所を選ばないため、**項目ごとに**出所 FS を解決する（`LocationFileSystemResolver`）。詳細: [`specs/ui/tags.md`](specs/ui/tags.md) |
| `section_root_filesystem.rs` / `drives_root_filesystem.rs` / `cloud_root_filesystem.rs` / `pinned_root_filesystem.rs` / `synced_folders_filesystem.rs` / `wsl_root_filesystem.rs` / `home_root_filesystem.rs` | ツリーのセクション見出し（`drives://` / `cloud://` / `pinned://` / `sync://` / `wsl://` / `tag://`）を ListView で開いたときの中身を供給する読み取り専用の疑似 FS（#656 / #657 / #658 / #1318 / #1508 / #2467 / #2468 / #2470）。`sync://` の検出源は SyncRootManager・Dropbox の `info.json`・Google Drive for desktop の `root_preference_sqlite.db`（OS 同梱の `winsqlite3.dll` で読む）・Box Drive の `HKCU\Software\Box\Box\preferences`（Cloud Files に乗らない旧来の作りの版）・pCloud の `%LOCALAPPDATA%\pCloud\data.db` の `syncfolder`（「同期」機能の組のローカル側。pCloud が稼働中ずっと排他ロックで握るので、開けなければ `immutable=1` で開き直して読む）。共通の実装を `SectionRootFileSystem` に集約し、各ファイルは子項目の供給だけを担う。`home://`（#681）も同じ形で載るが**子を持たない**——中身は列挙ではなくカードビューが描く（[`specs/ui/home_view.md`](specs/ui/home_view.md)） |
| `recent_files.rs`                           | ホーム画面の「最近のファイル」（#681）。シェルの Recent フォルダー（`FOLDERID_Recent`）の `.lnk` を新しい順に解決する |
| `onedrive_root_filesystem.rs` / `sharepoint_root_filesystem.rs` | OneDrive トップ（`onedrive-root://`、#608）と SharePoint トップ／サイト（`sharepoint-root://` / `sharepoint-site://`、#609）の合成ビューを供給する疑似 FS |
| `auth.rs` (`auth/`)                         | DPAPI トークン保存（`dpapi_token_storage`）と OAuth トークン提供（`oauth_token_provider`）、コールバックでブラウザーへ返すページ（`oauth_callback_page`）。詳細: [`specs/auth/overview.md`](specs/auth/overview.md) |
| `credential.rs` (`credential/`) / `dpapi_crypto.rs` | 資格情報・接続プロファイルの永続化（DPAPI / JSON）と DPAPI 暗号化プリミティブ |
| `cert_tofu.rs`                              | TLS サーバー証明書の TOFU 検証と信頼済み証明書の永続化（FTPS / `davs://`） |
| `chunk_uploader.rs` / `upload_config.rs`    | クラウド向け分割アップロード。詳細: [`specs/operations/chunk_upload.md`](specs/operations/chunk_upload.md) |
| `directory_watcher.rs`                      | ローカルフォルダーの外部変更監視。監視ハンドルが `DirectoryWatch` を実装し、能力を公開する `WatchableFileSystem` 側は `LocalFileSystem` が実装する。詳細: [`architecture/directory_watcher.md`](architecture/directory_watcher.md) |
| `volume_labels.rs`                          | ローカルドライブのボリュームラベル列挙（#1461、`/$ラベル`）。固定・リムーバブル・CD-ROM・RAM ディスクだけを `SEM_FAILCRITICALERRORS` の下で引き、ネットワークドライブ（ラベル取得が UI スレッドを数十秒止める）と `subst`（実体と同じラベルで重複する）は外す。詳細: [`specs/ui/address_bar.md`](specs/ui/address_bar.md) §12.2 |
| `dos_device.rs`                             | ドライブ文字の割り当て（#1414、`subst` 相当）。`DefineDosDeviceW` / `QueryDosDeviceW` の薄い包みで、空き文字の判定・張る・外す・`subst` の実体の解釈を持つ。同じ文字への定義は積み重なるので、空きは張る直前に確かめ直し、外すときは現在の定義だけを完全一致で外す。即座に戻る（I/O をしない）ので UI スレッドから呼んでよい |
| `network_drive.rs`                          | ネットワークドライブ（OS のネットワーク接続, #1378）。OS 標準の割り当てダイアログ（`WNetConnectionDialog1W`）・切断（`WNetCancelConnection2W`、`CONNECT_UPDATE_PROFILE` で永続割り当ても消す）・ドライブ文字の接続先の照会（`WNetGetConnectionW`。`local_filesystem::resource_key` の UNC 化もここを使う）。アプリ内の保存接続（`smb_filesystem` / #1329）には触れない |
| `http_client.rs` / `graph_api_utils.rs`     | HTTP クライアントと Microsoft Graph API ユーティリティ       |
| `async_utils.rs`                            | クラウド FS の非同期 HTTP を同期の `FileSystem` 契約へ橋渡しする（`block_on_async`） |
| `fs_boundary.rs` / `transfer_utils.rs` / `temp_spill.rs` | FS 境界のパス規約の表明（#963）、クロスFS 転送の共通処理、仮想 FS の実体を一時ファイルへ書き出す処理（#849 / #1062） |
| `preview_resolver.rs` / `thumbnail.rs` / `system_icon.rs` | プレビュー解決（WIC / `IPreviewHandler`、#795 / #849）、サムネイル生成（`IShellItemImageFactory`、#534）、アイコン索引解決 |
| `shortcut.rs` / `internet_shortcut.rs` / `shell_new.rs` / `external_open.rs` | `.lnk` / `.url` のリンク先解決、「新規作成」テンプレートの列挙・生成（#884）、外部アプリ／既定ブラウザーでの URI オープン（#857） |
| `terminal_launch.rs`                        | 現在フォルダーを作業ディレクトリにしたターミナル起動。Windows Terminal → `pwsh` → `powershell` の順にフォールバックする（#877）。OS の「既定のターミナル アプリ」に Windows Terminal 以外が**明示的に選ばれている**ときは先頭候補を飛ばし、ホストの選択を OS のコンソール引き渡しに委ねる（#1503） |
| `registry.rs` / `com_scope.rs`              | Windows レジストリ読み取りの共有ラッパ（#1071）と COM アパートメント初期化の RAII ガード |
| `single_instance.rs` (`single_instance/`)   | シングルインスタンス化と名前付きパイプ IPC（#487）           |
| `config_repository.rs` / `config_migration.rs` / `smb_connection_repository.rs` | 設定・SMB 接続情報の永続化。設定スキーマのバージョニングと移行: [`development/config_migration.md`](development/config_migration.md) |
| `tab_set_repository.rs`                     | タブセット（#1396）の永続化（`tab_sets.toml`）。キャッシュを持たず操作のたびに読む |
| `device_eject.rs`                           | ドライブ文字 → ディスクのデバイスノード → 取り外し可能なノード（ディスク自身か直接の親まで）を解決し、`CM_Request_Device_EjectW` で安全な取り外しを要求する（#1495）。拒否の種類（`PNP_VETO_TYPE`）を利用者向けの理由へ分類する。すべてブロックしうる I/O で、背景スレッド専用 |
| `folder_size_cache_repository.rs`           | フォルダーサイズの永続キャッシュ（#1415）の読み書き（`folder_sizes.toml`）。作り直せるので壊れた原本は退避せず空で始める |
| `settings_archive.rs`                       | 設定一式（`config.toml` / `tags.toml` / `tab_sets.toml`）の書き出し / 読み込み（#1504）。zip + マニフェストの形・検証・原子的な置き換え: [`specs/operations/configuration.md`](specs/operations/configuration.md) |
| `filetime_utils.rs`                         | ファイル日時のフォーマット・変換ユーティリティ               |
| `i18n.rs`                                   | 国際化（多言語対応）の初期化と管理                           |

#### local_filesystem サブモジュール (`src/infrastructure/local_filesystem/`)

`LocalFileSystem` の実装は責務ごとにサブモジュールに分割されています。

| モジュール      | 責務                                         |
| --------------- | -------------------------------------------- |
| `query.rs`               | ディレクトリ一覧取得・ファイル情報読み取り   |
| `crud.rs`                | ファイル/フォルダーの作成・リネーム・削除      |
| `link.rs`                | リンク作成（ハードリンク / シンボリックリンク / ジャンクション。ジャンクションは `REPARSE_DATA_BUFFER` を手組みして `FSCTL_SET_REPARSE_POINT`。#1342） |
| `transfer.rs`            | ファイルのコピー・移動操作（`IFileOperation`） |
| `archive.rs`             | アーカイブ関連操作（`CompressibleFileSystem` の実装） |
| `archive_source.rs`      | 書庫ファイルの読み口 `ArchiveSource`（#2074）。NAS の一過性ネットワークエラーを開き直して再開し、失敗の出所を `SourceFailure` に記録する。閲覧側の `*_provider.rs`（rar はエントリ走査をクレートがパスから開くため、切断検出だけが乗る）と `archive.rs` が共有。素の `File::open` へ戻らないことは `tests/archive_source_open_scan_test.rs` が縛る（#2122）: [`development/archive_providers.md`](development/archive_providers.md#書庫ファイルの読み口archivesource) |
| `shell_action.rs`        | シェルのアクション実行（`ShellActionFileSystem` の実装。開く/編集/プロパティ/ごみ箱の復元・恒久削除） |
| `progress_sink.rs`       | `IFileOperationProgressSink` による進捗・実宛先の捕捉 |
| `validation.rs`          | ファイル名バリデーション（予約語チェック等） |
| `win32_error_codes.rs`   | Win32 の失敗コードの判定ヘルパー。シェル操作のキャンセルを示す HRESULT 定数と、`windows::core::Error` から Win32 コードを取り出す `win32_code()`（`Error::code()` は HRESULT を返すので、生のコードと直接比べると分岐が丸ごと死ぬ。#1673）。ローカル FS 外——`terminal_launch.rs`——からも呼ぶ |
| `tests.rs`               | LocalFileSystem のユニットテスト             |

---

### Presentation層 (`src/presentation/`)

**Win32 API を使用した UI 層。ユーザー操作を受け取り、Application 層を呼び出す。**

#### windows/
| モジュール                   | 責務                                                     |
| ---------------------------- | -------------------------------------------------------- |
| `main_window.rs`             | メインウィンドウ 1 枚の生成とウィンドウプロシージャ       |
| `shared_services.rs`         | プロセス単位の共有サービス群。全窓が同じ `Arc` を持つ（#798） |
| `window_registry.rs`         | 開いている窓の台帳。IPC の宛先・設定変更の全窓投函・最後の窓での終了判定（#798）・セッション終了時の保存順（#2194） |
| `ui_thread.rs`               | OLE/GDI+ の初期化とメッセージループ。スレッドの物なので窓から分離（#798） |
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
| `app_message.rs`  | `AppMessage` 型と単一カスタムメッセージ `WM_APP_DISPATCH` の搬送規約（#685） |
| `app_messages.rs` | 受信した `AppMessage` の処理                 |
| `input.rs`        | マウス・キーボード入力イベント処理           |
| `layout.rs`       | ウィンドウレイアウト処理                     |
| `lifecycle.rs`    | ウィンドウの初期化・終了ライフサイクル管理   |

##### window_state/ サブモジュール

`WindowState` は状態そのものを持つ `*_state.rs` と、それを操作する `*_controller.rs` に
分かれている（#889 で `pane_controller.rs` を関心軸別コントローラーへ分割）。

| モジュール                       | 責務                                 |
| -------------------------------- | ------------------------------------ |
| `state.rs`                       | コア状態（`WindowState` 構造体）定義 |
| `initialization.rs`              | ウィンドウ状態の初期化処理           |
| `pane_manager.rs` / `pane_controller.rs` / `pane_lifecycle_controller.rs` | ペイン（左右パネル）の管理・制御・生成/破棄 |
| `tab.rs`                         | タブ状態管理                         |
| `closed_tabs.rs`                 | 閉じたタブの記録（#1343、セッション内・上限 20 件） |
| `tab_list.rs`                    | タブ一覧ポップアップ（#1392）の並び・絞り込み・同一性からの引き直し |
| `tab_set_controller.rs`          | タブセット（#1396）の取り出し（`capture`）・適用（置き換え / 追記）・保存と削除のダイアログ |
| `tab_set_menu.rs`                | 保存したタブセットのポップアップ（開く / 追記 / 削除） |
| `layout_state.rs` / `layout_controller.rs` | レイアウト状態管理・制御     |
| `theme_state.rs`                 | テーマ状態管理                       |
| `ui_components.rs`               | UIコンポーネント参照管理             |
| `navigation_controller.rs`       | ナビゲーション（移動・履歴・選択復帰）の制御 |
| `directory_listing_controller.rs`| ディレクトリ列挙の投入と結果反映     |
| `dir_watcher_controller.rs`      | フォルダー監視の張り替えと変更通知の反映（#693 の `as_watchable()` 経由） |
| `drive_mount_controller.rs`      | フォルダーのドライブ文字へのマウントと解除（#1414、`subst` 相当）。マウント（コマンドの空き文字ポップアップ・一覧右クリックのサブメニュー）と解除（コマンド・ドライブバー・ツリー）の各合流点で、結果をトーストで知らせ、全窓のドライブ表示を再同期する |
| `eject_controller.rs`            | ドライブの安全な取り外し（#1495）。入口（コマンド・ドライブバー・ツリー）の合流点で、全窓の監視を外してから背景で取り外しを要求し、結果をトーストで知らせる。取り外し可否の判定も背景で回す |
| `network_drive_controller.rs`   | ネットワークドライブの割り当てと切断（#1378）。割り当てはモーダル投函で OS 標準のダイアログを開き、切断（コマンド・ドライブバー・ツリー）は 1 点に合流して、取り外しと同じ印で全窓の監視を外してから背景で切り、成功したら開いていたタブを UNC 側へ据え直す |
| `roles_controller.rs`            | 可視範囲のロール（アイコン・サムネイル等）解決の制御 |
| `search_controller.rs` / `search_state.rs` | インクリメンタルサーチ制御・状態 |
| `omnibar_controller.rs`          | Omnibar（統合入力欄）のモード調停（#644） |
| `tree_controller.rs` / `tree_view_state.rs` | ツリービュー制御・状態      |
| `file_operation_controller.rs`   | ファイル操作の制御（`file_operation_controller/` に context / folder_registration / operations / pin を分割） |
| `file_operation_logic.rs`        | ファイル操作の内部ロジック           |
| `file_execute_controller.rs`     | ファイル実行（開く）制御             |
| `file_ops_properties.rs`         | プロパティ操作状態管理               |
| `undo_controller.rs`             | Undo/Redo コマンドスタック（#541）。詳細: [`architecture/undo_redo.md`](architecture/undo_redo.md) |
| `folder_compare_controller.rs` / `folder_sync_controller.rs` | フォルダー比較マーク（#861）とフォルダー同期（#940）のコマンド本体 |
| `preview_controller.rs`          | プレビューペインの制御（#795）       |
| `archive_encoding_controller.rs` / `archive_password_controller.rs` | 書庫 1 つ単位の読み方の指定——ファイル名の文字コード（#1502）と鍵の明示入力（#2177）。前者は根の物理書庫へ、後者は最内殻の書庫の同一性へ効く |
| `view_settings_controller.rs`    | 表示設定（`ViewProperties`）の適用・永続化 |
| `status_ui_controller.rs`        | ステータスバー等の表示更新           |

#### components/
| モジュール              | 責務                                                       |
| ----------------------- | ---------------------------------------------------------- |
| `specs.rs`              | `ListViewOperation` / `TreeViewOperation` 等のビュー操作トレイトと DPI 対応サイズ定数 |
| `view_factory.rs`       | ビュー（リスト/ツリー）生成ファクトリ                      |
| `address_bar.rs`        | アドレス入力バー（Omnibar の実体となる単一 COMBOBOX）      |
| `omnibar.rs`            | Omnibar（統合入力欄）のモード定義。パス入力/フィルター/検索などを 1 つの入力欄で切り替える（#644） |
| `breadcrumb_bar.rs`     | パンくずバー。アドレスバーと同じ矩形に重ねて配置する（#676。`breadcrumb_bar/` に event_handler/renderer/state を分割） |
| `drive_bar.rs`          | ドライブ選択バー（自前描画。`drive_bar/` に event_handler/layout/renderer/state を分割） |
| `toolbar.rs`            | コマンドバー（#677。`toolbar/` に commands/event_handler/renderer/state を分割）。詳細: [`specs/ui/toolbar.md`](specs/ui/toolbar.md) |
| `menu.rs` / `menu_builder.rs` | メニューバー                                         |
| `status_bar.rs`         | ステータスバー                                             |
| `cloud_status_icons.rs` | クラウド接続状態アイコン                                   |
| `date_time_field.rs`    | 日時入力欄。自前描画でダークテーマへ追随（`date_time_field/` に model/renderer/state を分割） |
| `pane.rs`               | ペイン管理                                                 |
| `preview_host.rs`       | プレビュー描画ホスト（解決済みのプレビュー内容を子ウィンドウへ描画、#795）。`IPreviewHandler` の COM 呼び出しは `preview_host/handler_session.rs` が表示ごとの専用 STA スレッドで行い、無応答なら打ち切る（#1363） |
| `tab_control.rs`        | タブコントロール（`tab_control/` に event_handler/renderer/state を分割） |
| `info_tip.rs`           | 項目 hover のインフォチップ（#896）                        |
| `tooltip.rs`            | 矩形単位のツールチップ（`TOOLTIPS_CLASS` の薄いラッパー）   |
| `toast_notification.rs` | トースト通知                                               |

> ファイル一覧・フォルダーツリーの実体は Win32 ネイティブの ListView/TreeView ではなく、
> オーナードローで統一実装した `itemviews/`（`ItemListView`）が担う。
> リスト/ツリーの両モードを 1 つのビュー実装でカバーし、`specs.rs` の
> `ListViewOperation` / `TreeViewOperation` トレイト越しに操作される。

#### itemviews/
| モジュール              | 責務                                                       |
| ----------------------- | ---------------------------------------------------------- |
| `item_list_view.rs`     | `ItemListView` 本体。リスト/ツリー両モードのオーナードロー描画（`item_list_view/` に renderer / input / dnd / inline_edit / node_ops / placeholder / ports / selection_ops / view_ops を分割） |
| `columns.rs`            | 列レジストリ（`ColumnDef` テーブル）。列種・行の描画属性の拡張基盤。詳細: [`development/columns_and_roles.md`](development/columns_and_roles.md) |
| `controller.rs`         | 入力イベント・状態制御                                     |
| `layouter.rs`           | 行・列のレイアウト計算                                     |
| `selection_manager.rs`  | 複数選択・選択状態の管理                                   |
| `thumbnail_cache.rs`    | ビュー側サムネイルの LRU キャッシュ（#534）                |
| `clipboard.rs`          | クリップボードへのコピー/切り取りと貼り付け（#872-874。`clipboard/` に file_group / path_text を分割） |
| `drag_source.rs` / `external_drop_target.rs` | NextFiler → 外部/別ペインのドラッグ（#589 / #590）と、OLE 経由で届くドロップ（#588。受ける面はアイテムビューとタブバー #1730 の 2 種） |
| `virtual_data_object.rs`| クラウド/アーカイブ FS から外部アプリへの遅延レンダリングドラッグ（#597。エントリ列の収集は `virtual_data_object/collect.rs` が背景スレッドで行う, #1521） |
| `shell_binding.rs`      | 選択ローカルパス群からシェル製 COM オブジェクト（`IDataObject` / `IContextMenu`）を得る共有ヘルパー |
| `shell_context_menu.rs` | シェルのコンテキストメニュー統合（#797）                   |

#### panels/
| モジュール              | 責務                                                       |
| ----------------------- | ---------------------------------------------------------- |
| `address_bar_panel.rs`  | アドレスバーを内包するサイドバー Panel                     |
| `tree_view_panel.rs`    | ツリービューを内包するサイドバー Panel                     |

#### dialogs/
| モジュール                                            | 責務                                               |
| ----------------------------------------------------- | -------------------------------------------------- |
| `dialog_helper.rs` / `control_builder.rs` / `dialog_theme.rs` / `handler.rs` / `service.rs` / `layout_constants.rs` / `modal_parent.rs` | ダイアログ共通基盤（センタリング・コントロール生成・テーマ適用・共通処理・入れ子のモーダルが押さえる親の無効化） |
| `file_operation_dialog.rs`                            | コピー/移動/削除時のパス入力ダイアログ             |
| `file_progress_dialog.rs`                             | ファイル操作の進捗ダイアログ                       |
| `delete_confirm_dialog.rs` / `overwrite_confirm_dialog.rs` | 削除/上書きの確認ダイアログ                   |
| `batch_rename_dialog.rs`                              | 一括リネームダイアログ（#935）                     |
| `folder_compare_dialog.rs` / `sync_preview_dialog.rs` | フォルダー比較の条件指定（#861）と同期差分のプレビュー（#940） |
| `property_dialog.rs`                                  | ファイルプロパティ表示ダイアログ。詳細: [`specs/ui/dialogs/properties.md`](specs/ui/dialogs/properties.md) |
| `timestamp_dialog.rs`                                 | タイムスタンプ変更ダイアログ。詳細: [`specs/ui/dialogs/properties.md`](specs/ui/dialogs/properties.md) |
| `settings_dialog.rs` (`settings_dialog/`)             | 設定ダイアログ（外観/表示/ビューアー/フォント/言語/テーマ/ブックマーク/クラウド/Google Drive/Box の各パネル） |
| `auth_dialog.rs`                                      | OAuth 認証ダイアログ                               |
| `cloud_connections_dialog.rs` / `cloud_connection_edit_dialog.rs` | クラウド接続の一覧・編集                |
| `sharepoint_site_dialog.rs`                           | SharePoint サイト入力ダイアログ                    |
| `smb_connect_dialog.rs` / `smb_connections_dialog.rs` | SMB 接続入力・一覧ダイアログ                       |
| `sftp_connect_dialog.rs` / `ftp_connect_dialog.rs` / `webdav_connect_dialog.rs` | SFTP / FTP / WebDAV の接続入力ダイアログ |
| `registered_folder_dialog.rs`                         | 登録フォルダー（ブックマーク）編集ダイアログ       |

#### keyboard/

キー割り当ての正典は `binding.rs` の `BINDINGS` テーブル（#878）。キー一覧と操作の対応は
[`specs/operations/keyboard.md`](specs/operations/keyboard.md) を参照。

| モジュール       | 責務                                       |
| ---------------- | ------------------------------------------ |
| `binding.rs`     | 既定のキー束縛テーブル `BINDINGS`（#878）。`binding/parse.rs` が設定の chord 文字列を解釈し、`binding/merge.rs` が `[keybindings]` を重ねて実効束縛表を作る（#41） |
| `handler.rs`     | キーイベントハンドラー（エントリーポイント） |
| `handlers/`      | フォーカス対象別ハンドラー（global / list_view / tree_view / address_bar / command_input / filter_input） |
| `key_mapping.rs` | キーコード→定数名マッピング                |
| `constants.rs`   | キーコード定数                             |
| `navigation.rs`  | ナビゲーション系キー処理                   |
| `search.rs`      | インクリメンタルサーチ                     |
| `tab_ops.rs`     | タブ操作系キー処理                         |

#### command_handler/ サブモジュール
| モジュール      | 責務                         |
| --------------- | ---------------------------- |
| `navigation.rs`        | ナビゲーション系コマンド処理 |
| `file_ops.rs`          | ファイル操作系コマンド処理   |
| `view.rs`              | 表示系コマンド処理           |
| `control.rs`           | アプリ制御系コマンド処理     |
| `network.rs`           | ネットワーク/クラウド接続系コマンド処理 |
| `auth_orchestrator.rs` | OAuth 認証フローのオーケストレーション |
| `tests.rs`             | コマンドハンドラーのテスト     |

#### その他
| モジュール            | 責務                         |
| --------------------- | ---------------------------- |
| `command_handler.rs`    | コマンドハンドラー本体         |
| `command_registry.rs`   | コマンドの単一レジストリ（#876）。メニューバーとコマンドバーが同じ定義を参照する |
| `location_alias_sources.rs` | フォルダーエイリアス展開（#1461）の供給元 `AppAliasSources`。登録フォルダー（確定 1 回ぶんの写し）・既知フォルダー（`FOLDERID_Profile` 等。存在は確かめない）・ボリューム列挙（`infrastructure::volume_labels`）を `application::location_alias::AliasSources` の形で渡す。アドレス欄の Enter・移動先ダイアログ・パス補完の親の解決が共用する |
| `breadcrumb.rs`         | `VirtualPath` をクリック可能な階層セグメントの列へ落とす（#676）。シェブロンのフライアウト項目（子フォルダー）の生成も持つ（#825） |
| `key_event_filter.rs`   | キーイベントのフィルター処理 |
| `keyboard_handler.rs`   | キーボードハンドラー統合       |
| `theme.rs`              | テーマ管理（配色）。`theme/color_tokens.rs` に Fluent カラートークン、`theme/typography.rs` に Windows 11 タイプランプを分割。詳細: [`specs/ui/theme.md`](specs/ui/theme.md) |
| `dark_mode.rs`          | ダークモードの判定・適用。詳細: [`specs/ui/theme.md`](specs/ui/theme.md) |
| `icon_helper.rs`        | ファイルアイコン取得・アプリアイコン（#2193） |
| `image_loader.rs`       | SVG/画像のロードと描画       |
| `glyph_icon.rs`         | Segoe Fluent Icons のグリフを `HICON` へ描画する |
| `gdiplus.rs`            | GDI+ による角丸のアンチエイリアス描画（#675） |
| `glass_buffer.rs`       | Mica 延長フレーム上の子ウィンドウ描画用 32bpp DIB バックバッファ（#822） |
| `paint.rs`              | GDI の半透明合成ヘルパー（`FillRect` では塗れない半透明を `AlphaBlend` で乗せる。#838 / #1429） |
| `text_draw.rs`          | `DrawTextW` の共通ラッパー（空文字列で落ちる問題への対処、#1073） |
| `text_ellipsis.rs`      | 拡張子を残した中間省略（`DT_*` に無いので自前で組み立てる、#1470 / #1554） |
| `error_notification.rs` | エラー通知の表示             |
| `utils.rs`              | プレゼンテーション層ユーティリティ |
| `constants.rs`          | 定数定義（レイアウト・タイマー等） |

---

## 4. 依存ルール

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

1. **Domain 層は他のどの層にも依存しない** — Application / Infrastructure / Presentation を
   `use` せず、`windows` クレート（Win32 API）にも触れない。ただし外部クレートを一切使わない
   わけではなく、シリアライズやエラー定義などプラットフォーム非依存のものは使う
   （`serde` / `thiserror` / `chrono` / `regex`）
2. **Application 層は原則として Domain 層のトレイト越しに動く** — 具象の `FileSystem` 実装は
   `Arc<dyn FileSystem>` として受け取り、実装型を知らない
3. **Infrastructure 層は Domain 層のトレイトを実装**
4. **Presentation 層は Application 層と Infrastructure 層を組み合わせて使用**

#### 原則 2 の例外（意図された依存）

Application 層のうち、**FS の生成・配線や OS 機能の実行そのものを担う箇所**は具象型を知る必要が
あるため、Infrastructure 層へ意図的に依存している。以下がテストコードを除いた**全 14 モジュール**
（`src/application/` 内で `crate::infrastructure` を参照する production code の実測）。

| 依存元                                     | 依存先と理由                                                        |
| ------------------------------------------ | ------------------------------------------------------------------- |
| `navigator/scheme_provider.rs` / `navigator/scheme_registry.rs` | 各スキームの `FileSystem` を**構築する**のが仕事のため、具象 FS 型と疑似ルートのパス定数を参照する |
| `navigator/filesystem_router.rs` / `navigator.rs` | SFTP/FTP/WebDAV/S3/Seafile の接続ホルダー型（`SftpConnections` 等）を受け取る。`navigator.rs` は加えて、列挙の前にネットワーク共有の到達性を `network_reachability::unreachable_host` へ問う（#1376。DNS・TCP・MPR の I/O を伴うのでワーカー上の `list_for_request` からだけ呼ぶ。テストは thread_local の差し替えで判定を固定する） |
| `navigator/ancestry.rs`                    | 疑似ルートのパス定数（`CLOUD_ROOT_PATH` 等）で祖先チェーンの断絶を埋める |
| `navigator/item_location.rs`               | 疑似ルートのパス定数（`PINNED_ROOT_PATH`）で合成一覧かを判定する |
| `job_manager.rs`                           | ワーカースレッドの COM 初期化（`ComScope`）                          |
| `job_manager/jobs.rs`                      | ジョブ本体が OS 機能を直接呼ぶ箇所（`shell_new::create_from_template` / `shortcut::create_shortcut`）と、フォルダーサイズの記録に使う直接 stat（`local_filesystem::query::direct_modified`。一覧に載る mtime は NTFS で中身の変化に追随しない、#2327）と、ディスク使用量の計算が使う占有の取得（`local_filesystem::query::file_allocation`。列挙の AllocationSize は WOF 圧縮・ハードリンクで誤る、#1481）と、一覧のエクスポートが一時ファイルを直接書く箇所のアクセス拒否の写し（`local_filesystem::write_denied::admin_required_or`。昇格できない書き込みを専用の文言で伝える、#2343） |
| `job_manager/scheduler.rs`                 | 資源キーの同一性判定（`path_identity::same_wide`。ボリューム GUID と `\\server\share` は大文字小文字を区別せずに比べる Win32 の序数比較）。#1475 |
| `item_model.rs`                            | アイコン未解決時のプレースホルダー索引（`system_icon::placeholder_icon_index`）と、行の同一性判定（`path_identity`。検索結果のパスをキーにした差分で、Everything 経路の行と監視イベントの綴りの大小違いを同じ行とみなす、#2250） |
| `smb_connection_service.rs`                | SMB 接続の実行（`SmbConnectionManager`）と接続情報の永続化           |
| `archive_encoding.rs`                      | ZIP エントリ名の既定コードページ（`zip_utils::CP_UTF8`。閲覧側・展開側と同じ 1 つの定数を共有する）と、書庫の同一性判定（`path_identity`。Windows の序数・大文字小文字非区別の比較が Win32 の呼び出し）。#1283 / #1502 |
| `archive_password.rs`                      | 書庫の同一性判定（`path_identity`）。暗号化書庫の鍵を書庫 1 つ単位で引くキーが `archive_encoding.rs` と同じ規則である必要があるため、同じ比較器を共有する。ネストした書庫の一時パスは `identity_for` で同一性へ読み替える（別名、#1972）——展開ジョブとコピー／移動ジョブが共用する `JobArchivePassword` もこれで引く（#2187）。#1397 |
| `subtree_mask.rs`                         | ジョブ側のマスク照合でメタデータ条件を読む前に、シェルで指せない異常名を除く判定（`win32_path::has_shell_unaddressable_component`。末尾ピリオド等の名前をプロパティストアへ渡すと正規化で別物を読む——検索 FS の `metadata_matches` と同じ規則）。値の読み取りそのものは `RoleResolver` の注入で、本番の `MetadataResolver` はジョブ（`jobs.rs`）が渡す。#2577 |

上記以外の Application モジュール（`batch_rename` / `folder_compare` / `folder_sync` /
`unique_name` / `preview` / `web_open` / `roles_updater` など）は
Domain のみに依存し、Win32 にも具象 FS にも触れないため、`MockFileSystem` だけでユニットテスト
できる。

なお `grep -rl "crate::infrastructure" src/application/` は **34 ファイル**返す。うち 13 件は
`job_manager_test/` 配下のテストコードで、残る 21 件のうち **7 件**（`preview.rs` /
`roles_updater.rs` / `home_model.rs` / `jump_list.rs` / `overlay_provider.rs` / `tag_manager.rs` /
`icon_tuning.rs`）は
既定バックエンド実装などを指す **doc コメントのリンクだけ**でコード上の依存ではない。
実依存は上の表の 14 モジュールがすべて。

表の「依存元」は `src/application/` からの相対パスで書く。この一覧と本節の散文中の件数は
`tests/architecture_dependency_doc_test.rs` が実参照と突き合わせており、モジュールが増減した
まま表を直し忘れると `cargo test` が落ちる（#1544）。

---

## 5. 主要なデータフロー

### ファイル一覧取得

列挙は `Concurrent` レーンのジョブで実行され、結果は `ListingSink` へ**バッチで**流し込まれる
（#533）。`list_directory` は `Vec<FileItem>` を返さず、走査の途中でキャンセルもできる。

**navigator 状態（`current_path` / `current_fs` / 履歴）を確定する契機は 2 通りあり、排他である**
（#557）。アクティブな可視タブでは `StreamingSink` が**初回バッチ**に `NavCommit` を載せ、
`handle_list_dir_partial` が `begin_navigation()` を呼んで列挙完了を待たずに確定する
（新規作成・貼り付け等の「現在ディレクトリ基準」の操作が、表示中のフォルダーを対象にするため）。
このとき `streaming_listing` が立ち、完了時の `handle_list_dir_complete` は
`early_committed` を見て `commit_navigation()` を**意図的にスキップ**する（履歴の二重 push 回避）。
初回バッチを描画しない経路（背景タブなど）では早期確定が起きず、完了時の
`commit_navigation()` が唯一の確定点になる。

```mermaid
sequenceDiagram
    participant UI as Presentation<br/>(Navigation/DirectoryListing<br/>Controller)
    participant Job as Application<br/>(JobManager / ListDirectoryJob)
    participant Nav as Application<br/>(Navigator / FileSystemRouter)
    participant FS as Domain<br/>(FileSystem trait)
    participant Impl as Infrastructure<br/>(LocalFileSystem 等)

    UI->>Nav: prepare_set_path(path)
    Nav->>Nav: SchemeProvider レジストリで FS を解決
    Nav-->>UI: NavigationRequest（解決済み fs を同梱）
    UI->>Job: 列挙ジョブを Concurrent レーンへ投入
    Job->>FS: list_directory(path, sink, cancel)
    FS->>Impl: 実装を呼び出し
    Impl-->>Job: sink.push_batch(Vec<FileItem>) を 1 回以上

    Job-->>UI: ListDirPartial（初回バッチに NavCommit 同梱）
    alt アクティブな可視タブ（逐次表示する）
        UI->>Nav: begin_navigation(commit) で早期確定
        UI->>UI: モデルを差し替え、以降のバッチは追記
        Job-->>UI: ListDirComplete
        UI->>UI: early_committed のため commit_navigation はスキップ
    else 背景タブ等（初回バッチを描画しない）
        Job-->>UI: ListDirComplete
        UI->>Nav: commit_navigation(prepared) で確定
    end
    UI->>UI: 全件で最終モデルを作り直して再描画
```

### キーボードコマンド実行

キーは `BINDINGS` テーブル（#878）でフォーカス（スコープ）とキーの組から**コマンド ID** に
解決され、`WM_COMMAND` として自ウィンドウへ送り返される。これによりメニュー・コマンドバー由来の
コマンドと**同じ** `CommandHandler` の入口へ合流する。

```mermaid
sequenceDiagram
    participant WndProc as main_window.rs
    participant Key as keyboard/handler.rs
    participant Handler as command_handler.rs
    participant State as window_state.rs
    participant Job as job_manager.rs

    WndProc->>Key: handle_app_key_event(vkey)
    Key->>Key: BINDINGS でスコープ+キー → コマンド ID を解決
    Key->>WndProc: WM_COMMAND(コマンド ID) を SendMessageW
    WndProc->>Handler: CommandHandler::handle(wparam)
    Handler->>State: 状態取得（選択ファイル等）
    Handler->>Job: ジョブ投入（request_* / submit）
    Job-->>State: 完了を AppMessage で通知し UI 更新
```

> Enter / Backspace / Tab / Esc と `/` `:` `S`（Omnibar 起動）は、フォーカス文脈による
> カスケードが必要なため束縛テーブルには載せず、`dispatch` の特殊段で先に処理される。

---

## 6. テスト戦略

テスト方針・テスト種別・テスト関連ファイルについては [開発者ガイド](development/guide.md) を参照してください。

---

## 7. 追加リソース

- [概要](README.md) - プロジェクト概要・ビルド手順
- [機能仕様](specs/features.md) - ファイルシステム対応・実行モデル等
- [UI仕様](specs/ui/components.md) - ウィンドウ構成・コンポーネント仕様
- [コマンド仕様](specs/operations/commands.md) - 各コマンドの意味・動作仕様
- [キーバインド](specs/operations/keyboard.md) - キーボードショートカット一覧
- [開発者ガイド](development/guide.md) - コーディング規約・テスト戦略
- [TODO](development/todo.md) - 未実装機能一覧

---

## 8. 現状 (Current Status)

*   **TODO/FIXME**: 未配線処理を示す `TODO` コメントは 0 件（最後の 1 件だったツリーの属性変更は #1620 で配線済み。タイムスタンプ変更は #1527）。`FIXME` も 0 件。
*   **モジュール構成**: 全てのモジュールは `mod.rs` を使用しない新しいスタイルに移行済みです。
