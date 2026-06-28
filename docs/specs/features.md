# 機能仕様

NextFiler の機能要件・実行モデルに関する仕様です。

---

## 1. ファイルシステム・ストレージ対応

| 種別                     | 内容                                                      |
| ------------------------ | --------------------------------------------------------- |
| **ローカル**             | Windows ファイルシステム                                  |
| **シェルネームスペース** | PC・ごみ箱などのシェルネームスペースのブラウズ            |
| **圧縮ファイル**         | 圧縮ファイルのブラウズ（読み取り専用。ZIP / RAR / 7z / tar 系 / gz / xz / zst / lz4 / CAB / ISO / LZH） |
| **クラウド**             | SharePoint / OneDrive（Business・Personal）/ Google Drive / Dropbox / Box（iCloud 等は未対応） |
| **ネットワーク**         | SMB（FTP / HTTP 等は未対応）                              |

各ストレージの詳細仕様: [SharePoint](filesystem/sharepoint.md) / [OneDrive](filesystem/onedrive.md) / [Google Drive](filesystem/google_drive.md) / [Dropbox](filesystem/dropbox.md) / [Box](filesystem/box.md) / [SMB](filesystem/smb.md) / [パスの扱い](filesystem/path_handling.md)

---

## 2. 非同期ファイル操作の実行モデル

### 基本方針

ファイル操作（コピー、移動、削除等）は UI スレッドとは別のバックグラウンドスレッドで実行します。

### 操作キューイング

- 実行中の操作完了を待たずに次の操作を登録可能
- 登録された順序で順次実行（FIFO）
- エラー時のハンドリング（スキップ、中断、再試行）を考慮

### 実行フロー

```text
1. Request  : ユーザー操作 → CommandHandler → JobManager へジョブ送信
2. Worker   : JobManager 内部の STA スレッドがジョブを受信し FileJob::execute() を実行
3. Execution: IFileOperation (Win32 API) を使用してファイル操作を実行
4. Progress : 進捗を PostMessageW でメインウィンドウへ通知
5. Update UI: メインウィンドウがメッセージを受け取り、UI を更新（リスト再読み込み等）
```

### 進捗表示

- ファイル操作の進捗はプログレスダイアログで表示
- キャンセルボタンで操作を中断可能
- 詳細仕様: [progress.md](ui/dialogs/progress.md)

---

## 3. インクリメンタルサーチ

詳細仕様: [incremental_search.md](operations/incremental_search.md)

---

## 4. 履歴管理

- 移動したフォルダの履歴を管理（前へ / 次へ）
- フォルダ履歴の永続化に対応
- アドレスバーの履歴ドロップダウンから参照可能

---

## 5. 国際化（i18n）

- 日本語・英語の UI 表示に対応
- Fluent 形式のリソースファイルで翻訳を管理（`assets/i18n/`）
