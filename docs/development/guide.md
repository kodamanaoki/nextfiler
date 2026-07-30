# 開発者ガイド

NextFiler への貢献・開発に必要な規約・方針をまとめたドキュメントです。

---

## 1. コーディング規約

### 1.1 モジュール構成

- **`mod.rs` の禁止**: 古いスタイルの `module/mod.rs` は使用せず、`module.rs` と `module/` ディレクトリのペアを使用する。
- **ディレクトリ構造**: `src/` 以下はクリーンアーキテクチャに従い、機能ごとに整理する。

### 1.2 言語

- **完全日本語化**: コード内のコメント・ドキュメント・Gitコミットメッセージ・ユーザーへの対話はすべて日本語で行うこと。

### 1.3 技術スタック制約

- **UIフレームワーク**: 外部の UI フレームワーク（Tauri, Iced 等）は使用しない。
- **Win32 API**: `windows` クレートを使用し、Win32 API を直接呼び出して実装する。

---

## 2. Git 運用ルール

- **操作**: 標準の `git` コマンドを使用する。
- **同期**: コミット時は必ず GitHub への `push` をセットで行い、リモートとの同期を完了させる。
- **品質保証**: コミット前に必ず CI ワークフローを完遂し、その結果を確認する。

---

## 3. CI ワークフロー

コミット前に以下を順番に実行し、すべてパスすること。

```powershell
cargo fmt           # フォーマット
cargo check         # コンパイル確認
cargo clippy --all-targets -- -D warnings  # リント（テストコードも含め、警告をエラーとして扱う）
cargo test          # テスト実行
```

---

## 4. テスト戦略

| 層             | テスト種別     | 備考                                              |
| -------------- | -------------- | ------------------------------------------------- |
| Domain         | ユニットテスト | `cargo test` で実行、モック不要                   |
| Application    | ユニットテスト | `MockFileSystem` を使用                           |
| Infrastructure | 統合テスト     | `tempfile` クレートを使用した実ファイル操作テスト |
| Presentation   | 手動テスト     | Win32 API 依存のため自動化困難                    |

### テスト関連ファイル

| ファイル                                       | 内容                                      |
| ---------------------------------------------- | ----------------------------------------- |
| `src/tests/mocks.rs` (`src/tests/mocks/`)      | テスト用モック定義（`MockFileSystem`・`MockArchiveProvider` 等） |
| `src/application/job_manager_test.rs`          | `JobManager` のユニットテスト             |
| `src/presentation/components/pane_test.rs`     | `Pane` のユニットテスト                   |
| `src/presentation/command_handler/tests.rs`    | コマンドハンドラのテスト                  |
| `src/infrastructure/local_filesystem/tests.rs` | ローカル FS の統合テスト                  |
| `tests/window_state_test.rs`                   | ウィンドウ状態のテスト                    |
