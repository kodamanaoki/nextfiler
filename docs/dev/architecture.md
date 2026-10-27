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
        ConnectionFileSystem["connection_filesystem.rs (SFTP / FTP) / webdav_filesystem.rs / s3_filesystem/ / seafile_filesystem/ / mega_filesystem/ / wpd_filesystem/"]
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
│   ├── archive_encoding.rs        # 書庫のファイル名エンコーディングの指定（#1502）
│   ├── archive_password.rs        # 暗号化書庫のパスワード（書庫 1 つ単位で保持、#1397）
│   ├── auth_service.rs            # OAuth 認証フロー・トークン管理のユースケース
│   ├── auth_services.rs           # サービス種別 → AuthService の保管庫
│   ├── batch_rename.rs            # 一括リネームのヘッドレス中核（ルール適用・衝突検出）
│   ├── bulk_create.rs             # ファイル一括作成（連番名の組み立てと作成前判定、#2678）
│   ├── checksum_file.rs           # チェックサムファイル（`.sha256` 等）の書式化と解析（#1391）
│   ├── connection_manager_service.rs # 接続型 FS の保存済み接続を横断して束ねるユースケース（#1329）
│   ├── copy_verify.rs             # コピー後の検証（実際に書いたファイルの照合、#1387）
│   ├── duplicate_finder.rs        # 重複ファイル検索の段階比較（#879）
│   ├── file_hash.rs               # ファイル内容のハッシュ計算と期待値との突き合わせ（#643）
│   ├── file_signature.rs          # デジタル署名（Authenticode）の検証結果の型と依頼口（#1240）
│   ├── file_split.rs              # ファイルの分割と結合（#868）
│   ├── file_type_summary.rs       # ファイルタイプサマリー（拡張子別の内訳、#1467）
│   ├── folder_compare.rs          # 2ペイン間のフォルダー比較判定
│   ├── folder_size.rs             # フォルダーサイズのオンデマンド計算（#39）
│   ├── folder_size_cache.rs       # フォルダーサイズの永続キャッシュ（#1415）
│   ├── folder_sync.rs             # フォルダー同期（再帰走査と差分の転送化）
│   ├── history_manager.rs         # 履歴（前へ/次へ）管理・永続化
│   ├── home_model.rs              # ホーム画面（`home://`）に並べるカードの組み立て（#681）
│   ├── icon_tuning.rs             # アイコン取得の応答性チューニングの解決（#1374）
│   ├── incremental_matcher.rs     # インクリメンタルサーチの照合規則（#864 / #1469）
│   ├── item_condition.rs          # 名前＋メタデータ条件の照合（即時フィルター・タグ自動付与ルール共用）
│   ├── image_rotate.rs            # 画像ファイルそのものの回転の型と規則（無劣化の判定・EXIF の向き、#2016）
│   ├── item_model.rs              # リストビュー用アイテムモデル（ItemModel）
│   ├── item_model/                # grouping（グループ表示の見出し・折りたたみ）
│   ├── job_manager.rs             # ファイル操作ジョブの管理（JobManager）
│   ├── job_manager/               # jobs（操作ごとの FileJob 実装）/ scheduler（Exclusive のキー予約）/
│   │                              #   checksum_jobs / text_convert_jobs / image_rotate_jobs / diff_fetch / edit_write_back /
│   │                              #   flatten_descend / transfer_timestamps
│   ├── job_manager_test/          # JobManager の各種テスト（クロスFS・競合解決等）
│   ├── jump_list.rs               # ジャンプリストに載せる 2 カテゴリの組み立て（#799）
│   ├── launch_rules.rs            # 「どのファイル名をどの前置きで開くか」の表（#1384 / #1358 / #1919）
│   ├── list_export.rs             # 一覧の CSV/TSV エクスポートの整形（#1366）
│   ├── location_alias.rs          # 場所入力のフォルダーエイリアス展開規則（`/名前` `/$ラベル` `~`、#1461）
│   ├── mark_pattern.rs            # パターンマークの入力書式（スイッチ）。正規表現の解析は NameMatcher へ委譲
│   ├── migemo.rs                  # migemo（ローマ字検索）の辞書とクエリ展開（#864）
│   ├── migemo/                    # candidates / dictionary
│   ├── name_sort.rs               # ファイル名の自然順の並べ替え規則（#1357）
│   ├── nav_sync.rs                # 継続的パス同期モード（両ペインの連動）の純粋ロジック（#1432）
│   ├── navigator.rs               # ナビゲーションロジック本体
│   ├── navigator/                 # filesystem_router / scheme_provider / scheme_registry /
│   │                              #   path_resolver / cloud_file_systems / ancestry /
│   │                              #   navigation_history / sharing_url_resolver / item_location
│   ├── operation_log.rs           # 永続操作ログの型（対象・出どころ・結末・1 件、#1449）
│   ├── overlay_provider.rs        # アイテム状態オーバーレイの提供口（#479）
│   ├── pinned_folder_manager.rs   # 「ピン留め」セクションのピン一覧管理
│   ├── preview.rs                 # プレビュー描画基盤の抽象層（Win32 非依存）
│   ├── preview_exclusion.rs       # プレビューの自動読み込みを止める除外パターン（#1471）
│   ├── registered_folder_manager.rs # 登録フォルダー（ブックマーク）管理
│   ├── remote_edit.rs             # リモートファイルの編集セッションの判定（#1458）
│   ├── removable_drives.rs        # 取り外し可能ドライブの状態（取り外し中の文字を持つ純粋な状態、#1495）
│   ├── rename_tokens.rs           # 一括リネームの置換文字列に差し込むトークン（#2573 / #1370）
│   ├── roles_updater.rs           # 可視範囲のロール（アイコン等）解決の更新
│   ├── smart_paste.rs             # スマートペーストの純粋ロジック（作成名の組み立て・テキストのバイト列化・CF_DIB の解釈と PNG 化、#1367）
│   ├── smb_connection_service.rs  # SMB 接続のユースケース
│   ├── source_spool.rs            # 出所を一時ファイルへ読み切る（読み取りを閉じないと書けない FS。#2796 / #2800）
│   ├── subtree_mask.rs            # ジョブ側のマスク照合（保持スコープ・条件付きコピー / 移動 / 削除、#2577）
│   ├── tab_decoration_manager.rs  # タブの装飾（色・名前）のメモリ上の保持（#1437）
│   ├── tag_follow.rs              # ファイル操作へのタグ追従（#1319）
│   ├── tag_manager.rs             # ファイルタグのメモリ上の保持と問い合わせ（`TagStore` の実装、#641 / #1317）
│   ├── tag_rule.rs                # タグの自動付与ルール（#1455）
│   ├── text_convert.rs            # テキストの文字コード・改行コードの判定と一括変換（#1369）
│   ├── transfer_rate.rs           # ファイル操作の転送速度と残り時間の推定（#904）
│   ├── tree_item_model.rs         # ツリービュー用アイテムモデル
│   ├── unique_name.rs             # 生成物の一意名解決（`New File (2)` 等）
│   ├── update_check_service.rs    # 更新チェックの実行判断と結果判定（#803）
│   ├── viewer_rules.rs            # `V`（閲覧）の拡張子別振り分けの解決（#1384）
│   ├── visibility_filter.rs       # 列挙時の可視性フィルターの適用口（隠し属性・常時非表示パターン、#835 / #1457）
│   ├── watch_tuning.rs            # ディレクトリ監視のチューニング設定の解決（#1375）
│   └── web_open.rs                # クラウド項目を Office / ブラウザーのどちらで開くかの振り分け
├── domain/                         # ドメイン層
│   ├── acl.rs                     # 転送後のアクセス権（ACL）の扱い（#1583）
│   ├── archive_format.rs          # 作成できるアーカイブ形式（#866）
│   ├── archive_identity.rs        # 書庫の同一性（物理の根 + 成分列、#1972）
│   ├── archive_provider.rs        # ArchiveProvider トレイト・ArchiveEntry・拡張子判定
│   ├── auth.rs                    # 認証関連ドメインモデル
│   ├── bulk_dir_spec.rs           # 一括フォルダー作成の入力解釈（#1365）
│   ├── cloud_web_url.rs           # クラウド項目 → ブラウザー用 Web URL の変換
│   ├── config.rs                  # 設定データモデル
│   ├── confirm_policy.rs          # 操作確認ポリシー（どこで手を止めるか、#1484）
│   ├── connection_profile.rs      # 接続プロファイル（SFTP/FTP/WebDAV）と永続化トレイト
│   ├── connection_provider.rs     # 接続型FS のプロトコル固有点を切り出すトレイト
│   ├── connection_registry.rs     # 接続型 FS の保存済み接続を管理する抽象（#1329）
│   ├── credential.rs              # 資格情報モデル（Credential）と CredentialStore トレイト
│   ├── diff_target.rs             # 「差分ツールで比較」の対象選定（#1382）
│   ├── drop_target.rs             # ドロップ可否判定（D&D とメニュー操作で共用）
│   ├── error.rs                   # AppError 統一エラー型
│   ├── exclude_patterns.rs        # コピー/移動から除外するパターン（#1406）
│   ├── file_name.rs               # ファイル名の分解規則（語幹と拡張子の境界）
│   ├── file_system.rs             # FileSystem トレイト・ケイパビリティ群・FileItem 等コアデータ型
│   ├── file_type_group.rs         # 拡張子グループ（実行 / 書庫 / 画像 / 動画 / 音声 / 文書）の単一定義
│   ├── finish_action.rs           # ジョブ完了時アクション（#1460）
│   ├── fs_boundary_path.rs        # FS 境界パスへの子名連結規約
│   ├── fs_resolver.rs             # ロケーション → FileSystem の解決口（LocationFileSystemResolver）
│   ├── google_export.rs           # Google ドキュメント等の書き出し形式表（#1874 / #1885）
│   ├── internet_shortcut.rs       # `.url` の解釈（純粋部分）
│   ├── item_metadata.rs           # 項目メタデータ（EXIF・音声タグ・ページ数等）のモデル（#1385）
│   ├── job_ui.rs                  # ジョブ→UI 通知の抽象
│   ├── jump_list.rs               # ジャンプリストの項目モデルと公開の抽象（#799）
│   ├── link.rs                    # リンク作成の種別（LinkMode / LinkKind）と相対パス計算
│   ├── live_search.rs             # 検索結果一覧の監視イベントへの追従（#2250）
│   ├── mouse_gesture.rs           # マウスジェスチャの純粋ロジック（#1436）
│   ├── name_matcher.rs            # 表示名の照合規則（即時フィルター・パターン一括マーク・検索の term 共用）
│   ├── named_presets.rs           # 名前付き登録一覧の作法（一括リネーム・パターンマーク共用）
│   ├── office_uri.rs              # Office URI スキーム（`ms-excel:` 等）の組み立て
│   ├── overlay_state.rs           # アイテム状態オーバーレイの意味（#479）
│   ├── path_patterns.rs           # 場所を指すワイルドカードパターンの照合（#1375 / #1471）
│   ├── rename_assist.rs           # 単体リネームダイアログの補助（名前の整形・選択範囲、#2676）
│   ├── romaji.rs                  # ローマ字 → ひらがな読みの変換（migemo 検索、#864）
│   ├── search_backend.rs          # 検索バックエンドのプロバイダーレジストリ
│   ├── shell_new.rs               # 「新規作成」テンプレートのモデル
│   ├── shortcut.rs                # `.lnk` / `.url` のリンク先解決の抽象
│   ├── split_size.rs              # ファイル分割のサイズ指定とパート名の規約（#868）
│   ├── suspicious_name.rs         # 偽装を狙ったファイル名の検出（#1372）
│   ├── sync_status.rs             # クラウドストレージの 1 アイテム分の同期状態（#1105）
│   ├── tag.rs                     # ファイルタグのモデル（Tag / TagId / TagColor）と TagStore
│   ├── timestamp_shift.rs         # タイムスタンプの相対シフト（#1465）
│   ├── timestamp_tolerance.rs     # 更新日時の許容誤差（#1485）
│   ├── update_check.rs            # 更新チェックのバージョン比較と取得元の抽象（#803）
│   ├── user_command.rs            # ユーザー定義外部コマンドの引数テンプレート（#867）
│   ├── virtual_path.rs            # 物理/アーカイブ/クラウド統一パス型 本体
│   ├── virtual_path/              # parser / ops / display / url_normalizer / search_query / wsl /
│   │                              #   location_key / metadata_condition / unc / remote_scheme / tests
│   ├── visibility_filter.rs       # 列挙時の可視性の規則（隠し属性・常時非表示パターン、#835 / #1457）
│   ├── watcher.rs                 # 変更監視のケイパビリティ抽象（WatchableFileSystem）
│   ├── wildcard.rs                # ワイルドカードパターン → 正規表現の共通変換
│   └── zone_identifier.rs         # Mark of the Web（URL セキュリティゾーン）の意味づけ（#1373）
├── infrastructure/                 # インフラストラクチャ層
│   ├── local_filesystem.rs        # LocalFileSystem 本体
│   ├── local_filesystem/          # query / crud / link / transfer / archive / archive_source / validation /
│   │                              #   progress_sink / shell_action / win32_error_codes / acl / ntfs_attributes /
│   │                              #   resource_key / write_denied / total_bytes / unbuffered_read /
│   │                              #   extract_output / elevation_probe / tests
│   ├── archive_filesystem.rs      # アーカイブFS 実装（物理書庫の ZIP のみ書き込み可。+ writable）
│   ├── archive_wiring.rs          # 書庫ごとの値（エンコーディング・鍵）を provider へ配線する（#1972）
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
│   ├── pcloud_filesystem.rs       # pCloud 固有点（+ models/provider/reader/writer）
│   ├── connection_filesystem.rs   # 接続型（非HTTP）FS の共通基盤（+ pool / mock）
│   ├── sftp_filesystem.rs         # SFTP FS（+ session/transfer/host_key/repository 等）
│   ├── ftp_filesystem.rs          # FTP/FTPS FS（+ session/transfer/repository 等）
│   ├── webdav_filesystem.rs       # WebDAV FS 独立実装（+ client/propfind/digest/transfer 等）
│   ├── s3_filesystem.rs           # S3 / S3 互換 FS 独立実装（#407。+ client/sigv4/xml/transfer/connections/repository 等）
│   ├── seafile_filesystem.rs      # Seafile FS 独立実装（#2537。+ client/transfer/connections/repository 等）
│   ├── mega_filesystem.rs         # MEGA FS 独立実装（#2536。+ crypto/hashcash/client/tree/path/transfer/connections/repository 等）
│   ├── wpd_filesystem.rs          # WPD（MTP/PTP）デバイス FS（#1401。③ ConnectionFileSystem に載る。+ com/object_tree/provider/transfer/devices）
│   ├── devices_root_filesystem.rs # 「デバイス」セクション（`devices://`）の子（接続中の WPD デバイス）を供給する疑似 FS
│   ├── smb_filesystem.rs          # SMB 共有の接続管理（+ connection.rs）。FS 実装ではない
│   ├── server_share_filesystem.rs # サーバーだけの UNC（`\\HOST`）の共有一覧を供給する疑似 FS（#1489）
│   ├── shell_filesystem.rs        # シェルネームスペース（ごみ箱等）
│   ├── search_filesystem.rs       # 検索結果（`search://`）を供給する疑似 FS
│   ├── everything_search.rs       # voidtools Everything を検索の外部索引にする（#651。+ ipc/syntax/coverage）
│   ├── tag_aggregate_filesystem.rs # タグの横断集約（`tag://{id}`）を供給する疑似 FS
│   ├── unresolved_filesystem.rs   # まだ解決できていない場所の埋め草 FS（#1802）
│   ├── section_root_filesystem.rs # セクション疑似ルート共通実装
│   ├── drives_root_filesystem.rs / cloud_root_filesystem.rs / pinned_root_filesystem.rs /
│   │   synced_folders_filesystem.rs / home_root_filesystem.rs /
│   │   wsl_root_filesystem.rs     #   各セクションの子供給（`drives://` 等）
│   ├── onedrive_root_filesystem.rs / sharepoint_root_filesystem.rs # クラウドのトップ/サイト疑似FS
│   ├── recent_files.rs            # ホーム画面の「最近のファイル」（Recent フォルダーの `.lnk` の解決）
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
│   ├── zip_utils.rs               # ZIP の閲覧側・展開側が共有するユーティリティ（鍵エラーの型付け・パスワード候補・エントリ名の復号と正規化・日時変換）
│   ├── code_page.rs               # Windows コードページによるバイト列の復号（#1502 / #1633）
│   ├── dos_time.rs                # MS-DOS 形式の日時の変換（ZIP / RAR / CAB / LZH）
│   ├── preview_resolver.rs        # ネイティブプレビュー解決（WIC / IPreviewHandler）
│   ├── wic_image.rs               # WIC による画像デコードの共用（プレビュー・サムネイル）
│   ├── image_rotate.rs            # WIC で画像ファイルを回して書き戻す（#2016）
│   ├── replace_file.rs            # 一時ファイルの中身で既存ファイルを原子的に置き換える（ReplaceFileW。書庫の編集・画像の回転）
│   ├── thumbnail.rs               # サムネイル生成（IShellItemImageFactory）
│   ├── system_icon.rs             # システムイメージリストのアイコン索引解決
│   ├── item_metadata.rs           # 項目メタデータ（EXIF・音声タグ等）の読み取りと解決バックエンド（#1385）
│   ├── sync_status.rs             # クラウド同期状態の解決バックエンド（#1105）
│   ├── overlay.rs / overlay/      # アイテム状態オーバーレイの提供元の具体実装（#479。+ git_status）
│   ├── shortcut.rs / internet_shortcut.rs # `.lnk` / `.url` の解決実装
│   ├── shell_new.rs               # 「新規作成」テンプレートの列挙・生成
│   ├── external_open.rs           # 外部アプリ／既定ブラウザーで URI を開く
│   ├── external_app_launch.rs     # 設定に登録した外部アプリ（ビューアー・エディター）での起動（#855 / #1490）
│   ├── explorer_launch.rs         # カレントフォルダーをエクスプローラーで開く（#1360）
│   ├── terminal_launch.rs         # ターミナル起動（OS の既定のターミナル アプリに従う）
│   ├── user_command_launch.rs     # ユーザー定義外部コマンドの起動（#867）
│   ├── process_launch.rs          # 外部プロセス起動の共通部
│   ├── process_exit_wait.rs       # 起動した外部プロセスの終了待ち（#1458）
│   ├── diff_tool.rs               # 外部差分ツールの検出と起動（#1382）
│   ├── diff_temp.rs               # 差分ツールへ渡すリモートファイルの一時置き場（#1382）
│   ├── elevation_trust.rs         # 管理者として起動してよいパスかの DACL 判定（#1360）
│   ├── authenticode.rs            # Authenticode 署名の検証（`WinVerifyTrust`、#1240）
│   ├── zone_identifier.rs         # `Zone.Identifier`（Mark of the Web）の読み取り・削除（#1373）
│   ├── restart_manager.rs         # ファイルを掴んでいるプロセスの問い合わせ（Restart Manager、#1348）
│   ├── power.rs                   # 電源操作（スリープ / 休止 / シャットダウン、#1460）
│   ├── startup_registration.rs    # サインイン時の自動起動（スタートアップ登録、#1441）
│   ├── keyboard_layout.rs         # 装着中のキーボード配列の判定（#1529）
│   ├── jump_list.rs               # タスクバーのジャンプリスト登録（#799）
│   ├── registry.rs                # Windows レジストリ読み取りの共有ラッパ
│   ├── single_instance.rs         # シングルインスタンス化 + 名前付きパイプ IPC（+ pipe / protocol）
│   ├── app_paths.rs               # アプリのデータファイル（`config.toml` 等）の置き場所
│   ├── config_repository.rs / config_migration.rs # config.toml 読み書き・スキーマ移行
│   ├── tag_repository.rs          # ファイルタグの永続化（`tags.toml`）
│   ├── tab_set_repository.rs      # タブセットの永続化（`tab_sets.toml`）
│   ├── folder_size_cache_repository.rs # フォルダーサイズの永続キャッシュの読み書き（`folder_sizes.toml`）
│   ├── settings_archive.rs        # 設定一式の書き出し / 読み込み（zip + マニフェスト）
│   ├── operation_log_repository.rs # 永続操作ログ（`operation_log.jsonl`）の読み書きと書き込みスレッド（#1449）
│   ├── smb_connection_repository.rs # SMB 接続情報の永続化
│   ├── github_release_source.rs   # GitHub Releases から最新リリースを取得する `ReleaseSource` 実装（#803）
│   ├── migemo_dict_loader.rs      # migemo 辞書ファイルの読み込み（#864）
│   ├── dos_device.rs              # ドライブ文字の割り当て（`subst` 相当、#1414）
│   ├── network_drive.rs           # ネットワークドライブの割り当て・切断・照会（#1378）
│   ├── network_path.rs            # パスがネットワーク越しかの I/O なし判定（#1374）
│   ├── network_reachability.rs    # ネットワーク共有の到達性プローブ（#1376）
│   ├── known_network_hosts.rs     # 「ネットワーク」フォルダーへ補う既知の SMB サーバー（#2561）
│   ├── known_folder_names.rs      # 既知フォルダーの実パス → ローカライズ表示名の表（#2320）
│   ├── device_eject.rs            # ドライブの安全な取り外しの要求（#1495）
│   ├── path_identity.rs           # ファイルシステムへ触らないパスの同一性判定
│   ├── win32_path.rs              # Win32 へパスを渡すときの UTF-16 変換
│   ├── user_sid.rs                # 現在のプロセスのユーザー SID の取得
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
│   │   ├── folder_bar.rs          # フォルダーバー（登録フォルダー常設バー #1431。+ event_handler/renderer/state/accessible）
│   │   ├── home_view.rs           # ホーム画面（`home://`）のカードビュー（+ event_handler/layout/renderer/state）
│   │   ├── info_tip.rs            # 項目 hover のインフォチップ
│   │   ├── job_history.rs         # 完了ジョブのセッション内履歴（#2020）
│   │   ├── job_list.rs            # ジョブ一覧の行組み立て（#2019）
│   │   ├── menu.rs / menu_builder.rs # メニューバー
│   │   ├── notification_history.rs # トースト通知の履歴（#1411）
│   │   ├── operation_log.rs       # 永続操作ログの行・詳細の組み立てと検索（#1449）
│   │   ├── omnibar.rs             # Omnibar（統合入力欄）のモード定義
│   │   ├── pane.rs                # ペイン管理
│   │   ├── path_completion.rs / path_completion_session.rs # パス入力のサブフォルダー補完の規則・状態機械（#1377 / #2317）
│   │   ├── scheme_completion.rs   # パス編集のリモートスキーム入力補助の規則（#1493）
│   │   ├── popup_menu.rs          # Windows 11 スタイルの自前ポップアップメニュー（+ popup_menu/）
│   │   ├── preview_host.rs        # プレビュー描画ホスト（+ handler_session: IPreviewHandler のワーカー）
│   │   ├── specs.rs               # ビュー操作トレイト・DPI 対応サイズ定数
│   │   ├── split_drop_overlay.rs  # タブを右端へ運ぶ間に新しいペインの範囲を示す半透明の目印（#1497）
│   │   ├── status_bar.rs          # ステータスバー
│   │   ├── tab_control.rs         # タブコントロール（+ event_handler/renderer/state）
│   │   ├── toast_notification.rs  # トースト通知
│   │   ├── toolbar.rs             # コマンドバー（+ commands/event_handler/renderer/state）
│   │   ├── tooltip.rs             # 矩形単位のツールチップ
│   │   ├── undo_history.rs        # 取り消し履歴の一覧の行モデル（#1463）
│   │   └── view_factory.rs        # ビュー生成ファクトリ
│   ├── itemviews/                 # オーナードロー統一ビュー基盤
│   │   ├── item_list_view.rs      # ItemListView 本体（リスト/ツリー両モード）
│   │   ├── item_list_view/        # renderer / input / dnd / inline_edit / node_ops /
│   │   │                          #   placeholder / ports / selection_ops / view_ops /
│   │   │                          #   accessible / uia / auto_hide / autofit / gesture / group_focus /
│   │   │                          #   label_layout / rubber_band / scroll_markers / search_highlight
│   │   ├── columns.rs             # 列レジストリ（ColumnDef テーブル）
│   │   ├── controller.rs          # 入力・状態制御
│   │   ├── layouter.rs            # 行・列レイアウト計算（+ layouter/grid_groups）
│   │   ├── file_colors.rs         # 拡張子別の色分け・隠しファイルの淡色・偽装名の警告色
│   │   ├── overlay_badges.rs      # アイテム状態オーバーレイの色解決と行への反映
│   │   ├── tag_badges.rs          # ファイルタグの色解決と行への反映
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
│   │   ├── about_dialog.rs / shortcut_help_dialog.rs # バージョン情報・ショートカット一覧（チートシート）
│   │   ├── cloud_connections_dialog.rs / cloud_connection_edit_dialog.rs # クラウド接続管理
│   │   ├── sharepoint_site_dialog.rs # SharePoint サイト入力
│   │   ├── smb_connect_dialog.rs / smb_connections_dialog.rs # SMB 接続
│   │   ├── sftp_connect_dialog.rs / ftp_connect_dialog.rs / webdav_connect_dialog.rs # 接続型FS
│   │   ├── s3_connect_dialog.rs / seafile_connect_dialog.rs / mega_connect_dialog.rs # S3 / Seafile / MEGA の接続入力
│   │   ├── connections_dialog.rs / connect_flow.rs # 接続型FS の接続管理（#1329）と接続確立フロー
│   │   ├── archive_password_dialog.rs # 暗号化書庫のパスワード入力
│   │   ├── bulk_create_dialog.rs / text_convert_dialog.rs # ファイル一括作成・文字コード/改行コード一括変換
│   │   ├── checksum_create_dialog.rs / checksum_verify_dialog.rs / file_verify_dialog.rs # チェックサム・ファイル検証
│   │   ├── duplicate_dialog.rs / duplicate_options_dialog.rs # 重複ファイル検索
│   │   ├── exclude_pattern_dialog.rs / export_list_dialog.rs / file_type_summary_dialog.rs # 除外コピー・一覧エクスポート・タイプサマリー
│   │   ├── finish_action_countdown_dialog.rs # ジョブ完了時アクションのカウントダウン
│   │   ├── job_list_dialog.rs / notification_history_dialog.rs / undo_history_dialog.rs / transfer_report_dialog.rs # 各種履歴・一覧
│   │   ├── operation_log_dialog.rs # 操作ログ（検索・詳細・エクスポート、#1449）
│   │   ├── keybinding_edit_dialog.rs / launch_rule_edit_dialog.rs / user_command_edit_dialog.rs # 設定パネルの 1 件編集
│   │   ├── tag_manage_dialog.rs / tag_rules_dialog.rs # タグの管理・自動付与ルール
│   │   ├── path_completion_popup.rs / settings_transfer.rs # サブフォルダー補完の候補リスト・設定の書き出し/読み込みのフロー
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
│   │   ├── binding.rs             # キー束縛テーブル（BINDINGS。+ parse / merge / keymap_draft）
│   │   ├── cheat_sheet.rs         # ショートカット一覧（チートシート）の内容モデル
│   │   ├── global_hotkey.rs       # グローバルホットキーの chord の解釈・検証
│   │   ├── constants.rs           # キーコード定数
│   │   ├── handler.rs             # キーイベントハンドラー（エントリーポイント）
│   │   ├── handlers/              # global / list_view / tree_view / address_bar /
│   │   │                          #   command_input / filter_input / preview 別ハンドラー
│   │   ├── key_mapping.rs         # キーコード→定数マッピング
│   │   ├── navigation.rs / search.rs / tab_ops.rs # 系統別のキー処理
│   ├── windows/                   # ウィンドウ管理
│   │   ├── main_window.rs         # メインウィンドウ本体
│   │   ├── shared_services.rs     # プロセス単位の共有サービス群（#798）
│   │   ├── window_registry.rs     # 開いている窓の台帳（#798）
│   │   ├── ui_thread.rs           # OLE/GDI+ 初期化とメッセージループ（#798）
│   │   ├── main_window/           # app_message / app_messages / input / layout / lifecycle / placement
│   │   ├── attention.rs           # ジョブ完了時・入力待ち時の注意喚起（#2669）
│   │   ├── finish_action.rs       # ジョブ完了時アクションの予約と「処理中」の台帳（#1460）
│   │   ├── home_view_notify_handler.rs # ホームビューからの WM_NOTIFY の処理
│   │   ├── resident.rs            # 常駐運用（タスクトレイ・グローバルホットキー、#1441。+ host / tray_menu）
│   │   ├── main_window_actions.rs / main_window_initializer.rs / main_window_layout.rs
│   │   ├── pane_layout.rs         # ペインレイアウト（+ single / dual）
│   │   ├── file_operation_notifier.rs # ファイル操作通知
│   │   ├── job_ui_delegate.rs     # JobUi トレイトの UI 側実装
│   │   ├── listview_notify_handler.rs / treeview_notify_handler.rs # 通知処理
│   │   ├── window_state.rs        # ウィンドウ状態管理本体
│   │   └── window_state/          # state / 各種 controller / tab / search / tree など（後述）
│   ├── command_handler.rs         # コマンドハンドラー本体
│   ├── command_registry.rs        # コマンドの単一レジストリ（メニュー/コマンドバー共用。+ user_entries）
│   ├── accessibility.rs           # 支援技術へコントロールの名前を出す共通処理（#802。+ accessibility/bar）
│   ├── motion.rs                  # Fluent モーション（hover の短いフェード、#682。+ motion/window_fade）
│   ├── breadcrumb.rs              # パンくずセグメントの生成
│   ├── location_alias_sources.rs  # フォルダーエイリアス展開へ実機の情報（登録一覧・既知フォルダー・ボリューム）を差し込む供給元
│   ├── components.rs / dialogs.rs / keyboard.rs / windows.rs / itemviews.rs / panels.rs # モジュール定義
│   ├── constants.rs               # 定数定義（レイアウト・タイマー等）
│   ├── dark_mode.rs               # ダークモード判定・適用
│   ├── theme.rs                   # テーマ管理（配色。+ color_tokens / typography）
│   ├── icon_helper.rs             # ファイルアイコン取得・アプリアイコン（#2193）
│   ├── image_loader.rs            # SVG/画像のロードと描画
│   ├── glyph_icon.rs              # Segoe Fluent Icons グリフ・独自アイコン（SVG）→ HICON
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
│   ├── mocks/                     # file_system_mock / archive_mock / service_mock /
│   │                              #   job_ui_mock / ui_mock / chunk_strategy_mock / cloud_auth_mock
│   └── （補助）                   # modal_pump / wait / temp_files / recycle_bin / source / i18n /
│                                  #   zip_fixtures / links / long_paths / abnormal_names ほか
├── utils/windows.rs                # Win32 共通ユーティリティ
├── app_icon.rs                     # アプリアイコン `.ico` の生成と読み取り（#2193）
├── third_party_licenses.rs         # 同梱するサードパーティーのライセンス告知（#1513）
├── bin/                            # gen_app_icon / gen_third_party_licenses（生成用ツール）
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
| `virtual_path.rs`     | 物理パス・アーカイブ内パス・各クラウド URL を統一的に扱う `VirtualPath` 型（`virtual_path/` に parser/ops/display/url_normalizer/search_query/wsl/location_key/metadata_condition/unc/remote_scheme を分割。`location_key` は場所ごとの設定を引く照合キー #2302、`metadata_condition` は検索・即時フィルターのメタデータ条件 #2572、`unc` はサーバーだけの UNC（`\\HOST`）の判別 #1489、`remote_scheme` は手で打てる接続型スキームの表 #1493） |
| `archive_provider.rs` | アーカイブ操作のための `ArchiveProvider` トレイトと拡張子判定          |
| `file_name.rs`        | 「どこからが拡張子か」の単一規則 `split_stem_ext`。一括リネーム（#43）の拡張子保持と、名前列・グリッドのラベルの中間省略（#1470 / #1554）が共有する |
| `search_backend.rs`   | 検索（`search://`）バックエンドのプロバイダーレジストリ（#886）           |
| `fs_resolver.rs`      | ロケーション → `FileSystem` の解決口 `LocationFileSystemResolver`（#652 / #1318 / #2138）。合成ビュー（検索の起点・タグ集約の項目）とタグ掃除（背景スレッドでキーごと）が application 層のスキームレジストリへ戻るための一方向のトレイト。実在の門番を持たない `resolve_location_unverified` を併せ持つ（タグ集約の項目とタグ掃除はこちら。門番つきは検索の起点だけ、#2142）。走査 1 回の中だけ同じ書庫の FS を共有する `ScopedLocationResolver`（#2146）もここ |
| `tag.rs`              | ファイルタグ（#641 / #1317）のモデル `Tag` / `TagId` / `TagColor` と保持口 `TagStore`。詳細: [`specs/ui/tags.md`](specs/ui/tags.md) |
| `auth.rs`             | 認証関連のドメインモデル（アカウント種別・トークン等）                  |
| `credential.rs` / `connection_profile.rs` | 資格情報 `Credential` と接続プロファイル `ConnectionProfile`、およびその永続化トレイト（`CredentialStore` / `ConnectionProfileStore`） |
| `connection_provider.rs` | 接続型（非HTTP）FS のプロトコル固有点を切り出すトレイト（#890）      |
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
| `acl.rs`              | 転送（コピー / 移動）後のアクセス権（ACL）の扱い（#1583）。既定は Windows の既定のままでセキュリティ記述子には触らない |
| `archive_format.rs`   | 作成できるアーカイブ形式（#866）。閲覧側の `ArchiveProvider` とは別に、書き出す形式を決める |
| `archive_identity.rs` | 書庫の同一性（#1972）。物理ファイルとして存在する根と、その中を辿る成分列の 2 つで「どの書庫か」を表す |
| `bulk_dir_spec.rs`    | 一括フォルダー作成（#1365）の入力解釈。1 本の入力欄から作るフォルダーの階層列を取り出す純粋関数群 |
| `confirm_policy.rs`   | 操作確認ポリシー（#1484）。どこで手を止めるかを設定から解いた形 |
| `connection_registry.rs` | 接続型 FS の保存済み接続を管理する抽象（#1329）。各接続ホルダー（infrastructure）が実装し、接続管理 UI が使う |
| `diff_target.rs`      | 「差分ツールで比較」の対象選定（#1382）。UI 型に依存しない純関数 |
| `exclude_patterns.rs` | コピー / 移動から除外するパターン（`*.tmp;node_modules/`、#1406） |
| `file_type_group.rs`  | 拡張子グループ（実行 / 書庫 / 画像 / 動画 / 音声 / 文書）の単一定義 |
| `finish_action.rs`    | ジョブ完了時アクション（#1460）。プロセス内の全ファイル操作ジョブが終わったときに 1 回だけ実行する予約の型 |
| `google_export.rs`    | Google ドキュメント等のネイティブ形式を持ち出せるバイト列へ書き出すときの形式表（#1874 / #1885） |
| `item_metadata.rs`    | 項目メタデータ（EXIF 撮影日時・画像サイズ・音声タグ・文書のページ数、#1385）のモデル。読み取りは infrastructure の `item_metadata` |
| `jump_list.rs`        | タスクバーのジャンプリスト（#799）の項目モデルと公開の抽象 |
| `live_search.rs`      | 検索結果一覧の追従（#2250）。`watch_subtree` が届ける変更を再照合して差分にする `LiveSearchFileSystem` |
| `mouse_gesture.rs`    | マウスジェスチャ（#1436）の純粋ロジック。右ボタン押下中の移動を方向列へ変換して照合する |
| `overlay_state.rs`    | アイテム 1 件に重ねる「状態」の意味（#479） |
| `path_patterns.rs`    | 場所を指すワイルドカードパターン（`\\server\*`・`Z:\*`）の照合（自動更新の除外 #1375・プレビューの自動読み込みの除外 #1471） |
| `rename_assist.rs`    | 単体リネームダイアログの補助（#2676）。名前の整形と、現在名の部分の切り出し |
| `romaji.rs`           | ローマ字 → ひらがな読みの変換（migemo 対応のインクリメンタルサーチ、#864） |
| `split_size.rs`       | ファイル分割のサイズ指定とパート名の規約（#868） |
| `suspicious_name.rs`  | 偽装を狙って組まれたファイル名（拡張子が実際と違って見える名前）の検出（#1372） |
| `sync_status.rs`      | クラウドストレージの 1 アイテム分の同期状態（#1105） |
| `timestamp_shift.rs`  | タイムスタンプの相対シフト（#1465）。元の日時を基準に一定量ずらす指定 |
| `timestamp_tolerance.rs` | 更新日時の許容誤差（#1485）。どこまでの差を「同時刻」とみなすかを設定から解いた形 |
| `update_check.rs`     | 更新チェック（#803）の純粋ロジック。リリースタグのバージョン比較と取得元の抽象 |
| `user_command.rs`     | ユーザー定義外部コマンド（ランチャー）の引数テンプレート（#867） |
| `visibility_filter.rs` | 列挙時の可視性の規則（隠し属性 #835 + 常時非表示パターン #1457）。再帰する列挙も同じ規則を使うため domain に置く |
| `zone_identifier.rs`  | Mark of the Web（`Zone.Identifier`）の URL セキュリティゾーンの意味づけ（#1373） |
| `error.rs`            | 統一エラー型 `AppError` と i18n メッセージキーマッピング               |

#### ケイパビリティ・トレイト（能力ベース設計）

`FileSystem` は**読み取りの最小契約**だけを持ち、それ以外の能力は個別のトレイトへ切り出されている。
FS はサポートする能力だけを実装し、`FileSystem` 側のアクセサをオーバーライドして自身を返す。
アクセサの既定はいずれも `None` で、**呼び出し側は `None` を「その能力が無い」として扱い、
フォールバックするか操作を弾く**（#695 で `WritableFileSystem` へ統合、#693 で監視を能力化）。

| ケイパビリティ            | アクセサ                | 実装する FS                             | `None` のときの扱い                       |
| ------------------------- | ----------------------- | --------------------------------------- | ----------------------------------------- |
| `WritableFileSystem`      | `as_writable()`         | ローカル / `GraphFileSystem` / `RestCloudFileSystem` / WebDAV / S3 / Seafile / MEGA / `ConnectionFileSystem`（SFTP・FTP） / アーカイブ FS（物理書庫の ZIP のみ。#1477） | 読み取り専用（ネストした書庫・ZIP 以外の書庫・疑似ルート FS） |
| `CompressibleFileSystem`  | `as_compressible()`     | ローカルのみ                            | 圧縮/展開コマンドの入口ガードが弾く       |
| `ShellActionFileSystem`   | `as_shell_actionable()` | ローカル / シェルネームスペース          | `as_web_openable()` へフォールバック      |
| `WebOpenableFileSystem`   | `as_web_openable()`     | `GraphFileSystem` / `RestCloudFileSystem` / WebDAV / Seafile（#857 / #858） | 外部で開く手段が無い                      |
| `ExportableFileSystem`    | `as_exportable()`       | `RestCloudFileSystem`（実際に変換するのは Google Drive のネイティブ形式だけ。#1874。書き出す形式は設定で選べる #1885） | どの項目もそのまま `open_read` で運ぶ |
| `WatchableFileSystem`     | `as_watchable()`        | ローカルのみ                            | 監視なし（手動更新のみ）                  |
| `SearchableFileSystem`    | `as_searchable()`       | `GraphFileSystem` / `RestCloudFileSystem` / シェルネームスペース（#1301。サーバーサイド検索 API を持つ FS） | 検索バックエンドが配下の再帰走査へフォールバックする |
| `LiveSearchFileSystem`    | `as_live_search()`      | `SearchFileSystem`（#2250。走査——再帰 walk・外部索引——で集めた結果で、基底 FS が `as_watchable()` を持ち、条件が空でなく、空フォルダー検索（`empty:folders`）でないものだけ） | 検索結果は追従しない（手動更新へフォールバック） |

`SearchFileSystem`（`search://`）は自前では持たず、`as_writable()` / `as_shell_actionable()` /
`as_web_openable()` / `as_exportable()` を検索元 FS へそのまま委譲する（検索結果の項目パスは
実体の完全なロケーション——ローカルなら絶対パス、クラウドなら URL やフラット ID——であるため。
#1715）。ただし `as_compressible()` だけは明示的に `None` を返す（圧縮の宛先既定パスが検索 URL に
なり実体を持たないため）。`as_live_search()` は逆に自前の判定で答える（上の表のとおり、条件を満たす
検索だけが自分自身を返す）。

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
`needs_source_closed_before_write()` / `resolve_existing()` など）。ID ベースのクラウドとパスベースの FS の違いを、呼び出し側の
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
| `batch_rename.rs`              | 一括リネームのヘッドレス中核（ルール適用・段を同時に掛ける合成ルール・新旧名算出・衝突検出・一括 Undo 用の逆操作構築、#934 / #1386） |
| `folder_compare.rs` / `folder_sync.rs` | 2 ペイン間のフォルダー比較判定（#861）と、それを使った再帰同期の差分算出（#940） |
| `preview.rs`                   | プレビュー描画基盤の抽象層（Win32 非依存の型と純粋ロジック、#795）                                                                    |
| `web_open.rs`                  | クラウド上のファイルをデスクトップ Office とブラウザーのどちらで開くかの振り分け（#857 / #858 / #1063） |
| `unique_name.rs`               | 生成物の一意名解決（`New File (2)` 等の採番、#541 / #774 / #1079）                                                                   |
| `item_condition.rs` | 検索トークン文法を「名前部（`NameMatcher`）＋メタデータ部（`SearchMatcher`）」に分けて照合する（即時フィルター #1356・タグ自動付与ルール #1455・パターン一括マーク・ユーザーコマンドの `when` で共用。`content:` / `empty:` / `tag:` は落として報告。メタデータ条件は `parse_for_listing` で残し、一覧系は走査済みの値で #2572 / #2578、条件付き操作・保持スコープはジョブが 1 件ずつ読んで #2577 評価する） |
| `mark_pattern.rs`              | パターンマーク（`G`）の入力書式（#1487）。スイッチ（`-D` / `-F` / `-U` / `-!` / `--`）を解析し、パターン本体は `NameMatcher`（`m/…/` の正規表現を含む、#1444）へ委譲する |
| `location_alias.rs`            | アドレス欄・移動先ダイアログ・宛先ダイアログ（#2706）のフォルダーエイリアス（`/名前` `/$ラベル` `~`、#1461）を展開後の場所文字列へ変える純粋規則（`expand` / `alias_form_name` / `is_valid_alias`）。登録一覧・既知フォルダー・ボリューム列挙は `AliasSources` トレイトで受け取り、infrastructure には依存しない（実体は presentation の `location_alias_sources.rs` が差し込む）。詳細: [`specs/ui/address_bar.md`](specs/ui/address_bar.md) §12 |
| `registered_folder_manager.rs` | 登録フォルダー（ブックマーク）の管理。詳細: [`specs/operations/registered_folders.md`](specs/operations/registered_folders.md) |
| `pinned_folder_manager.rs`     | 左ペイン「ピン留め」セクションのピン一覧の管理（#657。登録フォルダーとは独立）        |
| `smb_connection_service.rs`    | SMB 接続のユースケース                                                                                                                |
| `removable_drives.rs`          | 取り外し可能ドライブの状態（#1495）。「取り外し可能な文字 → 取り外し対象のデバイスノード」と「取り外し中の文字」を持つ純粋な状態で、I/O はしない（判定は `EjectController` の背景スレッドが書き込む）。**このレイヤーで唯一のプロセス全体の `static`**——デバイスは全窓に共通で、取り外し中の除外は全窓の監視（`WatchState::allows`）に効かせる必要があるため |
| `bulk_create.rs`               | ファイル一括作成（#2678）の名前の組み立て（前置き + ゼロ埋めの番号 + 後置き + 拡張子）と作成前の判定 |
| `checksum_file.rs` / `file_hash.rs` | チェックサムファイル（`.sha256` / `.sha1` / `.md5` / `.sfv`）の書式化と解析（#1391。I/O を持たない純関数）と、ファイル内容のハッシュ計算・期待値との突き合わせ（#643） |
| `file_signature.rs`            | デジタル署名（Authenticode）の検証結果の型と依頼口（#1240）。実装は `infrastructure::authenticode` |
| `copy_verify.rs`               | コピー後の検証（#1387）。ジョブが転送で実際に書いたファイルの `(出所, 着地)` を集めて照合する |
| `duplicate_finder.rs`          | 重複ファイル検索の段階比較（#879）。サイズ → 先頭ブロック → 全体の順に絞る |
| `file_split.rs`                | ファイルの分割と結合（#868）。`open_read` / `open_write` だけを相手にするのでどの FS からでも動く。読み取りを閉じないと書けない FS（WPD）では `source_spool.rs` で読み切ってから書く（#2800） |
| `source_spool.rs`              | 出所を一時ファイルへ読み切る（#2796）。同じ端末の中の転送（`job_manager`）と分割・結合（`file_split.rs`）が共用する |
| `file_type_summary.rs`         | ファイルタイプサマリー（#1467）。一覧の項目を拡張子別に数える |
| `folder_size.rs` / `folder_size_cache.rs` | フォルダーサイズのオンデマンド計算（#39）と、その永続キャッシュ（#1415。永続化は infrastructure の `folder_size_cache_repository`） |
| `text_convert.rs`              | テキストファイルの文字コード・改行コードの判定と一括変換（#1369）。純関数で、読み書きはジョブが行う |
| `image_rotate.rs`              | 画像ファイルそのものの回転（#2016）の型（`QuarterTurn` / `RotateMode` / `RotateResult`）と依頼口 `ImageRotator`、JPEG の SOF から MCU を読んで無劣化で回せるかを決める純関数、EXIF の鏡像の向きで回す向きを反転する規則。実装は `infrastructure::image_rotate`（presentation が注入する。`file_signature` と同じ形） |
| `list_export.rs`               | 一覧の CSV/TSV エクスポート（#1366）の行の組み立てと書式化 |
| `operation_log.rs`             | 永続操作ログ（#1449）の純粋な型（`SubjectItem` / `OperationSubjects` / `OperationLogEntry` / `LogOrigin` / `LogOutcome`）。ジョブが `FileJob::log_subjects` で対象を宣言し、完了通知が運ぶ。詳細: [`architecture/job_queue_visibility.md`](architecture/job_queue_visibility.md) |
| `transfer_rate.rs`             | ファイル操作の転送速度と残り時間の推定（#904） |
| `tag_manager.rs` / `tag_follow.rs` / `tag_rule.rs` | ファイルタグのメモリ上の保持と問い合わせ（`TagStore` の実装、#641 / #1317）、ファイル操作へのタグ追従（#1319）、タグの自動付与ルール（#1455） |
| `tab_decoration_manager.rs`    | タブの装飾（色・名前）のメモリ上の保持（#1437）。パスごとに保持し、両方未設定のエントリは持たない |
| `connection_manager_service.rs` | 接続型 FS（SFTP / FTP / WebDAV / S3 等）の保存済み接続を `ConnectionRegistry` として束ねる接続管理のユースケース（#1329） |
| `archive_encoding.rs` / `archive_password.rs` | 書庫 1 つ単位の読み方の指定——ファイル名の文字コード（#1502）と暗号化書庫の鍵（#1397） |
| `subtree_mask.rs`              | ジョブ側のマスク照合（保持スコープ #2229・条件付きコピー / 移動 #1451・条件付き削除 #2240・フォルダーサイズの絞り込み）。メタデータ条件も含めて評価する（#2577） |
| `visibility_filter.rs`         | 列挙時の可視性フィルターの適用口（隠し属性 #835 + 常時非表示パターン #1457）。規則本体は domain の `visibility_filter` |
| `watch_tuning.rs` / `icon_tuning.rs` / `preview_exclusion.rs` | 設定の生の値を使う側が扱う形へ解決する——監視のデバウンス・閾値・除外（#1375）、アイコン取得の応答性（#1374）、プレビューの自動読み込みの除外パターン（#1471） |
| `launch_rules.rs` / `viewer_rules.rs` | 「どのファイル名をどの前置きで開くか」の表（#1384 / #1358 / #1919）と、`V`（閲覧）の拡張子別振り分けの解決（#1384） |
| `incremental_matcher.rs` / `migemo.rs` | インクリメンタルサーチの照合規則（#864 / #1469）と、migemo（ローマ字による日本語検索）の辞書・クエリ展開（#864。辞書ファイルは同梱しない） |
| `name_sort.rs`                 | ファイル名の自然順の並べ替え規則（#1357）。連番を数値として比較する |
| `nav_sync.rs`                  | 継続的パス同期モード（#1432）の純粋ロジック。片側が動いたら反対側の行き先を決める |
| `rename_tokens.rs`             | 一括リネームの名前テンプレート・置換文字列に差し込むトークン（`{taken}` / `{width}` 等 #2573 / #1370、`{name}` / `{counter}` 等 #1386） |
| `remote_edit.rs`               | リモートファイルの編集セッションの判定（#1458）。一時フォルダーへ取得し、外部エディターで編集し、保存のたびに書き戻す |
| `smart_paste.rs`               | スマートペースト（#1367）の I/O を持たない部分。クリップボードにファイルが無くテキストか画像があるとき、貼り付けで作る `.txt` / `.png` のファイル名の組み立て・テキストのバイト列化・`CF_DIB` の解釈と PNG 化 |
| `update_check_service.rs`      | 更新チェックの実行判断（頻度制限）と、取得した最新リリースが新版かの判定（#803） |
| `home_model.rs` / `jump_list.rs` | ホーム画面（`home://`, #681）に並べるカードの組み立てと、ジャンプリスト（#799）に載せる 2 カテゴリの組み立て |
| `overlay_provider.rs`          | アイテム状態オーバーレイの提供口（#479）。FS の列挙では得られない 1 ディレクトリ分の状態を供給する抽象 |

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
| `item_location.rs`       | 一覧の 1 項目を、保存・照合に使える正規 URL へ直す（#657 / #1317）。項目ごとに出所 FS が違う合成一覧（`pinned://` / `sync://` / `tag://{id}`）かの判定 `is_cross_fs_listing` もここ |

`build_scheme_providers()` が構築するベクタは **先頭一致**で評価される。実装は以下の 17 種
（2026-10 時点で、解決器の一覧に入るインスタンスは 20 個——クラウドは汎用実装 6 インスタンス——で、
その後ろに `Search` と `TagQuery` の 2 個が積まれて計 22 個）で、**登録順がそのまま優先順**になる。
`Physical` を受けるものの中で `LocalSchemeProvider` は必ず末尾に置き、疑似ルート（`onedrive-root://` 等、
`://` を含む `Physical`）や未対応スキームの止め役がそれより前で先取りされるようにする。

| 順 | プロバイダー                  | 受け持つパス                                             |
| -- | ----------------------------- | -------------------------------------------------------- |
| 1  | `OneDriveRootSchemeProvider`  | `onedrive-root://`（Personal / Business を束ねる合成ビュー） |
| 2  | `SharePointRootSchemeProvider`| `sharepoint-root://` / `sharepoint-site://{url}`          |
| 3  | `SectionSchemeProvider`       | セクション疑似ルート（`home://` / `drives://` / `cloud://` / `pinned://` / `sync://` / `wsl://` / `devices://` / `tag://`） |
| 4  | `ServerSharesSchemeProvider`  | サーバーだけの UNC（`\\HOST`）。共有一覧を供給する（#1489） |
| 5  | `ArchiveSchemeProvider`       | `VirtualPath::Archive`（拡張子で `ArchiveProvider` を選択） |
| 6  | `ShellSchemeProvider`         | `VirtualPath::Shell`（シェルネームスペース）              |
| 7  | `SftpSchemeProvider`          | `VirtualPath::Sftp`（`sftp://`）                          |
| 8  | `FtpSchemeProvider`           | `VirtualPath::Ftp`（`ftp://` / `ftps://`）                |
| 9  | `WebDavSchemeProvider`        | `VirtualPath::WebDav`（`webdav://` / `davs://`）          |
| 10 | `S3SchemeProvider`            | `VirtualPath::S3`（`s3://`＝HTTPS / `s3http://`、#407）   |
| 11 | `SeafileSchemeProvider`       | `VirtualPath::Seafile`（`seafile://`＝HTTPS / `seafilehttp://`、#2537） |
| 12 | `MegaSchemeProvider`          | `VirtualPath::Mega`（`mega://`、#2536。authority 全体がログイン名） |
| 13 | `WpdSchemeProvider`           | `VirtualPath::Wpd`（`wpd://<デバイス名>/…`、#1401）。`WpdDevices::resolve` が接続中のデバイスを名前で引く |
| 14 | `CloudSchemeProvider` × 7     | クラウド各サービス。SharePoint / Google Drive / Dropbox / Box / pCloud / OneDrive Personal / OneDrive Business の**汎用実装 7 インスタンス**（OneDrive の 2 つは同じ `OneDrive` バリアントを URL で判別する） |
| 15 | `UnsupportedSchemeProvider`   | 上のどれにも先取りされなかった `scheme://`（未対応スキーム）を、ローカル FS へ落ちる前に専用のエラーで止める（#1302）。**必ず `LocalSchemeProvider` の直前** |
| 16 | `LocalSchemeProvider`         | 任意の `VirtualPath::Physical`（**`Physical` を受けるものの中で必ず末尾**） |
| —  | `SearchSchemeProvider`         | `VirtualPath::Search`（`search://`）。`Local` の後ろに積まれ、**解決器の一覧（`LocationFileSystemResolver`）には入らない** |
| —  | `TagQuerySchemeProvider`       | `VirtualPath::TagQuery`（`tag://{id}`）。同上 |

検索とタグ集約は、合成ビューの起点・項目を解くために上の 15 行（20 インスタンス）の一覧を使う。
この 2 つ自身を一覧へ入れると合成ビューが自分自身へ解決を戻してしまうため、`Local` の後ろへ別に積む。
`Search` / `TagQuery` は `Physical` を受けないので、キャッチオールの規約とは干渉しない。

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
| `rest_cloud_filesystem.rs` / `graph_filesystem.rs` / `cloud_primitives.rs` | クラウド FS の共通基盤（#689）。クラウドは **2 クラスタ**に分かれ、簡易REST四種（Dropbox / Box / Google Drive / pCloud）は `RestCloudFileSystem<P>` + `CloudProvider`、Graph 双子（OneDrive / SharePoint）は `GraphFileSystem<P>` + `GraphProvider` を土台とする。両者に共通するのは `cloud_primitives` のプリミティブ（ストリーミングダウンロード・レスポンス検証・進捗表示名）のみ |
| `sharepoint_filesystem.rs` / `onedrive_filesystem.rs` / `google_drive_filesystem.rs` / `dropbox_filesystem.rs` / `box_filesystem.rs` / `pcloud_filesystem.rs` | 上記基盤に差し込む各サービスの固有点（URL 構造・モデル・認証・エラー整形）。実装ガイド: [`development/cloud_storage_providers.md`](development/cloud_storage_providers.md)／個別仕様: [SharePoint](specs/filesystem/sharepoint.md) / [OneDrive](specs/filesystem/onedrive.md) / [Google Drive](specs/filesystem/google_drive.md) / [Dropbox](specs/filesystem/dropbox.md) / [Box](specs/filesystem/box.md) / [pCloud](specs/filesystem/pcloud.md) |
| `connection_filesystem.rs` (`connection_filesystem/`) | 接続型（非HTTP）プロトコル FS の共通基盤（`ConnectionFileSystem<P>` + `ConnectionPool<P>`）。SFTP/FTP のセッション/接続プール/再接続を集約。新 FS の基盤選択と最低要件: [`development/filesystem_requirements.md`](development/filesystem_requirements.md) |
| `sftp_filesystem.rs` / `ftp_filesystem.rs`  | 上記基盤に差し込む SFTP（#539）/ FTP・FTPS（#871）のプロトコル実装 |
| `s3_filesystem.rs` (`s3_filesystem/`)       | Amazon S3 / S3 互換ストレージ（`s3://` が HTTPS・`s3http://` が平文 HTTP、#407）。リクエストごとに SigV4 で署名する HTTP 実装で、接続型基盤にも REST 基盤にも乗らないため WebDAV と同じく **`FileSystem` を直接実装**する |
| `seafile_filesystem.rs` (`seafile_filesystem/`) | Seafile Web API（`seafile://` が HTTPS・`seafilehttp://` が平文 HTTP、#2537）。OAuth 前提の REST 基盤にも非 HTTP の接続型基盤にも乗らないため **`FileSystem` を直接実装**する。境界パスは `/<repo_id>/<ライブラリ内パス>` |
| `wpd_filesystem.rs` (`wpd_filesystem/`)     | WPD（Windows Portable Devices）＝ MTP/PTP デバイス（`wpd://<デバイス名>/<ストレージ>/…`、#1401）。USB のスマホ・カメラを ③ `ConnectionFileSystem<WpdProvider>` に載せる（1 プロバイダー＝1 デバイス、資格情報・保存接続なし）。`com`（WPD COM の薄い層）/ `object_tree`（パス→オブジェクト ID の解決とキャッシュ）/ `provider` / `transfer` / `devices`（列挙・名前付け・`WpdDevices`）。詳細: [`specs/filesystem/wpd.md`](specs/filesystem/wpd.md) |
| `webdav_filesystem.rs` (`webdav_filesystem/`) | WebDAV（`webdav://` / `davs://`、#870）。HTTP を話すため接続型基盤に乗らず、REST 基盤とも構造が異なるため **`FileSystem` を直接実装**する |
| `smb_filesystem.rs`                         | SMB（ネットワーク共有）への**接続ライフサイクル管理**（`SmbConnectionManager`）。UNC パスのファイル操作自体は `LocalFileSystem` が扱うため、これ自体は `FileSystem` 実装ではない |
| `server_share_filesystem.rs`                | サーバーだけの UNC（`\\HOST`）の共有一覧を `WNetOpenEnumW` で供給する読み取り専用の疑似 FS（#1489）。共有以下は `LocalFileSystem` が扱う。詳細: [`specs/filesystem/smb.md`](specs/filesystem/smb.md) §9 |
| `shell_filesystem.rs`                       | シェルネームスペース（ごみ箱等）の `FileSystem` 実装     |
| `search_filesystem.rs`                      | 検索結果（`search://`）を供給する疑似 FS（#482 / #650）      |
| `tag_aggregate_filesystem.rs`               | タグの横断集約（`tag://{id}`）を供給する読み取り専用の疑似 FS と、「タグ」見出し（`tag://`）の子供給（#1318）。付与されたアイテムは場所を選ばないため、**項目ごとに**出所 FS を解決する（`LocationFileSystemResolver`）。詳細: [`specs/ui/tags.md`](specs/ui/tags.md) |
| `section_root_filesystem.rs` / `drives_root_filesystem.rs` / `cloud_root_filesystem.rs` / `pinned_root_filesystem.rs` / `synced_folders_filesystem.rs` / `wsl_root_filesystem.rs` / `devices_root_filesystem.rs` / `home_root_filesystem.rs` | ツリーのセクション見出し（`drives://` / `cloud://` / `pinned://` / `sync://` / `wsl://` / `devices://` / `tag://`）を ListView で開いたときの中身を供給する読み取り専用の疑似 FS（#656 / #657 / #658 / #1318 / #1508 / #2467 / #2468 / #2470 / #2761）。`sync://` の検出源は SyncRootManager・Dropbox の `info.json`・Google Drive for desktop の `root_preference_sqlite.db`（OS 同梱の `winsqlite3.dll` で読む）・Box Drive の `HKCU\Software\Box\Box\preferences`（Cloud Files に乗らない旧来の作りの版）・pCloud の `%LOCALAPPDATA%\pCloud\data.db` の `syncfolder`（「同期」機能の組のローカル側。pCloud が稼働中ずっと排他ロックで握るので、開けなければ `immutable=1` で開き直して読む）・MEGA Desktop App の同期・バックアップ（エクスプローラーのナビゲーションペインの登録 `HKCU\…\Explorer\Desktop\NameSpace` の既定値 `MEGA` の CLSID の `TargetFolderPath`。サインアウト中はデータフォルダー `%LOCALAPPDATA%\Mega Limited\MEGAsync` のセッションのキャッシュ `status_*.db` が無いことで見分けて出さない）。共通の実装を `SectionRootFileSystem` に集約し、各ファイルは子項目の供給だけを担う。`devices://`（#1401）の子は接続中の WPD デバイス（行き先は `wpd://<名前>/`）で、WSL と違い 0 台でも見出しを出す。`home://`（#681）も同じ形で載るが**子を持たない**——中身は列挙ではなくカードビューが描く（[`specs/ui/home_view.md`](specs/ui/home_view.md)） |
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
| `zip_utils.rs`                              | ZIP の閲覧側（`ZipArchiveProvider`）と展開側（`local_filesystem::archive`）が共有するユーティリティ。鍵に関するエラーの型付け（#1397）・パスワード候補・エントリ名の復号と正規化・MS-DOS 日時の変換 |
| `single_instance.rs` (`single_instance/`)   | シングルインスタンス化と名前付きパイプ IPC（#487）           |
| `config_repository.rs` / `config_migration.rs` / `smb_connection_repository.rs` | 設定・SMB 接続情報の永続化。設定スキーマのバージョニングと移行: [`development/config_migration.md`](development/config_migration.md) |
| `tab_set_repository.rs`                     | タブセット（#1396）の永続化（`tab_sets.toml`）。キャッシュを持たず操作のたびに読む |
| `device_eject.rs`                           | ドライブ文字 → ディスクのデバイスノード → 取り外し可能なノード（ディスク自身か直接の親まで）を解決し、`CM_Request_Device_EjectW` で安全な取り外しを要求する（#1495）。拒否の種類（`PNP_VETO_TYPE`）を利用者向けの理由へ分類する。すべてブロックしうる I/O で、背景スレッド専用 |
| `folder_size_cache_repository.rs`           | フォルダーサイズの永続キャッシュ（#1415）の読み書き（`folder_sizes.toml`）。作り直せるので壊れた原本は退避せず空で始める |
| `settings_archive.rs`                       | 設定一式（`config.toml` / `tags.toml` / `tab_sets.toml`）の書き出し / 読み込み（#1504）。zip + マニフェストの形・検証・原子的な置き換え: [`specs/operations/configuration.md`](specs/operations/configuration.md) |
| `operation_log_repository.rs`               | 永続操作ログ（#1449）。exe の隣の `operation_log.jsonl` へ 1 行 1 件で追記し、専用スレッド（`OperationLogWriter`）が書く。件数が保持件数を超えたら新しい側へ書き直す |
| `unresolved_filesystem.rs`                  | まだ解決できていない場所の埋め草 FS（#1802）。タブが「何も掴んでいない状態」を表すための、何も出さない `FileSystem` |
| `everything_search.rs` (`everything_search/`) | voidtools Everything を `search://` の外部索引として使う（#651）。既定の再帰走査より速く、IPC・検索構文の変換・カバレッジ判定に分かれる |
| `item_metadata.rs` / `sync_status.rs`       | OS のプロパティシステムを引く解決バックエンド——項目メタデータ（EXIF・音声タグ・ページ数、#1385）とクラウド同期状態（`System.StorageProviderState`、#1105） |
| `overlay.rs` (`overlay/`)                   | アイテム状態オーバーレイ（#479）の提供元の具体実装（`overlay/git_status.rs` ほか） |
| `app_paths.rs` / `tag_repository.rs`        | アプリのデータファイル（`config.toml` / `tags.toml` / `tab_sets.toml` / `folder_sizes.toml`）の置き場所（#1317）と、タグの永続化（`tags.toml`） |
| `archive_wiring.rs` / `code_page.rs` / `dos_time.rs` | 書庫まわりの配線——書庫ごとの値（エンコーディング #1502・鍵 #1397）を provider へ渡す配線（#1972）、Windows コードページによる名前の復号（#1502 / #1633）、MS-DOS 形式日時の変換 |
| `path_identity.rs` / `win32_path.rs` / `user_sid.rs` | ファイルシステムへ触らないパスの同一性判定、Win32 へ渡す UTF-16 パスの作り方（#1198 / #1327）、現在のプロセスのユーザー SID の取得 |
| `network_path.rs` / `network_reachability.rs` / `known_network_hosts.rs` | パスがネットワーク越しかの I/O なし判定（#1374）、ネットワーク共有の到達性プローブ（#1376）、「ネットワーク」フォルダーへ補う既知の SMB サーバー（#2561） |
| `known_folder_names.rs`                     | 既知フォルダー（ダウンロード・ドキュメント等）の実パス → ローカライズ表示名の表（#2320） |
| `process_launch.rs` / `external_app_launch.rs` / `explorer_launch.rs` / `user_command_launch.rs` | 外部プロセス起動の共通部（`CreateProcessW` 直呼び）と、それに載る起動——登録した外部アプリ（ビューアー #855・エディター #1490）、エクスプローラー（#1360）、ユーザー定義外部コマンド（#867） |
| `process_exit_wait.rs`                      | 起動した外部プロセスの終了を別スレッドで待って知らせる（リモート編集のセッションを締めるため、#1458） |
| `diff_tool.rs` / `diff_temp.rs`             | 外部差分ツール（既定候補は WinMerge）の検出と起動（#1382）と、渡すために取得したリモートファイルの一時置き場 |
| `elevation_trust.rs` / `authenticode.rs` / `zone_identifier.rs` | 管理者として起動してよいパスかの DACL 判定（#1360）、Authenticode 署名の検証（`WinVerifyTrust`、#1240）、`Zone.Identifier`（Mark of the Web）の読み取り・削除（#1373） |
| `restart_manager.rs` / `power.rs` / `startup_registration.rs` | ファイルを掴んでいるプロセスの問い合わせ（Restart Manager、#1348）、電源操作（スリープ / 休止 / シャットダウン、#1460）、サインイン時の自動起動（HKCU の `Run`、#1441） |
| `keyboard_layout.rs` / `wic_image.rs`       | 装着中のキーボード配列の判定（初回起動時の 1 回、#1529）と、WIC による画像デコードの共用（プレビュー原寸 #795・書庫内画像のサムネイル #1445） |
| `image_rotate.rs` / `replace_file.rs`       | 画像ファイルそのものの回転（#2016。JPEG は `BitmapTransform` で DCT 係数のまま回し、無劣化で回せない寸法は触らずに返す。PNG/BMP は `IWICBitmapFlipRotator`。EXIF は引き継ぎ、埋め込みサムネイルを消し画素寸法を入れ替える）と、一時ファイルの中身で既存ファイルを `ReplaceFileW` で原子的に置き換える共通処理（失敗時はバックアップ名から戻す。`zip_edit` と共用） |
| `jump_list.rs`                              | タスクバーのジャンプリスト登録（#799、`ICustomDestinationList`）。載せる内容は application の `jump_list` が決める |
| `github_release_source.rs` / `migemo_dict_loader.rs` | GitHub Releases から最新リリースを取得する `ReleaseSource` 実装（#803）と、利用者が置いた migemo 辞書ファイルの読み込み（#864） |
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
| `acl.rs`                 | 転送後のアクセス権（DACL）の調整（#1583）。`WritableFileSystem::adjust_transfer_acl` のローカル実装 |
| `ntfs_attributes.rs`     | NTFS 固有の属性（圧縮 `C` / 暗号化 `E`）の変更（#1464） |
| `resource_key.rs`        | 並列実行（#1475）のための資源キー解決。Volume キーは `subst` ドライブを実体へ寄せる（詳細: [`architecture/job_queue_visibility.md`](architecture/job_queue_visibility.md)） |
| `write_denied.rs`        | 書き込み箇所のアクセス拒否を専用の `AppError::WriteAccessDenied` へ写す（#2343） |
| `total_bytes.rs`         | ローカル転送の総バイト量の算出（#1234）。`IFileOperation` が教えてくれない進捗の分母 |
| `unbuffered_read.rs`     | OS のファイルキャッシュを通さない読み取り（コピー後の検証用、#1387） |
| `extract_output.rs`      | 展開先への書き出し（#2081） |
| `elevation_probe.rs`     | 非昇格プロセスが管理者だけが書ける場所へ書くときの各経路の挙動を測るライブ検証（#1450。`#[ignore]`・CI 非対象） |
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
| `attention.rs`               | ジョブ完了時・入力待ち時の注意喚起（#2669）。設定に従い、窓が前面に無いときタスクバーを点滅させ、最小化されていれば元のサイズへ戻す（どちらも既定オフ） |
| `finish_action.rs`           | ジョブ完了時アクションの予約と、プロセス全体の「処理中」の台帳（#1460）。窓を閉じてもジョブは止まらない |
| `home_view_notify_handler.rs` | ホームビュー（#681）からの `WM_NOTIFY` を裁く           |
| `resident.rs` (`resident/`)  | 常駐運用（#1441）。隠しホスト窓・トレイアイコン・`RegisterHotKey`（`host.rs`）と、トレイ右クリックメニューのモデル（`tray_menu.rs`） |

##### main_window/ サブモジュール
| モジュール        | 責務                                         |
| ----------------- | -------------------------------------------- |
| `app_message.rs`  | `AppMessage` 型と単一カスタムメッセージ `WM_APP_DISPATCH` の搬送規約（#685） |
| `app_messages.rs` | 受信した `AppMessage` の処理                 |
| `input.rs`        | マウス・キーボード入力イベント処理           |
| `layout.rs`       | ウィンドウレイアウト処理                     |
| `lifecycle.rs`    | ウィンドウの初期化・終了ライフサイクル管理   |
| `placement.rs`    | ウィンドウ位置の画面外復帰（#1419）          |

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
| `goto_list.rs`                   | 場所へ移動（#1425）の候補一覧の組み立て・重複除去・絞り込み（候補源の収集と確定は `omnibar_controller.rs`） |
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
| `file_operation_controller.rs`   | ファイル操作の制御（`file_operation_controller/` に context / folder_registration / operations / pin / copy_dir_tree（フォルダー構造のコピー #1365）/ dedicated_panic（専用経路のジョブが panic したときの待ちの解除 #2646）/ filtered_delete（条件付き削除 #2240）を分割） |
| `file_operation_logic.rs`        | ファイル操作の内部ロジック           |
| `file_execute_controller.rs`     | ファイル実行（開く）制御             |
| `file_ops_properties.rs`         | プロパティ操作状態管理               |
| `undo_controller.rs`             | Undo/Redo コマンドスタック（#541）。履歴の途中の段だけを取り消す任意選択 Undo（#1463）は `undo_controller/selective.rs`。詳細: [`architecture/undo_redo.md`](architecture/undo_redo.md) |
| `folder_compare_controller.rs` / `folder_sync_controller.rs` | フォルダー比較マーク（#861）とフォルダー同期（#940）のコマンド本体 |
| `preview_controller.rs`          | プレビューペインの制御（#795）       |
| `archive_encoding_controller.rs` / `archive_password_controller.rs` | 書庫 1 つ単位の読み方の指定——ファイル名の文字コード（#1502）と鍵の明示入力（#2177）。前者は根の物理書庫へ、後者は最内殻の書庫の同一性へ効く |
| `view_settings_controller.rs`    | 表示設定（`ViewProperties`）の適用・永続化 |
| `status_ui_controller.rs`        | ステータスバー等の表示更新           |
| `folder_bar_controller.rs`       | フォルダーバー（#1431）の一覧の同期（登録フォルダーの世代照合）とバーからの要求（移動・コンテキストメニュー・「»」の一覧）の処理 |
| `applied_view_settings.rs`       | この窓の一覧・ツリーへ反映済みの表示設定（自然順ソート・常時オートフィット、#2384）。プロセスに 1 つの旗と窓ごとのこの値との差分で、設定 OK を受けた各窓が自分のタブへ反映するかを決める |
| `bulk_create_controller.rs` / `checksum_controller.rs` / `text_convert_controller.rs` / `list_export_controller.rs` | ファイル一括作成（#2678）、チェックサムファイルの作成と一括検証（#1391）、文字コード・改行コード一括変換（#1369）、一覧の CSV/TSV エクスポート（#1366）のコマンド本体 |
| `image_rotate_controller.rs` | 画像ファイルそのものの回転（#2016）のコマンド本体。対象と場所の確認、無劣化だけの回転ジョブの投入（履歴は `ForwardBulkChange` で回せた分だけ）、完了時の件数と再エンコードの確認 |
| `file_verify_controller.rs` / `duplicate_finder_controller.rs` / `folder_size_controller.rs` | ファイル検証（#643 / #1240）、重複ファイル検索（#879）、フォルダーサイズのオンデマンド計算（#39）のコマンド本体と結果の反映 |
| `diff_controller.rs` / `remote_edit_controller.rs` | 差分ツールで比較（#1382）と、リモートファイルの編集（#1458、`E` の非ローカル分岐）のコマンド本体 |
| `user_command_controller.rs`     | ユーザー定義外部コマンド（ランチャー）の起動（#867、`Shift+X`） |
| `tag_controller.rs`              | ファイルタグの付与/解除と、タグ定義の管理ダイアログの起動（#641 / #1317） |
| `transfer_report_controller.rs`  | 転送で運ばれなかった項目を完了時にまとめて見せ、選んだぶんを再投入する（#1904） |
| `command_sequence_controller.rs` / `key_prefix_controller.rs` | 内蔵コマンドの列の逐次実行（#1536）と、二段ストローク（`"X K" = "コマンド"`）の 1 打目を受けてから 2 打目を待つあいだの状態（#1351） |
| `cascade_dest_menu.rs`           | カスケード宛先メニュー（#1359）。登録フォルダーの配下を階層ポップアップでたどり、選んだフォルダーへコピー / 移動する |
| `popup_host.rs`                  | ポップアップメニューを開く唯一の合流点（#1725） |
| `sort_menu.rs` / `group_menu.rs` / `filter_preset_menu.rs` / `saved_filter_menu.rs` / `mark_preset_menu.rs` / `open_with_menu.rs` / `history_popup.rs` | 各種ポップアップ——並べ替え（#1480）、グループ表示の基準（#2570）、即時フィルターのプリセット（#1356）、保存したフィルター（#1451）、パターンマークのプリセット（#1487）、同じ名前に複数割り当てた「開くアプリ」（#1919）、ナビゲーション履歴（#1389） |
| `dialog_path_completion.rs` / `omnibar_path_completion.rs` | 移動先・宛先ダイアログ（#2317）と Omnibar の `Edit` モード（#1377）のサブフォルダー補完の主窓側 |
| `home_controller.rs`             | ホーム画面（`home://`, #681）の表示切り替えと中身の読み込み |
| `overlay_controller.rs`          | アイテム状態オーバーレイ（#479）の走査の起動と取り込み |
| `locale_controller.rs`           | ロケール切替（#334 / #1667 / #1675）で作り直す表示面を 1 か所へ集めたコントローラー |
| `migemo_state.rs`                | migemo 辞書の保持と読み込み状態（#864） |
| `watch_state.rs` / `global_hide_state.rs` | 自動更新（ディレクトリ監視）の効き方（#1375。取り外し中のドライブも除外する）と、全フォルダー共通の常時非表示パターンの効き方（#1457）を決める 1 か所ずつ |
| `fs_event_stat.rs` / `fs_invalidation_controller.rs` / `folder_existence.rs` | 監視イベントの差分適用に要る per-item stat の背景スレッド化（#1206）、無効化された FS を掴んでいるタブの掃き出し（#1593）、表示中フォルダーの存在確認の進行状態（#552 / #1198） |
| `jump_list_controller.rs` / `startup_tabs.rs` | タスクバーのジャンプリストの更新（#799）と、起動時に各ペインが最初に開く場所の決定（#1472） |
| `preview_advance_controller.rs` / `slideshow_controller.rs` | プレビューを次/前のファイルへ送る（#1408）、プレビューのスライドショー（一定間隔の自動送り、#2015） |
| `metadata_sort_controller.rs`     | メタデータ列（#1385）で並べ替えるための全件走査 |
| `mark_copy_controller.rs` / `mark_memory.rs` | 逆ペインへのマーク転写（#1459）と、直前のファイル操作前のマーク状態の復元（#1394） |
| `disk_space.rs` / `op_label.rs`   | ステータスバーのディスク空き容量の取得状態（#680 / #1192）と、ジョブ投入の操作ラベル（#2018） |

#### components/
| モジュール              | 責務                                                       |
| ----------------------- | ---------------------------------------------------------- |
| `specs.rs`              | `ListViewOperation` / `TreeViewOperation` 等のビュー操作トレイトと DPI 対応サイズ定数 |
| `view_factory.rs`       | ビュー（リスト/ツリー）生成ファクトリ                      |
| `address_bar.rs`        | アドレス入力バー（Omnibar の実体となる単一 COMBOBOX）      |
| `omnibar.rs`            | Omnibar（統合入力欄）のモード定義。パス入力/フィルター/検索などを 1 つの入力欄で切り替える（#644） |
| `breadcrumb_bar.rs`     | パンくずバー。アドレスバーと同じ矩形に重ねて配置する（#676。`breadcrumb_bar/` に event_handler/renderer/state を分割） |
| `drive_bar.rs`          | ドライブ選択バー（自前描画。`drive_bar/` に event_handler/layout/renderer/state を分割） |
| `folder_bar.rs`         | フォルダーバー（登録フォルダー常設バー、#1431。自前描画。`folder_bar/` に event_handler/renderer/state/accessible を分割）。詳細: [`specs/ui/folder_bar.md`](specs/ui/folder_bar.md) |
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
| `home_view.rs`          | ホーム画面（`home://`）のカードビュー（`home_view/` に event_handler/layout/renderer/state を分割）。詳細: [`specs/ui/home_view.md`](specs/ui/home_view.md) |
| `popup_menu.rs`         | Windows 11 スタイルの自前ポップアップメニュー（#853 / #678） |
| `path_completion.rs` / `path_completion_session.rs` | パス入力のサブフォルダー補完の純粋な規則（#1377）と、EDIT ベースの入力欄（移動先・宛先ダイアログ）向けの補完状態機械（#2317） |
| `scheme_completion.rs`  | パス編集の空欄・スキーム名の打ちかけに出すリモートスキームの候補の規則（#1493）。候補は `domain::virtual_path::REMOTE_SCHEMES` から引く |
| `job_list.rs` / `job_history.rs` | ジョブ一覧の行組み立て（#2019）と、完了ジョブのセッション内履歴（#2020） |
| `notification_history.rs` / `undo_history.rs` | トースト通知の履歴（#1411）と、取り消し履歴の一覧の行モデル（#1463） |
| `operation_log.rs` | 永続操作ログ（#1449）の 1 件の組み立て（`entry_from` / `origin_of`）と、一覧の行・検索・エクスポート本文 |
| `split_drop_overlay.rs` | タブを一覧の右端へ運んでいる間、新しいペインが現れる範囲を示す半透明の目印（#1497） |

> ファイル一覧・フォルダーツリーの実体は Win32 ネイティブの ListView/TreeView ではなく、
> オーナードローで統一実装した `itemviews/`（`ItemListView`）が担う。
> リスト/ツリーの両モードを 1 つのビュー実装でカバーし、`specs.rs` の
> `ListViewOperation` / `TreeViewOperation` トレイト越しに操作される。

#### itemviews/
| モジュール              | 責務                                                       |
| ----------------------- | ---------------------------------------------------------- |
| `item_list_view.rs`     | `ItemListView` 本体。リスト/ツリー両モードのオーナードロー描画（`item_list_view/` に renderer / input / dnd / inline_edit / node_ops / placeholder / ports / selection_ops / view_ops に加え、accessible（MSAA #802）/ uia（UI Automation #1223）/ auto_hide（幅に応じた列の自動非表示 #1422）/ autofit（列幅オートフィット #1499）/ gesture（マウスジェスチャ #1436）/ group_focus（グループ見出しへのフォーカス #1292）/ label_layout / rubber_band（矩形選択 #838）/ scroll_markers・search_highlight（インクリメンタルサーチの一致表示 #2294）を分割） |
| `columns.rs`            | 列レジストリ（`ColumnDef` テーブル）。列種・行の描画属性の拡張基盤。詳細: [`development/columns_and_roles.md`](development/columns_and_roles.md) |
| `controller.rs`         | 入力イベント・状態制御                                     |
| `layouter.rs`           | 行・列のレイアウト計算（`layouter/grid_groups.rs` はグリッド表示にグループ見出しを挟むときの縦方向の幾何 #1291） |
| `selection_manager.rs`  | 複数選択・選択状態の管理                                   |
| `thumbnail_cache.rs`    | ビュー側サムネイルの LRU キャッシュ（#534）                |
| `clipboard.rs`          | クリップボードへのコピー/切り取りと貼り付け（#872-874。`clipboard/` に file_group / path_text を分割） |
| `drag_source.rs` / `external_drop_target.rs` | NextFiler → 外部/別ペインのドラッグ（#589 / #590）と、OLE 経由で届くドロップ（#588。受ける面はアイテムビューとタブバー #1730 の 2 種） |
| `virtual_data_object.rs`| クラウド/アーカイブ FS から外部アプリへの遅延レンダリングドラッグ（#597。エントリ列の収集は `virtual_data_object/collect.rs` が背景スレッドで行う, #1521） |
| `shell_binding.rs`      | 選択ローカルパス群からシェル製 COM オブジェクト（`IDataObject` / `IContextMenu`）を得る共有ヘルパー |
| `shell_context_menu.rs` | シェルのコンテキストメニュー統合（#797）                   |
| `file_colors.rs`        | 拡張子別の色分け・隠しファイルの淡色表示（#865）・偽装名の警告色（#1372） |
| `overlay_badges.rs` / `tag_badges.rs` | アイテム状態オーバーレイ（#479）とファイルタグ（#641 / #1317）の色解決と行への反映 |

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
| `settings_dialog.rs` (`settings_dialog/`)             | 設定ダイアログ。カテゴリは `settings_dialog/category.rs` の `CATEGORIES` が正典で、各パネルは `settings_dialog/category/panel_*.rs`（主なもの: 外観/表示/ビューアー/フォント/言語/テーマ/ブックマーク/クラウド/Google Drive/Box/キー割当/ファイル操作/検証/監視）。カテゴリの足し方は `category.rs` 冒頭を参照 |
| `auth_dialog.rs`                                      | OAuth 認証ダイアログ                               |
| `cloud_connections_dialog.rs` / `cloud_connection_edit_dialog.rs` | クラウド接続の一覧・編集                |
| `sharepoint_site_dialog.rs`                           | SharePoint サイト入力ダイアログ                    |
| `smb_connect_dialog.rs` / `smb_connections_dialog.rs` | SMB 接続入力・一覧ダイアログ                       |
| `sftp_connect_dialog.rs` / `ftp_connect_dialog.rs` / `webdav_connect_dialog.rs` | SFTP / FTP / WebDAV の接続入力ダイアログ |
| `registered_folder_dialog.rs`                         | 登録フォルダー（ブックマーク）編集ダイアログ       |
| `s3_connect_dialog.rs` / `seafile_connect_dialog.rs` / `mega_connect_dialog.rs` | S3（#407）/ Seafile（#2537）/ MEGA（#2536）の接続入力ダイアログ |
| `connections_dialog.rs` / `connect_flow.rs`          | 接続型 FS の保存済み接続の管理ダイアログ（#1329）と、接続確立フロー（SFTP / FTP / WebDAV / S3 / Seafile / MEGA 共通） |
| `archive_password_dialog.rs`                          | 暗号化書庫のパスワード入力ダイアログ（#1397）      |
| `bulk_create_dialog.rs` / `text_convert_dialog.rs`    | ファイル一括作成（#2678）と、文字コード・改行コード一括変換（#1369）のダイアログ |
| `checksum_create_dialog.rs` / `checksum_verify_dialog.rs` / `file_verify_dialog.rs` | チェックサムファイルの作成オプションと検証結果（#1391）、ファイル検証の結果（#643 / #1240） |
| `duplicate_options_dialog.rs` / `duplicate_dialog.rs` | 重複ファイル検索の走査前オプション（#1466）と結果（#879） |
| `exclude_pattern_dialog.rs` / `export_list_dialog.rs` / `file_type_summary_dialog.rs` | 除外してコピー / 移動の除外パターン入力（#1406）、一覧の CSV/TSV エクスポートのオプション（#1366）、ファイルタイプサマリー（#1467） |
| `finish_action_countdown_dialog.rs`                   | ジョブ完了時アクションのカウントダウン（#1460）    |
| `job_list_dialog.rs` / `notification_history_dialog.rs` / `undo_history_dialog.rs` / `transfer_report_dialog.rs` | ジョブ一覧（#2019）、通知履歴（#1411）、取り消し履歴（#1463）、転送で運ばれなかった項目の一覧（#1904） |
| `operation_log_dialog.rs` | 操作ログの画面（#1449）。検索・詳細・エクスポートを持つモーダル。入口はツールメニューとコマンド `operation-log` |
| `keybinding_edit_dialog.rs` / `launch_rule_edit_dialog.rs` / `user_command_edit_dialog.rs` | 設定パネルから開く 1 件の追加・編集——キー割当（#1409）、起動の振り分け（#1384 / #1358）、ユーザー定義外部コマンド（#867） |
| `tag_manage_dialog.rs` / `tag_rules_dialog.rs`        | タグの管理（作成・改名・色変更・削除）とタグの自動付与ルールの編集（#641 / #1317 / #1455） |
| `about_dialog.rs` / `shortcut_help_dialog.rs`         | バージョン情報（#1183）とキーボードショートカット一覧（チートシート、#906、`F1`） |
| `path_completion_popup.rs` / `settings_transfer.rs`   | 入力欄の直下に出すサブフォルダー補完の候補リスト（#2317）と、設定一式の書き出し / 読み込みの操作フロー（#1504） |

#### keyboard/

キー割り当ての正典は `binding.rs` の `BINDINGS` テーブル（#878）。キー一覧と操作の対応は
[`specs/operations/keyboard.md`](specs/operations/keyboard.md) を参照。

| モジュール       | 責務                                       |
| ---------------- | ------------------------------------------ |
| `binding.rs`     | 既定のキー束縛テーブル `BINDINGS`（#878）。`binding/parse.rs` が設定の chord 文字列を解釈し、`binding/merge.rs` が `[keybindings]` を重ねて実効束縛表を作る（#41）。`binding/keymap_draft.rs` はキーバインド編集パネル（#1409）の編集状態を持つ Win32 非依存のモデル |
| `handler.rs`     | キーイベントハンドラー（エントリーポイント） |
| `handlers/`      | フォーカス対象別ハンドラー（global / list_view / tree_view / address_bar / command_input / filter_input / preview） |
| `key_mapping.rs` | キーコード→定数名マッピング                |
| `constants.rs`   | キーコード定数                             |
| `navigation.rs`  | ナビゲーション系キー処理                   |
| `search.rs`      | インクリメンタルサーチ                     |
| `tab_ops.rs`     | タブ操作系キー処理                         |
| `cheat_sheet.rs` | ショートカット一覧（チートシート）の内容モデル（#906）。実効束縛表ほか 3 つの出どころから「カテゴリ → 行」を組む、Win32 に触れない純粋なデータ生成 |
| `global_hotkey.rs` | グローバルホットキー（#1441）の chord の解釈・検証と、Win32 の 2 つの表現との変換（`[keybindings]` と同じパーサ・予約述語で受け付ける集合を決め、`Ctrl` か `Alt` を含むことを要求する） |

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
| `location_alias_sources.rs` | フォルダーエイリアス展開（#1461）の供給元 `AppAliasSources`。登録フォルダー（確定 1 回ぶんの写し）・既知フォルダー（`FOLDERID_Profile` 等。存在は確かめない）・ボリューム列挙（`infrastructure::volume_labels`）を `application::location_alias::AliasSources` の形で渡す。アドレス欄の Enter・移動先ダイアログ・宛先ダイアログ（#2706）・パス補完の親の解決が共用する |
| `breadcrumb.rs`         | `VirtualPath` をクリック可能な階層セグメントの列へ落とす（#676）。シェブロンのフライアウト項目（子フォルダー）の生成も持つ（#825） |
| `key_event_filter.rs`   | キーイベントのフィルター処理 |
| `keyboard_handler.rs`   | キーボードハンドラー統合       |
| `accessibility.rs`      | 支援技術（スクリーンリーダー）へコントロールの名前を出す共通処理（#802）。`accessibility/bar.rs` は自前描画バーの項目を公開する共通プロバイダー（#1222） |
| `motion.rs`             | Fluent モーション（#682）。ホバー等の状態変化を短いフェードで繋ぐ。`motion/window_fade.rs` は窓ごと再描画する自前描画コントロール向けの配線 |
| `command_registry/`     | `command_registry.rs` の下位。`user_entries.rs` はユーザー定義コマンドのエイリアス層（#1344） |
| `theme.rs`              | テーマ管理（配色）。`theme/color_tokens.rs` に Fluent カラートークン、`theme/typography.rs` に Windows 11 タイプランプを分割。詳細: [`specs/ui/theme.md`](specs/ui/theme.md) |
| `dark_mode.rs`          | ダークモードの判定・適用。詳細: [`specs/ui/theme.md`](specs/ui/theme.md) |
| `icon_helper.rs`        | ファイルアイコン取得・アプリアイコン（#2193） |
| `image_loader.rs`       | SVG/画像のロードと描画       |
| `glyph_icon.rs`         | Segoe Fluent Icons のグリフと独自アイコン（SVG、#2607）を `HICON` へ描画する |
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
   （`serde` / `thiserror` / `chrono` / `regex` / `url` / `log` 等。テストコードでは `toml` / `serde_json` も使う）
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
| `navigator/filesystem_router.rs` / `navigator.rs` | SFTP/FTP/WebDAV/S3/Seafile/MEGA の接続ホルダー型（`SftpConnections` 等）を受け取る。`navigator.rs` は加えて、タブが何も掴んでいない状態の埋め草 FS（`unresolved_filesystem::UnresolvedFileSystem`、#1802）を使い、列挙の前にネットワーク共有の到達性を `network_reachability::unreachable_host` へ問う（#1376。DNS・TCP・MPR の I/O を伴うのでワーカー上の `list_for_request` からだけ呼ぶ。テストは thread_local の差し替えで判定を固定する） |
| `navigator/ancestry.rs`                    | 疑似ルートのパス定数（`CLOUD_ROOT_PATH` 等）で祖先チェーンの断絶を埋める |
| `navigator/item_location.rs`               | 疑似ルートのパス定数（`PINNED_ROOT_PATH` / `synced_folders_filesystem::SYNCED_ROOT_PATH`）で合成一覧かを判定する |
| `job_manager.rs`                           | ワーカースレッドの COM 初期化（`ComScope`）                          |
| `job_manager/jobs.rs`                      | ジョブ本体が OS 機能を直接呼ぶ箇所（`shell_new::create_from_template` / `shortcut::create_shortcut`）と、メタデータ条件の値を読む本番の読み取り器（`item_metadata::MetadataResolver`。条件付き操作・降下の展開・フォルダーサイズの絞り込みへ渡す、#2577 / #1984）と、Shell 名前空間の再帰で実フォルダーを指さない項目（PC・ネットワーク等）へ降りないための判定（`shell_filesystem::shell_location_is_filesystem`、#2298）と、フォルダーサイズの記録に使う直接 stat（`local_filesystem::query::direct_modified`。一覧に載る mtime は NTFS で中身の変化に追随しない、#2327）と、ディスク使用量の計算が使う占有の取得（`local_filesystem::query::file_allocation`。列挙の AllocationSize は WOF 圧縮・ハードリンクで誤る、#1481）と、一覧のエクスポートが一時ファイルを直接書く箇所のアクセス拒否の写し（`local_filesystem::write_denied::admin_required_or`、一時ファイルの作成は `temp_file_denied_or`。昇格できない書き込みを専用の文言で伝える、#2343 / #2725） |
| `job_manager/scheduler.rs`                 | 資源キーの同一性判定（`path_identity::same_wide`。ボリューム GUID と `\\server\share` は大文字小文字を区別せずに比べる Win32 の序数比較）。#1475 |
| `item_model.rs`                            | アイコン未解決時のプレースホルダー索引（`system_icon::placeholder_icon_index`）と、行の同一性判定（`path_identity`。検索結果のパスをキーにした差分で、Everything 経路の行と監視イベントの綴りの大小違いを同じ行とみなす、#2250） |
| `smb_connection_service.rs`                | SMB 接続の実行（`SmbConnectionManager`）と接続情報の永続化           |
| `archive_encoding.rs`                      | ZIP エントリ名の既定コードページ（`code_page::CP_UTF8`。閲覧側・展開側と同じ 1 つの定数を共有する）と、書庫の同一性判定（`path_identity`。Windows の序数・大文字小文字非区別の比較が Win32 の呼び出し）。#1283 / #1502 |
| `archive_password.rs`                      | 書庫の同一性判定（`path_identity`）。暗号化書庫の鍵を書庫 1 つ単位で引くキーが `archive_encoding.rs` と同じ規則である必要があるため、同じ比較器を共有する。ネストした書庫の一時パスは `identity_for` で同一性へ読み替える（別名、#1972）——展開ジョブとコピー／移動ジョブが共用する `JobArchivePassword` もこれで引く（#2187）。#1397 |
| `subtree_mask.rs`                         | ジョブ側のマスク照合でメタデータ条件を読む前に、シェルで指せない異常名を除く判定（`win32_path::has_shell_unaddressable_component`。末尾ピリオド等の名前をプロパティストアへ渡すと正規化で別物を読む——検索 FS の `metadata_matches` と同じ規則）。値の読み取りそのものは `RoleResolver` の注入で、本番の `MetadataResolver` はジョブ（`jobs.rs`）が渡す。#2577 |

上記以外の Application モジュール（`batch_rename` / `folder_compare` / `folder_sync` /
`unique_name` / `preview` / `web_open` / `roles_updater` など）は
Domain のみに依存し、Win32 にも具象 FS にも触れないため、`MockFileSystem` だけでユニットテスト
できる。

なお `grep -rl "crate::infrastructure" src/application/` は **37 ファイル**返す。うち 16 件は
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
解決され、`CommandHandler::handle` を**直に呼ぶ**（#1896）。これによりメニュー・コマンドバー由来の
コマンド（こちらは `WM_COMMAND` で届く）と**同じ** `CommandHandler` の入口へ合流する。
`WM_COMMAND` を自窓へ送り返さないのは、受け側の腕が `GWLP_USERDATA` からもう 1 本の
`&mut WindowState` を作り、キー処理が握っている `state` と排他参照が重なるため。
二段ストローク（`"X K" = "コマンド"`、#1351）の 1 打目は、単打の引き当てより先に
`KeyPrefixController` が受けて待ちに入り、2 打目で完了・取り消し・未定義のトーストのいずれかに
なる。

```mermaid
sequenceDiagram
    participant WndProc as main_window.rs
    participant Key as keyboard/handler.rs
    participant Handler as command_handler.rs
    participant State as window_state.rs
    participant Job as job_manager.rs

    WndProc->>Key: handle_app_key_event(vkey)
    alt 二段ストロークの待ち中、または 1 打目（#1351）
        Key->>Key: KeyPrefixController が 1 打目を保持 / 2 打目で完了・取消
    end
    Key->>Key: BINDINGS でスコープ+キー → コマンド ID を解決
    Key->>Handler: CommandHandler::handle(コマンド ID) を直呼び（#1896）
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
