# 開発者向けドキュメント

NextFiler の設計・実装・開発手順に関する資料の索引です。

利用者向けの導入・操作・設定の手順は [ユーザーガイド](../user/README.md) にあります。
技術スタック・ビルド手順・プロジェクト構成は [開発者ガイド](development/guide.md)、
対応機能の一覧は [機能仕様](specs/features.md) を参照してください。

---

## ドキュメント一覧

### 全体

| ドキュメント                                    | 内容                               |
| ----------------------------------------------- | ---------------------------------- |
| [アーキテクチャ](architecture.md)               | 設計・レイヤー構成・データフロー   |
| [機能仕様](specs/features.md)                   | ファイルシステム対応・実行モデル等 |
| [開発者ガイド](development/guide.md)            | コーディング規約（層の依存方向・パス抽象化・エラー処理・i18n・非同期）・Git 運用・CI・テスト戦略 |
| [English Migration Policy](development/english_policy.md) | 英語化の範囲・順序・過去ログの扱い・訳し方（英語） |
| [Glossary](glossary.md)                         | 日英の用語対応と使わない訳語（英語） |
| [CONTRIBUTING](../../CONTRIBUTING.md)           | 不具合の報告・Pull Request の受け入れ方針（リポジトリー直下） |
| [SECURITY](../../SECURITY.md)                   | 脆弱性の非公開の報告方法・資格情報の保存方式の要約（リポジトリー直下） |
| [テスト戦略の詳細](development/testing_strategy.md) | テストの分類・書き方           |
| [アクセシビリティ](development/accessibility.md) | MSAA 公開・自前描画コントロールの対応状況 |
| [UI スレッド停止の計測](development/ui_thread_stall_measurement.md) | 応答しなくなる時間の実測手順 |
| [ビューの行を外から叩く](development/view_row_coordinates.md) | 自前描画ビューの行座標の出し方・展開結果の観測点 |
| [リリース手順](development/release.md)          | タグ付け・成果物の公開             |
| [公開前チェックリスト](development/publishing.md) | 個人情報・ライセンス・依存の告知の確認・公開直後の報告窓口の有効化 |
| [TODO](development/todo.md)                     | 未実装機能一覧                     |

### 操作・設定

| ドキュメント                                              | 内容                               |
| --------------------------------------------------------- | ---------------------------------- |
| [コマンド仕様](specs/operations/commands.md)              | 各コマンドの意味・動作仕様         |
| [キーバインド](specs/operations/keyboard.md)              | キーボードショートカット           |
| [キーバインド実装ガイド](development/keybindings_guide.md) | 束縛テーブルとキー追加手順         |
| [インクリメンタルサーチ](specs/operations/incremental_search.md) | 前方一致ジャンプ・migemo の仕様 |
| [migemo 辞書の入手](development/migemo_dictionary.md)     | 辞書を同梱しない理由と選び方       |
| [アプリアイコン](development/app_icon.md)                 | 原本 SVG からの .ico 生成と埋め込み・各窓が引く経路 |
| [コマンドの独自アイコン](development/command_icons.md)    | Fluent で表せないコマンドの SVG・出所とライセンス・足し方 |
| [登録フォルダー](specs/operations/registered_folders.md)  | ブックマークの登録・呼び出し       |
| [UAC 昇格](specs/operations/elevation.md)                 | 管理者の権限が要る場所への書き込み |
| [設定・構成](specs/operations/configuration.md)           | Config構造・永続化・設定ダイアログ |
| [設定のマイグレーション](development/config_migration.md) | 設定スキーマ変更時の移行           |

### UI

| ドキュメント                                        | 内容                                 |
| --------------------------------------------------- | ------------------------------------ |
| [コンポーネント](specs/ui/components.md)            | ウィンドウ構成・コンポーネント仕様   |
| [レイアウト](specs/ui/layout.md)                    | 画面の要素配置                       |
| [ListView](specs/ui/listview.md)                    | ファイル一覧ビュー                   |
| [TreeView](specs/ui/treeview.md)                    | フォルダーツリー                     |
| [タブコントロール](specs/ui/tab_control.md)         | タブの管理                           |
| [アドレスバー](specs/ui/address_bar.md)             | パス入力・Omnibar                    |
| [コマンドバー](specs/ui/toolbar.md)                 | 上部のコマンドボタン帯               |
| [ドライブバー](specs/ui/drive_bar.md)               | ドライブ・クラウドの選択             |
| [フォルダーバー](specs/ui/folder_bar.md)            | 登録フォルダーの常設ボタン列         |
| [ステータスバー](specs/ui/status_bar.md)            | 選択数・サイズ・メッセージ           |
| [ファイルタグ](specs/ui/tags.md)                    | 色付きタグの付与・表示・永続化       |
| [トースト通知](specs/ui/toast_notification.md)      | 一時的な通知表示                     |
| [テーマ](specs/ui/theme.md)                         | ダークモード・カラートークン         |
| [進捗ダイアログ](specs/ui/dialogs/progress.md)      | ファイル操作の進捗表示               |
| [プロパティダイアログ](specs/ui/dialogs/properties.md) | ファイルのプロパティ表示          |
| [ホームビュー](specs/ui/home_view.md)               | ホーム画面（自前描画のカード）       |
| [ポップアップメニュー](specs/ui/popup_menu.md)      | 自前描画のポップアップメニュー       |
| [列とロール](development/columns_and_roles.md)      | 列の定義と非同期ロール解決           |

### ファイルシステム

| ドキュメント                                                | 内容                             |
| ----------------------------------------------------------- | -------------------------------- |
| [パスの扱い](specs/filesystem/path_handling.md)             | `VirtualPath` の表記と正規化     |
| [VirtualPath](architecture/virtual_path.md)                 | パス抽象の設計                   |
| [SharePoint](specs/filesystem/sharepoint.md)                | SharePoint Online                |
| [OneDrive](specs/filesystem/onedrive.md)                    | OneDrive（Business・Personal）   |
| [Google Drive](specs/filesystem/google_drive.md)            | Google Drive                     |
| [Dropbox](specs/filesystem/dropbox.md)                      | Dropbox                          |
| [Box](specs/filesystem/box.md)                              | Box                              |
| [pCloud](specs/filesystem/pcloud.md)                        | pCloud（トークンフロー）         |
| [SMB](specs/filesystem/smb.md)                              | SMB 共有                         |
| [SFTP](specs/filesystem/sftp.md)                            | SFTP（SSH のファイル転送）       |
| [WPD](specs/filesystem/wpd.md)                              | スマホ・カメラ（MTP/PTP、`wpd://`） |
| [クラウド FS 追加ガイド](development/cloud_storage_providers.md) | クラウド実装の共通化と追加手順 |
| [チャンクアップロード](specs/operations/chunk_upload.md)    | 大容量ファイルの分割転送         |
| [圧縮形式プロバイダー](development/archive_providers.md)    | アーカイブ対応と形式の追加手順   |
| [検索バックエンド](development/search_backends.md)          | `search://` の実行と追加手順     |
| [FS 実装の要件](development/filesystem_requirements.md)     | `FileSystem` 実装が満たすべき規約 |

### 認証

| ドキュメント                              | 内容                             |
| ----------------------------------------- | -------------------------------- |
| [認証の概要](specs/auth/overview.md)      | 認証スタックの全体像             |
| [OAuth](specs/auth/oauth.md)              | 全サービス共通の OAuth フロー    |
| [資格情報](specs/auth/credentials.md)     | トークン・パスワードの保護       |

### 内部機構

| ドキュメント                                             | 内容                               |
| -------------------------------------------------------- | ---------------------------------- |
| [ファイル操作ジョブ](architecture/file_operation_jobs.md) | `JobManager` と実行レーン          |
| [ジョブキューの可視化](architecture/job_queue_visibility.md) | 一覧 UI とレーン分割の検討結論 |
| [非同期メッセージフロー](architecture/async_message_flow.md) | `AppMessage` と UI への通知     |
| [ディレクトリ監視](architecture/directory_watcher.md)    | 変更検知と自動更新                 |
| [Undo / Redo](architecture/undo_redo.md)                 | 操作履歴と逆操作                   |
| [エラーハンドリング](architecture/error_handling.md)     | `AppError` と提示方針              |
