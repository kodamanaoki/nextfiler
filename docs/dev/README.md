# NextFiler プロジェクト概要

Windows向けのモダンで高速な、キーボード操作を主軸としたファイルマネージャです。

---

## コンセプト

NextFilerは、キーボードによる効率的な操作とモダンなユーザーインターフェースを両立させることを目指して開発されています。  
Rustの持つ安全性を活かし、Win32 APIを直接利用することで、軽量かつレスポンスの良い動作を実現しています。

---

## 主な特徴

- **キーボード主軸の操作**: 矢印キーやショートカットキーのみでほぼ全ての操作が完結します。キー割り当ては設定ファイルでカスタマイズできます。
- **タブブラウジング**: 複数のフォルダをタブで管理し、素早く切り替えることができます。
- **2画面分割**: 左右にペインを配置し、ファイル間の比較や移動・コピーを直感的に行えます。フォルダーの比較・同期にも対応します。
- **非同期ファイル操作**: コピー、移動、削除などの時間のかかる操作はバックグラウンドで実行され、UIがフリーズしません。
- **多様なストレージ**: ローカルに加え、圧縮ファイルの中身、クラウドストレージ（SharePoint / OneDrive / Google Drive / Dropbox / Box）、ネットワーク（SMB / SFTP / FTP / WebDAV）を同じ操作でブラウズできます。
- **検索と絞り込み**: 表示中の一覧をその場で絞り込む即時フィルタ（`/`）、結果をフォルダーのように開ける検索（`S`）、コマンド名で実行するコマンドパレット（`:`）を備えます。
- **ドラッグ & ドロップ / クリップボード**: Explorer との相互のドラッグ & ドロップ、コピー・切り取り・貼り付けに対応します。クラウドや圧縮ファイル内の項目も受け渡せます。
- **取り消し / やり直し**: ファイル操作を複数段さかのぼって取り消せます。
- **表示のカスタマイズ**: 詳細表示とグリッド（サムネイル）表示、プレビューペイン、隠しファイル・表示列の切り替えに対応し、設定はフォルダーごとに保存されます。
- **シェル統合**: シェルコンテキストメニュー、「新規作成」テンプレート、ショートカット（`.lnk`）に対応し、外部からの起動は単一プロセスへ集約されます。
- **多言語対応 (i18n)**: 日本語と英語に対応しています。

---

## 技術スタック

| 項目              | 内容                            |
| ----------------- | ------------------------------- |
| 言語              | Rust                            |
| UI フレームワーク | Win32 API (via `windows` crate) |
| アーキテクチャ    | クリーンアーキテクチャ          |
| 並行処理          | 専用ジョブスレッド（`JobManager`）。クラウド API の async は Tokio で同期橋渡し |

---

## 動作環境

- **OS**: Windows 10 / 11

---

## ビルドと実行

Rustのツールチェーン（cargo）がインストールされている必要があります。

### 開発モードでの実行

```powershell
cargo run
```

### リリースビルド

```powershell
cargo build --release
```

---

## ドキュメント一覧

### 全体

| ドキュメント                                    | 内容                               |
| ----------------------------------------------- | ---------------------------------- |
| [アーキテクチャ](architecture.md)               | 設計・レイヤー構成・データフロー   |
| [機能仕様](specs/features.md)                   | ファイルシステム対応・実行モデル等 |
| [開発者ガイド](development/guide.md)            | コーディング規約（層の依存方向・パス抽象化・エラー処理・i18n・非同期）・Git 運用・CI・テスト戦略 |
| [テスト戦略の詳細](development/testing_strategy.md) | テストの分類・書き方           |
| [UI スレッド停止の計測](development/ui_thread_stall_measurement.md) | 応答しなくなる時間の実測手順 |
| [ビューの行を外から叩く](development/view_row_coordinates.md) | 自前描画ビューの行座標の出し方・展開結果の観測点 |
| [リリース手順](development/release.md)          | タグ付け・成果物の公開             |
| [TODO](development/todo.md)                     | 未実装機能一覧                     |

### 操作・設定

| ドキュメント                                              | 内容                               |
| --------------------------------------------------------- | ---------------------------------- |
| [コマンド仕様](specs/operations/commands.md)              | 各コマンドの意味・動作仕様         |
| [キーバインド](specs/operations/keyboard.md)              | キーボードショートカット           |
| [キーバインド実装ガイド](development/keybindings_guide.md) | 束縛テーブルとキー追加手順         |
| [インクリメンタルサーチ](specs/operations/incremental_search.md) | 前方一致ジャンプ・migemo の仕様 |
| [migemo 辞書の入手](development/migemo_dictionary.md)     | 辞書を同梱しない理由と選び方       |
| [登録フォルダー](specs/operations/registered_folders.md)  | ブックマークの登録・呼び出し       |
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
| [ステータスバー](specs/ui/status_bar.md)            | 選択数・サイズ・メッセージ           |
| [ファイルタグ](specs/ui/tags.md)                    | 色付きタグの付与・表示・永続化       |
| [トースト通知](specs/ui/toast_notification.md)      | 一時的な通知表示                     |
| [テーマ](specs/ui/theme.md)                         | ダークモード・カラートークン         |
| [進捗ダイアログ](specs/ui/dialogs/progress.md)      | ファイル操作の進捗表示               |
| [プロパティダイアログ](specs/ui/dialogs/properties.md) | ファイルのプロパティ表示          |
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
| [SMB](specs/filesystem/smb.md)                              | SMB 共有                         |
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
| [非同期メッセージフロー](architecture/async_message_flow.md) | `AppMessage` と UI への通知     |
| [ディレクトリ監視](architecture/directory_watcher.md)    | 変更検知と自動更新                 |
| [Undo / Redo](architecture/undo_redo.md)                 | 操作履歴と逆操作                   |
| [エラーハンドリング](architecture/error_handling.md)     | `AppError` と提示方針              |
