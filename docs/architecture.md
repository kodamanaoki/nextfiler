# アーキテクチャドキュメント

NextFiler は **クリーンアーキテクチャ** を採用し、Win32 API 依存部分を局所化しています。本ドキュメントでは、各層の責務と依存関係を説明します。

---

## 1. コーディング規約 (Coding Conventions)

本プロジェクトでは以下の規約を厳格に適用します。

### 1.1 モジュール構成
*   **`mod.rs` の禁止**: 古いスタイルの `module/mod.rs` は使用せず、`module.rs` と `module/` ディレクトリのペアを使用する。
*   **ディレクトリ構造**: `src/` 以下は Clean Architecture に従い、機能ごとに整理する。

### 1.2 言語
*   **完全日本語化**:
    *   コード内のコメント、ドキュメント
    *   Git のコミットメッセージ
    *   ユーザーへの対話
    *   これらはすべて**日本語**で行うこと。

### 1.3 技術スタック
*   **UIフレームワーク**: 外部のUIフレームワーク（Tauri, Iced等）は使用しない。
*   **Win32 API**: `windows` クレートを使用し、Win32 API を直接呼び出して実装する。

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
        FileService["file_service.rs"]
        HistoryManager["history_manager.rs"]
    end

    subgraph Domain["Domain層 (ビジネスロジック)"]
        FileSystem["file_system.rs"]
        VirtualPath["virtual_path.rs"]
        ArchiveProvider["archive_provider.rs"]
        Config["config.rs"]
    end

    subgraph Infrastructure["Infrastructure層 (外部依存)"]
        LocalFileSystem["local_filesystem.rs"]
        ArchiveFileSystem["archive_filesystem.rs"]
        ZipProvider["zip_provider.rs"]
        ConfigRepo["config_repository.rs"]
        I18n["i18n.rs"]
    end

    Presentation --> Application
    Application --> Domain
    Infrastructure --> Domain
    Presentation --> Infrastructure
```

### ディレクトリ構造詳細

```text
src/
├── application/           # アプリケーション層
│   ├── file_service.rs    # ファイル操作サービス
│   ├── history_manager.rs # 履歴管理
│   └── navigator.rs       # ナビゲーションロジック
├── domain/                # ドメイン層
│   ├── archive_provider.rs
│   ├── config.rs
│   ├── file_system.rs
│   └── virtual_path.rs
├── infrastructure/        # インフラストラクチャ層
│   ├── local_filesystem/  # ローカルFS実装詳細
│   ├── archive_filesystem.rs
│   ├── config_repository.rs
│   ├── filetime_utils.rs
│   ├── i18n.rs
│   ├── local_filesystem.rs
│   └── zip_provider.rs
├── presentation/          # プレゼンテーション層
│   ├── components/        # UIコンポーネント (ListView, TreeView等)
│   ├── dialogs/           # ダイアログ (FileOp, Property等)
│   ├── keyboard/          # キーボード入力処理
│   ├── windows/           # ウィンドウ管理
│   ├── command_handler.rs # コマンドディスパッチ
│   ├── constants.rs       # 定数定義
│   ├── icon_helper.rs     # アイコン取得
│   ├── image_loader.rs    # 画像読み込み
│   ├── key_event_filter.rs
│   └── theme.rs
├── main.rs                # エントリーポイント
├── application.rs         # アプリケーション層モジュール定義
├── domain.rs              # ドメイン層モジュール定義
├── infrastructure.rs      # インフラ層モジュール定義
└── presentation.rs        # プレゼンテーション層モジュール定義
```

---

## 2. 各層の責務

### Domain層 (`src/domain/`)

**純粋な Rust コードで構成されるビジネスロジック層。外部依存を持たない。**

| モジュール            | 責務                                                                   |
| --------------------- | ---------------------------------------------------------------------- |
| `file_system.rs`      | `FileSystem` トレイト、`FileItem`、`FileType` などのコアデータ型を定義 |
| `virtual_path.rs`     | 物理パスとアーカイブ内パスを統一的に扱う `VirtualPath` 型              |
| `archive_provider.rs` | アーカイブ操作のための `ArchiveProvider` トレイト                      |
| `config.rs`           | 設定データのドメインモデル (`WindowConfig` 等)                         |

---

### Application層 (`src/application/`)

**ユースケースを実装するアプリケーションサービス層。Domain 層に依存。**

| モジュール           | 責務                                                                                                                                 |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| `navigator.rs`       | ディレクトリ移動、親・子フォルダへのナビゲーションロジック                                                                           |
| `file_service.rs`    | ファイル操作（コピー、移動、削除等）のオーケストレーション。専用の STA バックグラウンドスレッドで実行され、UI のフリーズを回避する。 |
| `history_manager.rs` | 履歴（前へ/次へ）の管理                                                                                                              |

### 非同期ファイル操作アーキテクチャ

ファイル操作は UI スレッド（メインスレッド）をブロックしないよう、以下のフローで実行されます。

1.  **Request**: ユーザー操作 -> `CommandHandler` -> `FileService` へリクエスト送信 (`crossbeam_channel`)
2.  **Worker Thread**: `FileService` 内部の STA スレッドがリクエストを受信
3.  **Execution**: `IFileOperation` (Win32 API) を使用してファイル操作を実行
4.  **Notification**: 完了または進捗を `PostMessageW` でメインウィンドウへ通知
5.  **Update UI**: メインウィンドウがメッセージを受け取り、UI を更新（リスト再読み込み等）

---

### Infrastructure層 (`src/infrastructure/`)

**外部システム（ファイルシステム、設定ファイル等）との接続を担う。Domain 層のトレイトを実装。**

| モジュール              | 責務                                                         |
| ----------------------- | ------------------------------------------------------------ |
| `local_filesystem.rs`   | `FileSystem` トレイトの Windows ローカルファイルシステム実装 |
| `archive_filesystem.rs` | `FileSystem` トレイトのアーカイブファイルシステム実装        |
| `zip_provider.rs`       | `ArchiveProvider` トレイトの ZIP 形式実装                    |
| `config_repository.rs`  | `config.toml` からの設定読み書き                             |
| `i18n.rs`               | 国際化（多言語対応）の初期化と管理                           |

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

#### components/
| モジュール       | 責務                       |
| ---------------- | -------------------------- |
| `listview.rs`    | ファイル一覧のリストビュー |
| `treeview.rs`    | フォルダツリービュー       |
| `address_bar.rs` | アドレス入力バー           |
| `drive_bar.rs`   | ドライブ選択ドロップダウン |
| `toolbar.rs`     | コマンドボタンツールバー   |
| `menu.rs`        | メニューバー               |
| `status_bar.rs`  | ステータスバー             |
| `pane.rs`        | ペイン管理                 |

#### dialogs/
| モジュール                 | 責務                                               |
| -------------------------- | -------------------------------------------------- |
| `dialog_helper.rs`         | ダイアログ共通処理（センタリング、フォント適用等） |
| `file_operation_dialog.rs` | コピー/移動/削除時のパス入力ダイアログ             |
| `property_dialog.rs`       | ファイルプロパティ表示ダイアログ                   |
| `timestamp_dialog.rs`      | タイムスタンプ変更ダイアログ                       |

#### keyboard/
| モジュール      | 責務                     |
| --------------- | ------------------------ |
| `constants.rs`  | キーコード定数           |
| `navigation.rs` | ナビゲーション系キー処理 |
| `file_ops.rs`   | ファイル操作系キー処理   |
| `search.rs`     | インクリメンタルサーチ   |
| `view_mode.rs`  | 表示モード切替           |

#### その他
| モジュール            | 責務                             |
| --------------------- | -------------------------------- |
| `command_handler.rs`  | キーボードコマンドのディスパッチ |
| `key_event_filter.rs` | キーイベントのフィルタリング     |
| `theme.rs`            | テーマ管理（ダークモード等）     |
| `icon_helper.rs`      | ファイルアイコン取得             |
| `image_loader.rs`     | SVG/画像のロードと描画           |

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
    participant Service as file_service.rs

    WndProc->>Handler: handle_key_event(key)
    Handler->>State: 状態取得
    State-->>Handler: 選択ファイル等
    Handler->>Service: execute_operation()
    Service-->>Handler: Result
    Handler->>State: UI更新
```

---

## 5. テスト戦略

| 層             | テスト種別     | 備考                                              |
| -------------- | -------------- | ------------------------------------------------- |
| Domain         | ユニットテスト | `cargo test` で実行、モック不要                   |
| Application    | ユニットテスト | `MockFileSystem` を使用                           |
| Infrastructure | 統合テスト     | `tempfile` クレートを使用した実ファイル操作テスト |
| Presentation   | 手動テスト     | Win32 API 依存のため自動化困難                    |

---

## 6. 追加リソース

- [仕様書](specifications.md) - 機能要件と非機能要件
- [TODOリスト](todo.md) - 未実装機能一覧
- [キーバインド](key_bindings.md) - キーボードショートカット一覧

---

## 7. 現状 (Current Status)

*   **TODO/FIXME**: コードベース内に残存する `TODO`, `FIXME` コメントはありません（0件）。
*   **モジュール構成**: 全てのモジュールは `mod.rs` を使用しない新しいスタイルに移行済みです。
