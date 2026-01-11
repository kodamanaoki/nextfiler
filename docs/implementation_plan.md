# Implementation Plan - NextFiler

## Goal Description
Rust と `windows` クレート (Win32 API) を使用し、クリーンアーキテクチャに基づいた Windows デスクトップ用ファイルマネージャを作成します。
高速なレスポンスとキーボード操作を主軸とし、モダンなUIと非同期ファイル操作を実現します。

## User Review Required
> [!IMPORTANT]
> **Windows API のバージョン**: Windows 10/11 対象としますが、特定の新しいAPIを使用する場合は互換性に注意が必要です。現状は一般的なWin32 APIを使用予定。

## Architecture & Project Structure
クリーンアーキテクチャを採用し、Win32 API への依存を分離します。

### Layers
1.  **Domain (Core)**: ファイルシステム抽象化、エンティティ（FileItem, Path）、ドメインサービス。外部依存なし。
2.  **Application (Use Cases)**: ナビゲーションロジック、ファイル操作コマンド、設定管理。
3.  **Infrastructure**: ローカルファイルシステムアクセス (`std::fs`, `windows` API)、クラウドストレージ実装。
4.  **Presentation**: Win32 ウィンドウ管理、メッセージループ、描画、入力ハンドリング。

### Directory Structure
```
src/
  ├── domain/           # Traits, Structs (Entity)
  ├── application/      # Command handlers, Service traits
  ├── infrastructure/   # FileSystem impl, Cloud adapter
  ├── presentation/     # Window, Views, Input handling
  └── main.rs           # Entry point, DI container
```

### Concurrency Model
- **Main Thread (UI)**: ウィンドウメッセージ処理 (`GetMessage`/`DispatchMessage`)。ブロッキング操作は厳禁。
- **Worker Thread**: ファイル操作キューを処理。`crossbeam-channel` 等で UI スレッドと通信。

## Proposed Changes

### 1. Project Initialization
#### [NEW] [Cargo.toml](file:///c:/home/workspace/project/nextfiler/Cargo.toml)
- Dependencies: `windows`, `tokio` (runtime for async), `crossbeam-channel`, `serde`, `toml` (config), `log`, `env_logger`.

### 2. Domain Layer
#### [NEW] src/domain.rs
- `FileItem` struct, `FileSystem` trait 定義。

### 3. Application Layer
#### [NEW] src/application.rs
- `Navigator` (ディレクトリ履歴管理), `CommandExecutor`.

### 4. Infrastructure Layer
#### [NEW] src/infrastructure.rs
- モジュール宣言のみ (`pub mod local_fs;` 等)。
#### [NEW] src/infrastructure/localfilesystem.rs
- `FileSystem` trait のローカル実装 (Win32 `FindFirstFile` / `std::fs`).

### 5. Presentation Layer (Win32)
#### [NEW] src/presentation.rs
- モジュール宣言。
#### [NEW] src/presentation/window.rs
- `CreateWindowExW`, ウィンドウクラス登録。
- メッセージプロシージャ (`WndProc`) の設計。
#### [NEW] src/presentation/listview.rs
- `ListView` コントロールのラッパー。
- `InitCommonControlsEx` の呼び出し。
- カラム設定 (Name, Size, Type, Modified)。
- アイテム追加 (`LVM_INSERTITEM`, `LVM_SETITEMTEXT`)。

## Verification Plan

### Automated Tests
- ドメインロジック (履歴管理、パス操作) の単体テスト: `cargo test`
- インフラ層のモックを使ったアプリケーション層のテスト。

### Manual Verification
- `cargo run` でウィンドウが表示されること。
- キーボード (矢印キー) でカーソル移動のログが出力されること (まだ描画がない場合)。
- 基本的な描画 (テキスト表示) の確認。
